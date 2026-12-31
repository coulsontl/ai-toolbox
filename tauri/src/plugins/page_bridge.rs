//! Backend services a plugin page reaches through the host.
//!
//! A page runs sandboxed: it cannot read the database, the clipboard or the
//! file system itself. The frontend answers the page bridge's messages with
//! these functions, and only what the package declared in
//! `magpie.permissions` is readable. No read here ever returns a key, token,
//! header or account credential.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::{Datelike, Duration, Local, NaiveDate, Utc};
use serde::Serialize;
use serde_json::{json, Value};

use crate::db::SqliteDbState;
use crate::host::{AppHandle, Emitter, State};

use super::bun_host::auth::{self as plugin_auth, PluginAccountSummary};
use super::channel_usage::cache as usage_cache;
use super::channel_usage::types::{ChannelKeyQuotaSnapshot, ChannelQuotaRecord};
use super::custom_channels;
use super::installer;
use super::page_server::PluginPageServer;
use super::paths::PluginPaths;
use super::store;
use super::types::{
    normalize_list_sort_mode, normalize_order_ids, InstalledPluginRecord, PluginPageCspManifest,
    PluginPageManifest, PluginPagePolicyPatch, PluginPagePolicyView,
    PluginPageSession,
    RegisteredPluginGatewayWidget, RegisteredPluginPage, RegisteredPluginTab,
    LIST_SORT_MODE_CUSTOM,
};
use super::{PluginManager, PluginManagerState};

/// Reads a page may be granted. Unknown names are stored but never served.
pub const PAGE_READS: [&str; 3] = ["usage:summary", "usage:day", "providers:list"];

const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_ICON_BYTES: u64 = 256 * 1024;

// ---- registered pages -------------------------------------------------------

/// Every page of every enabled plugin, with its icon as a data URL when it is
/// small enough and stays inside the package.
pub fn list_registered_pages(
    db: &SqliteDbState,
    paths: &PluginPaths,
) -> Result<Vec<RegisteredPluginPage>, String> {
    let mut pages = Vec::new();
    for record in store::list_installed_plugins(db)? {
        if !record.enabled || record.pages.is_empty() {
            continue;
        }
        let target = installer::plugin_target_path(paths, &record);
        for page in &record.pages {
            pages.push(RegisteredPluginPage {
                plugin_id: record.id.clone(),
                plugin_name: record.display_name.clone(),
                package_name: record.package_name.clone(),
                plugin_version: record.version.clone(),
                plugin_icon: record.icon.clone(),
                page_id: page.id.clone(),
                title: if page.title.trim().is_empty() {
                    record.display_name.clone()
                } else {
                    page.title.clone()
                },
                titles: page.titles.clone(),
                icon_data_url: page
                    .icon_file
                    .as_deref()
                    .and_then(|icon| read_icon_data_url(&target, icon)),
                keep_alive: page.keep_alive,
                service_port: page.service_port,
                service_option: page.service_option.clone(),
                permissions: record.permissions.clone(),
            });
        }
    }
    // A saved custom order only applies in `custom` mode: it puts listed pages
    // first in that order, while pages absent from it keep their relative
    // order behind them. `default` (and every other mode) keeps the natural
    // order even when an order is still stored. A broken settings read never
    // blocks the page list.
    if let Ok(settings) = store::get_plugin_settings(db) {
        if normalize_list_sort_mode(&settings.page_sort_mode) == LIST_SORT_MODE_CUSTOM
            && !settings.page_order.is_empty()
        {
            let page_order = normalize_order_ids(&settings.page_order);
            pages.sort_by_key(|page| {
                let key = format!("{}:{}", page.plugin_id, page.page_id);
                match page_order.iter().position(|entry| entry == &key) {
                    Some(index) => (0usize, index),
                    None => (1usize, 0usize),
                }
            });
        }
    }
    Ok(pages)
}

/// Every custom top-bar tab of every enabled plugin, with the same icon rule
/// as pages (`data:` URL when it is small enough and stays inside the package).
pub fn list_registered_tabs(
    db: &SqliteDbState,
    paths: &PluginPaths,
) -> Result<Vec<RegisteredPluginTab>, String> {
    let mut tabs = Vec::new();
    for record in store::list_installed_plugins(db)? {
        if !record.enabled || record.tabs.is_empty() {
            continue;
        }
        let target = installer::plugin_target_path(paths, &record);
        for tab in &record.tabs {
            tabs.push(RegisteredPluginTab {
                plugin_id: record.id.clone(),
                plugin_name: record.display_name.clone(),
                package_name: record.package_name.clone(),
                plugin_version: record.version.clone(),
                plugin_icon: record.icon.clone(),
                tab_id: tab.id.clone(),
                title: if tab.title.trim().is_empty() {
                    record.display_name.clone()
                } else {
                    tab.title.clone()
                },
                titles: tab.titles.clone(),
                icon_data_url: tab
                    .icon_file
                    .as_deref()
                    .and_then(|icon| read_icon_data_url(&target, icon)),
                keep_alive: tab.keep_alive,
                permissions: record.permissions.clone(),
                fs_roots: record.fs_roots.clone(),
                net_allow_hosts: record.net_allow_hosts.clone(),
            });
        }
    }
    Ok(tabs)
}

/// Every gateway dashboard widget of every enabled plugin.
pub fn list_registered_gateway_widgets(
    db: &SqliteDbState,
    _paths: &PluginPaths,
) -> Result<Vec<RegisteredPluginGatewayWidget>, String> {
    let mut widgets = Vec::new();
    for record in store::list_installed_plugins(db)? {
        if !record.enabled || record.gateway_widgets.is_empty() {
            continue;
        }
        for widget in &record.gateway_widgets {
            widgets.push(RegisteredPluginGatewayWidget {
                plugin_id: record.id.clone(),
                plugin_name: record.display_name.clone(),
                package_name: record.package_name.clone(),
                plugin_version: record.version.clone(),
                plugin_icon: record.icon.clone(),
                widget_id: widget.id.clone(),
                title: if widget.title.trim().is_empty() {
                    record.display_name.clone()
                } else {
                    widget.title.clone()
                },
                titles: widget.titles.clone(),
                replaces: widget.replaces.clone(),
                default_span: widget.default_span.clone(),
                default_height: widget.default_height,
                permissions: record.permissions.clone(),
            });
        }
    }
    Ok(widgets)
}

pub(crate) fn read_icon_data_url(plugin_root: &Path, icon_file: &str) -> Option<String> {
    let canonical_root = fs::canonicalize(plugin_root).ok()?;
    let canonical = fs::canonicalize(canonical_root.join(icon_file)).ok()?;
    if !canonical.starts_with(&canonical_root) {
        return None;
    }
    let metadata = fs::metadata(&canonical).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_ICON_BYTES {
        return None;
    }
    let mime = icon_mime(&canonical)?;
    let bytes = fs::read(&canonical).ok()?;
    Some(format!("data:{mime};base64,{}", BASE64.encode(bytes)))
}

fn icon_mime(path: &Path) -> Option<&'static str> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "ico" => Some("image/x-icon"),
        _ => None,
    }
}

// ---- opening a page ---------------------------------------------------------

/// Effective page CSP and sandbox policy for one installed plugin.
pub(crate) struct PagePolicySnapshot {
    pub external_csp: Option<PluginPageCspManifest>,
    pub allow_same_origin: bool,
    pub isolated_origin: bool,
    pub panel_frame_ancestor: Option<String>,
}

pub(crate) fn effective_page_policy(
    page_server: &PluginPageServer,
    record: &InstalledPluginRecord,
) -> PagePolicySnapshot {
    let (isolated_origin, _) = page_server.is_isolated_origin();
    let headless = page_server.is_headless_configured() || cfg!(not(feature = "desktop"));
    let request_origin = super::page_server::current_request_origin();
    let external_csp =
        if record.page_policy.allow_external_csp && !record.page_csp.is_empty() {
            Some(record.page_csp.clone())
        } else {
            None
        };
    let allow_same_origin = record.page_policy.allow_same_origin && isolated_origin;
    let panel_frame_ancestor = if headless {
        page_server.resolve_panel_origin(request_origin.as_deref())
    } else {
        None
    };
    PagePolicySnapshot {
        external_csp,
        allow_same_origin,
        isolated_origin,
        panel_frame_ancestor,
    }
}

/// Read one plugin's page policy and environment capabilities.
pub fn get_page_policy(
    manager: &PluginManager,
    plugin_id: &str,
) -> Result<PluginPagePolicyView, String> {
    let record = store::get_installed_plugin(manager.db(), plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    let (isolated_origin, isolated_origin_reason) = manager.page_server().is_isolated_origin();
    Ok(PluginPagePolicyView {
        plugin_id: record.id,
        has_declared_page_csp: !record.page_csp.is_empty(),
        page_csp: record.page_csp,
        allow_external_csp: record.page_policy.allow_external_csp,
        allow_same_origin: record.page_policy.allow_same_origin,
        effective_allow_same_origin: record.page_policy.allow_same_origin && isolated_origin,
        isolated_origin,
        isolated_origin_reason,
    })
}

/// Persist one plugin's page policy, revoking live page tokens so the next
/// open picks up the new CSP/sandbox flags.
pub fn save_page_policy<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    manager: &PluginManager,
    plugin_id: &str,
    patch: PluginPagePolicyPatch,
) -> Result<PluginPagePolicyView, String> {
    let mut record = store::get_installed_plugin(manager.db(), plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    if patch.allow_external_csp.is_none() && patch.allow_same_origin.is_none() {
        return Err(
            "Provide at least one of 'allowExternalCsp' or 'allowSameOrigin'".to_string(),
        );
    }
    let (isolated_origin, isolated_origin_reason) = manager.page_server().is_isolated_origin();
    if patch.allow_same_origin == Some(true) && !isolated_origin {
        return Err(isolated_origin_reason.unwrap_or_else(|| {
            "Same-origin plugin pages require an isolated plugin origin".to_string()
        }));
    }
    if let Some(allow_external_csp) = patch.allow_external_csp {
        record.page_policy.allow_external_csp = allow_external_csp;
    }
    if let Some(allow_same_origin) = patch.allow_same_origin {
        record.page_policy.allow_same_origin = allow_same_origin;
    }
    store::upsert_installed_plugin(manager.db(), &record)?;
    manager.page_server().revoke_plugin(plugin_id);
    let _ = app.emit("plugins-changed", json!({ "id": plugin_id }));
    get_page_policy(manager, plugin_id)
}

/// Build the framed page URL. Desktop builds serve plugin pages from their own
/// loopback listener; headless builds use the configured isolated plugin origin
/// when present, otherwise a same-origin relative path that the single-port
/// server routes through the shared page handler.
pub(crate) async fn page_session_url(
    page_server: &Arc<PluginPageServer>,
    token: &str,
    entry_name: &str,
) -> Result<String, String> {
    let encoded_entry = encode_path_segment(entry_name);
    let headless = page_server.is_headless_configured() || cfg!(not(feature = "desktop"));
    if headless {
        let request_origin = super::page_server::current_request_origin();
        if let Some(origin) = page_server.resolve_plugin_origin(request_origin.as_deref()) {
            return Ok(format!("{origin}/_plugin/{token}/{encoded_entry}"));
        }
        if page_server.origin_config().plugin_port.is_some() {
            return Err(
                "Could not determine the plugin page origin: configure AI_TOOLBOX_PLUGIN_ORIGIN or ensure the request carries a host"
                    .to_string(),
            );
        }
        return Ok(format!("/_plugin/{token}/{encoded_entry}"));
    }
    #[cfg(feature = "desktop")]
    {
        let address = page_server.ensure_started().await?;
        Ok(format!(
            "http://{address}/_plugin/{token}/{}",
            encode_path_segment(entry_name)
        ))
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = page_server;
        Ok(format!(
            "/_plugin/{token}/{}",
            encode_path_segment(entry_name)
        ))
    }
}

/// Mint a page token and return everything the host needs to frame it.
pub async fn open_page(
    manager: &PluginManager,
    plugin_id: &str,
    page_id: Option<String>,
) -> Result<PluginPageSession, String> {
    let record = load_enabled_page_or_tab_plugin(manager.db(), plugin_id)?;
    if record.pages.is_empty() {
        return Err(format!("Plugin '{plugin_id}' has no custom pages"));
    }
    let (page_id, entry_file, service_port, keep_alive, runtime_options) = {
        let page = select_page(&record, page_id.as_deref())?;
        // Defence in depth: a package without a host part must never hand its
        // sandboxed page a way to some other program's local port (Magpie's
        // `page.go` applies the same rule at parse time).
        let service_port = if record.has_provider_entry {
            resolve_effective_service_port(manager.db(), plugin_id, page, &record.options)
        } else {
            None
        };
        let runtime_options = effective_runtime_options_for_plugin(manager.db(), &record);
        (
            page.id.clone(),
            page.entry_file.clone(),
            service_port,
            page.keep_alive,
            runtime_options,
        )
    };

    if service_port.is_some() && record.has_provider_entry {
        manager.host().ensure_running().await?;
    }

    let target = installer::plugin_target_path(manager.paths(), &record);
    let entry = installer::resolve_page_entry(&target, &entry_file)?;
    let policy = effective_page_policy(manager.page_server(), &record);
    let token = manager
        .page_server()
        .register_page_with_policy(
            plugin_id,
            &page_id,
            &entry,
            service_port,
            policy.external_csp,
            policy.allow_same_origin,
            policy.panel_frame_ancestor,
        )?;

    let entry_name = entry
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("'{}' has no usable file name", entry.display()))?;
    let url = page_session_url(manager.page_server(), &token, entry_name).await?;
    let headless =
        manager.page_server().is_headless_configured() || cfg!(not(feature = "desktop"));
    // Headless/Docker: the browser's 127.0.0.1 is not the container. Point the
    // page at the token-scoped reverse proxy on the single-port server
    // (Magpie's `magpie web` does the same with a relative `_magpie/service/`).
    let service_url = service_port.map(|port| {
        if headless {
            super::page_server::PAGE_SERVICE_PATH.to_string()
        } else {
            format!("http://127.0.0.1:{port}")
        }
    });

    Ok(PluginPageSession {
        plugin_id: plugin_id.to_string(),
        page_id,
        url,
        service_url,
        options: runtime_options,
        permissions: record.permissions,
        keep_alive,
        allow_same_origin: policy.allow_same_origin,
        isolated_origin: policy.isolated_origin,
    })
}

/// Mint a page token for one custom tab and return everything the host needs
/// to frame it.
///
/// Tabs are static HTML: they never get a plugin service. The token lives
/// under the plugin's `tab:<id>` scope, which `sync_enabled_plugins` keeps in
/// step with the manifest and `close_tab` revokes.
pub async fn open_tab(
    manager: &PluginManager,
    plugin_id: &str,
    tab_id: &str,
) -> Result<PluginPageSession, String> {
    let record = load_enabled_page_or_tab_plugin(manager.db(), plugin_id)?;
    let tab = record
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .ok_or_else(|| format!("Plugin '{plugin_id}' has no tab '{tab_id}'"))?
        .clone();

    let target = installer::plugin_target_path(manager.paths(), &record);
    let entry = installer::resolve_page_entry(&target, &tab.entry_file)?;
    let scope = format!("tab:{}", tab.id);
    let policy = effective_page_policy(manager.page_server(), &record);
    let token = manager
        .page_server()
        .register_page_with_policy(
            plugin_id,
            &scope,
            &entry,
            None,
            policy.external_csp,
            policy.allow_same_origin,
            policy.panel_frame_ancestor,
        )?;

    let entry_name = entry
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("'{}' has no usable file name", entry.display()))?;
    let url = page_session_url(manager.page_server(), &token, entry_name).await?;

    Ok(PluginPageSession {
        plugin_id: plugin_id.to_string(),
        page_id: tab.id,
        url,
        service_url: None,
        options: record.options,
        permissions: record.permissions,
        keep_alive: tab.keep_alive,
        allow_same_origin: policy.allow_same_origin,
        isolated_origin: policy.isolated_origin,
    })
}

/// Revoke one custom tab's token, leaving the plugin's other surfaces alone.
pub fn close_tab(manager: &PluginManager, plugin_id: &str, tab_id: &str) -> Result<(), String> {
    manager
        .page_server()
        .revoke_plugin_page(plugin_id, &format!("tab:{tab_id}"));
    Ok(())
}

/// Mint a token for one gateway dashboard widget and return the framed session
/// description. Widgets are static HTML too: they never carry a plugin service
/// and live under the `gateway-widget:<id>` token scope.
pub async fn open_gateway_widget(
    manager: &PluginManager,
    plugin_id: &str,
    widget_id: &str,
) -> Result<PluginPageSession, String> {
    let record = load_enabled_page_or_tab_plugin(manager.db(), plugin_id)?;
    let widget = record
        .gateway_widgets
        .iter()
        .find(|widget| widget.id == widget_id)
        .ok_or_else(|| format!("Plugin '{plugin_id}' has no gateway widget '{widget_id}'"))?
        .clone();

    let target = installer::plugin_target_path(manager.paths(), &record);
    let entry = installer::resolve_page_entry(&target, &widget.entry_file)?;
    let scope = format!("gateway-widget:{}", widget.id);
    let policy = effective_page_policy(manager.page_server(), &record);
    let token = manager
        .page_server()
        .register_page_with_policy(
            plugin_id,
            &scope,
            &entry,
            None,
            policy.external_csp,
            policy.allow_same_origin,
            policy.panel_frame_ancestor,
        )?;

    let entry_name = entry
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("'{}' has no usable file name", entry.display()))?;
    let url = page_session_url(manager.page_server(), &token, entry_name).await?;

    Ok(PluginPageSession {
        plugin_id: plugin_id.to_string(),
        page_id: widget.id,
        url,
        service_url: None,
        options: record.options,
        permissions: record.permissions,
        keep_alive: false,
        allow_same_origin: policy.allow_same_origin,
        isolated_origin: policy.isolated_origin,
    })
}

/// Revoke one gateway widget's token, leaving the plugin's other surfaces alone.
pub fn close_gateway_widget(
    manager: &PluginManager,
    plugin_id: &str,
    widget_id: &str,
) -> Result<(), String> {
    manager
        .page_server()
        .revoke_plugin_page(plugin_id, &format!("gateway-widget:{widget_id}"));
    Ok(())
}

/// A page's service port: the declared one, unless the user moved it with the
/// option the package named.
pub fn resolve_service_port(page: &PluginPageManifest, options: &Value) -> Option<u16> {
    let declared = page.service_port?;
    let Some(option) = page.service_option.as_deref() else {
        return Some(declared);
    };
    options
        .get(option)
        .and_then(parse_port_value)
        .or(Some(declared))
}

fn parse_port_value(value: &Value) -> Option<u16> {
    let port = match value {
        Value::Number(number) => number.as_u64()?,
        Value::String(text) => text.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    u16::try_from(port).ok().filter(|port| *port > 0)
}

/// Process-wide table of the free ports assigned to page services that had to
/// move off a conflicting declared port, keyed by `(plugin_id, page_id)`.
///
/// Mirrors Magpie's `movedPorts`: a moved service keeps the same port for the
/// lifetime of the process so its Bun host and its page agree on it.
fn moved_service_ports() -> &'static Mutex<HashMap<(String, String), u16>> {
    static MOVED_SERVICE_PORTS: OnceLock<Mutex<HashMap<(String, String), u16>>> = OnceLock::new();
    MOVED_SERVICE_PORTS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
pub fn clear_moved_service_ports_for_tests() {
    let mut table = moved_service_ports()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    table.clear();
}

fn allocate_moved_service_port(taken: &HashSet<u16>, conflicting_port: u16) -> Option<u16> {
    for _ in 0..8 {
        let listener = TcpListener::bind("127.0.0.1:0").ok()?;
        let port = listener.local_addr().ok()?.port();
        drop(listener);
        if port > 0 && port != conflicting_port && !taken.contains(&port) {
            return Some(port);
        }
    }
    None
}

/// Resolve the moved-port table for every enabled plugin that declares a local
/// page service (`service_port` with `has_provider_entry`).
///
/// Mirrors Magpie's `page.MovedServices`: a page that cannot move (no
/// `service_option`) or whose port the user chose explicitly (a valid option
/// value different from the declared port) keeps its port and claims it first;
/// the remaining pages keep their declared port in enabled-plugin order while
/// it is free, and a later page on an already-claimed port moves to a free
/// port whose assignment stays cached for this process run.
fn compute_moved_service_ports(
    db: &SqliteDbState,
    target_plugin_id: Option<&str>,
    target_page: Option<&PluginPageManifest>,
    target_options: Option<&Value>,
) -> HashMap<(String, String), u16> {
    let Ok(records) = store::list_installed_plugins(db) else {
        return HashMap::new();
    };
    let mut fixed_ports: Vec<u16> = Vec::new();
    let mut movable: Vec<(String, String, u16)> = Vec::new();
    for record in &records {
        if !record.enabled || !record.has_provider_entry {
            continue;
        }
        let option_overridden = target_plugin_id == Some(record.id.as_str());
        let options = if option_overridden {
            target_options.unwrap_or(&record.options)
        } else {
            &record.options
        };
        for page in &record.pages {
            let page = match target_page {
                Some(target) if option_overridden && target.id == page.id => target,
                _ => page,
            };
            let Some(declared) = page.service_port else {
                continue;
            };
            let Some(option) = page.service_option.as_deref() else {
                // No option names its port: the service cannot move.
                fixed_ports.push(declared);
                continue;
            };
            match options.get(option).and_then(parse_port_value) {
                // A valid option value other than the declared port is the
                // user's own choice: it stays put and claims that port.
                Some(port) if port != declared => fixed_ports.push(port),
                _ => movable.push((record.id.clone(), page.id.clone(), declared)),
            }
        }
    }
    if movable.is_empty() {
        // Only drop cached ports of plugins installed in this scan that no
        // longer need one; other in-process scans keep their assignments.
        let installed: HashSet<&str> = records.iter().map(|record| record.id.as_str()).collect();
        let mut table = moved_service_ports()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        table.retain(|(plugin_id, _), _| !installed.contains(plugin_id.as_str()));
        return HashMap::new();
    }
    let mut taken: HashSet<u16> = fixed_ports.into_iter().collect();
    let mut table = moved_service_ports()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut moved: HashMap<(String, String), u16> = HashMap::new();
    for (plugin_id, page_id, declared) in movable {
        if !taken.contains(&declared) {
            taken.insert(declared);
            continue;
        }
        let key = (plugin_id, page_id);
        let cached = table
            .get(&key)
            .copied()
            .filter(|port| *port > 0 && *port != declared && !taken.contains(port));
        let Some(port) = cached.or_else(|| allocate_moved_service_port(&taken, declared)) else {
            // No free port could be bound: leave the service on its port.
            continue;
        };
        taken.insert(port);
        table.insert(key.clone(), port);
        moved.insert(key, port);
    }
    // Drop cached ports for plugins/pages that are disabled, uninstalled or no
    // longer conflict.
    table.retain(|key, _| moved.contains_key(key));
    moved
}

/// Effective port for one page's local service: the declared or user-chosen
/// port, unless another enabled plugin already owns it and this page can move
/// through its `service_option`, in which case a free port is assigned.
pub fn resolve_effective_service_port(
    db: &SqliteDbState,
    plugin_id: &str,
    page: &PluginPageManifest,
    options: &Value,
) -> Option<u16> {
    let moved = compute_moved_service_ports(db, Some(plugin_id), Some(page), Some(options));
    if let Some(port) = moved.get(&(plugin_id.to_string(), page.id.clone())) {
        return Some(*port);
    }
    resolve_service_port(page, options)
}

/// The options a plugin's Bun host and its page run with: the stored options,
/// with the `service_option` of every moved page service overridden by the
/// free port assigned to it (mirrors Magpie's `RunOptions`).
pub fn effective_runtime_options_for_plugin(
    db: &SqliteDbState,
    record: &InstalledPluginRecord,
) -> Value {
    if !record.enabled || !record.has_provider_entry {
        return record.options.clone();
    }
    let moved = compute_moved_service_ports(db, None, None, None);
    if moved.is_empty() {
        return record.options.clone();
    }
    let mut options = record.options.clone();
    let Some(object) = options.as_object_mut() else {
        return options;
    };
    for page in &record.pages {
        let Some(option) = page.service_option.as_deref() else {
            continue;
        };
        let Some(port) = moved.get(&(record.id.clone(), page.id.clone())) else {
            continue;
        };
        object.insert(option.to_string(), json!(port));
    }
    options
}

/// A moved page is told its temporary port through its `service_option`, and
/// its own options write may echo that value back. Never persist the temporary
/// port: restore what the stored record had for that option (remove the key
/// when it was never explicitly set), matching Magpie's options handler.
fn restore_moved_service_port_options(
    db: &SqliteDbState,
    record: &InstalledPluginRecord,
    options: &Value,
) -> Value {
    if !record.has_provider_entry {
        return options.clone();
    }
    let moved = compute_moved_service_ports(db, None, None, None);
    if moved.is_empty() {
        return options.clone();
    }
    let stored = record.options.as_object();
    let mut adjusted = options.clone();
    let Some(adjusted_object) = adjusted.as_object_mut() else {
        return options.clone();
    };
    for page in &record.pages {
        let Some(option) = page.service_option.as_deref() else {
            continue;
        };
        let Some(moved_port) = moved.get(&(record.id.clone(), page.id.clone())) else {
            continue;
        };
        let echoes_moved_port = adjusted_object
            .get(option)
            .and_then(parse_port_value)
            .is_some_and(|port| port == *moved_port);
        if !echoes_moved_port {
            continue;
        }
        match stored.and_then(|map| map.get(option)) {
            Some(previous) => {
                adjusted_object.insert(option.to_string(), previous.clone());
            }
            None => {
                adjusted_object.remove(option);
            }
        }
    }
    adjusted
}

/// An enabled plugin that contributes a Magpie page, a custom tab or a gateway
/// dashboard widget.
///
/// The page bridge's read/options endpoints are shared by all surfaces, so
/// this loader accepts all of them; callers that need one shape (for example
/// `open_page`) check it themselves.
fn load_enabled_page_or_tab_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    let record = store::get_installed_plugin(db, plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    if !record.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    if record.pages.is_empty() && record.tabs.is_empty() && record.gateway_widgets.is_empty() {
        return Err(format!(
            "Plugin '{plugin_id}' has no custom pages, tabs or gateway widgets"
        ));
    }
    Ok(record)
}

fn select_page<'a>(
    record: &'a InstalledPluginRecord,
    page_id: Option<&str>,
) -> Result<&'a PluginPageManifest, String> {
    match page_id.filter(|value| !value.trim().is_empty()) {
        Some(page_id) => record
            .pages
            .iter()
            .find(|page| page.id == page_id)
            .ok_or_else(|| format!("Plugin '{}' has no page '{page_id}'", record.id)),
        None => record
            .pages
            .first()
            .ok_or_else(|| format!("Plugin '{}' has no custom pages", record.id)),
    }
}

pub(super) fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

// ---- reads ------------------------------------------------------------------

/// Answer one `magpie.read(name)` request.
///
/// The plugin must exist, be enabled, and declare the read in
/// `magpie.permissions`; anything else is refused before touching the
/// database.
pub fn read_scope(
    db: &SqliteDbState,
    _manager: &PluginManager,
    plugin_id: &str,
    scope: &str,
    params: Option<&Value>,
) -> Result<Value, String> {
    let record = load_enabled_page_or_tab_plugin(db, plugin_id)?;
    if !PAGE_READS.contains(&scope) {
        return Err(format!("Plugin page read '{scope}' is not supported"));
    }
    if !record.permissions.iter().any(|read| read == scope) {
        return Err(format!(
            "Plugin '{}' does not declare the '{scope}' permission",
            record.display_name
        ));
    }
    match scope {
        "usage:summary" => usage_summary(db, params),
        "usage:day" => usage_day(db, params),
        "providers:list" => providers_list(db),
        _ => unreachable!("the scope was checked against PAGE_READS"),
    }
}

/// Maximum compact JSON size of one page plugin's saved options, matching
/// Magpie's `plugin.MaxOptions`.
pub const MAX_PAGE_OPTIONS_BYTES: usize = 1024 * 1024;
/// Stable error-code prefix the page frame turns into a bridge error `code`.
pub const OPTIONS_TOO_LARGE_CODE: &str = "options_too_large";

/// Replace one page plugin's options. Only a plugin that actually has pages is
/// allowed through; enabled state and the object shape are validated by the
/// store. Options over 1 MiB of compact JSON are refused with an
/// `options_too_large:` error.
pub fn set_page_options(
    db: &SqliteDbState,
    plugin_id: &str,
    options: &Value,
) -> Result<Value, String> {
    let record = load_enabled_page_or_tab_plugin(db, plugin_id)?;
    if !options.is_object() {
        return Err("Plugin options must be a JSON object".to_string());
    }
    let size = serde_json::to_vec(options)
        .map_err(|error| format!("Plugin options are not valid JSON: {error}"))?
        .len();
    if size > MAX_PAGE_OPTIONS_BYTES {
        return Err(format!(
            "{OPTIONS_TOO_LARGE_CODE}: Plugin options are {size} bytes of compact JSON; at most 1 MiB is allowed"
        ));
    }
    let normalized = restore_moved_service_port_options(db, &record, options);
    let saved = store::set_plugin_options(db, plugin_id, &normalized)?;
    Ok(saved.options)
}

#[derive(Clone, Debug, Default)]
struct UsageBucket {
    calls: u64,
    errors: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    cost: f64,
}

impl UsageBucket {
    fn add(&mut self, other: &UsageBucket) {
        self.calls += other.calls;
        self.errors += other.errors;
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cost += other.cost;
    }

    fn total_tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

#[derive(Clone, Debug)]
struct UsageRow {
    date: String,
    app_type: String,
    provider_id: String,
    model: String,
    bucket: UsageBucket,
}

fn round_cost(cost: f64) -> f64 {
    (cost * 1_000_000.0).round() / 1_000_000.0
}

/// One day's or range's usage, merging pruned rollups with live request logs.
/// Both tables are read-only here; the gateway owns their maintenance.
fn usage_rows(
    db: &SqliteDbState,
    start_date: &str,
    end_date: &str,
) -> Result<Vec<UsageRow>, String> {
    let mut merged: BTreeMap<(String, String, String, String), UsageBucket> = BTreeMap::new();

    db.with_conn(|conn| {
        let mut detail = conn
            .prepare(
                "SELECT date(created_at, 'unixepoch', 'localtime') AS usage_date,
                        COALESCE(NULLIF(TRIM(app_type), ''), 'unknown'),
                        COALESCE(NULLIF(TRIM(provider_id), ''), 'unknown'),
                        COALESCE(NULLIF(TRIM(model), ''), 'unknown'),
                        COALESCE(SUM(usage_request_count), 0),
                        COALESCE(SUM(CASE WHEN status_code >= 400 THEN usage_request_count ELSE 0 END), 0),
                        COALESCE(SUM(input_tokens), 0),
                        COALESCE(SUM(output_tokens), 0),
                        COALESCE(SUM(cache_read_tokens), 0),
                        COALESCE(SUM(cache_creation_tokens), 0),
                        COALESCE(SUM(CAST(total_cost_usd AS REAL)), 0)
                 FROM proxy_request_logs
                 WHERE date(created_at, 'unixepoch', 'localtime') BETWEEN ?1 AND ?2
                 GROUP BY usage_date, app_type, provider_id, model",
            )
            .map_err(|error| format!("Failed to prepare the gateway usage query: {error}"))?;
        let rows = detail
            .query_map([start_date, end_date], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?.max(0) as u64,
                    row.get::<_, i64>(5)?.max(0) as u64,
                    row.get::<_, i64>(6)?.max(0) as u64,
                    row.get::<_, i64>(7)?.max(0) as u64,
                    row.get::<_, i64>(8)?.max(0) as u64,
                    row.get::<_, i64>(9)?.max(0) as u64,
                    row.get::<_, f64>(10)?.max(0.0),
                ))
            })
            .map_err(|error| format!("Failed to query gateway usage: {error}"))?;
        for row in rows {
            let (date, app_type, provider_id, model, calls, errors, input, output, cache_read, cache_write, cost) =
                row.map_err(|error| format!("Failed to read gateway usage: {error}"))?;
            merged
                .entry((date, app_type, provider_id, model))
                .or_default()
                .add(&UsageBucket {
                    calls,
                    errors,
                    input,
                    output,
                    cache_read,
                    cache_write,
                    cost,
                });
        }

        let mut rollups = conn
            .prepare(
                "SELECT date,
                        COALESCE(NULLIF(TRIM(app_type), ''), 'unknown'),
                        provider_id, model,
                        COALESCE(SUM(request_count), 0),
                        COALESCE(SUM(request_count - success_count), 0),
                        COALESCE(SUM(input_tokens), 0),
                        COALESCE(SUM(output_tokens), 0),
                        COALESCE(SUM(cache_read_tokens), 0),
                        COALESCE(SUM(cache_creation_tokens), 0),
                        COALESCE(SUM(CAST(total_cost_usd AS REAL)), 0)
                 FROM usage_daily_rollups
                 WHERE date BETWEEN ?1 AND ?2
                 GROUP BY date, app_type, provider_id, model",
            )
            .map_err(|error| format!("Failed to prepare the usage rollup query: {error}"))?;
        let rows = rollups
            .query_map([start_date, end_date], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?.max(0) as u64,
                    row.get::<_, i64>(5)?.max(0) as u64,
                    row.get::<_, i64>(6)?.max(0) as u64,
                    row.get::<_, i64>(7)?.max(0) as u64,
                    row.get::<_, i64>(8)?.max(0) as u64,
                    row.get::<_, i64>(9)?.max(0) as u64,
                    row.get::<_, f64>(10)?.max(0.0),
                ))
            })
            .map_err(|error| format!("Failed to query usage rollups: {error}"))?;
        for row in rows {
            let (date, app_type, provider_id, model, calls, errors, input, output, cache_read, cache_write, cost) =
                row.map_err(|error| format!("Failed to read usage rollup: {error}"))?;
            merged
                .entry((date, app_type, provider_id, model))
                .or_default()
                .add(&UsageBucket {
                    calls,
                    errors,
                    input,
                    output,
                    cache_read,
                    cache_write,
                    cost,
                });
        }
        Ok::<(), String>(())
    })?;

    Ok(merged
        .into_iter()
        .map(|((date, app_type, provider_id, model), bucket)| UsageRow {
            date,
            app_type,
            provider_id,
            model,
            bucket,
        })
        .collect())
}

const USAGE_MODELS_LIMIT: usize = 20;
const DAY_AGENTS_LIMIT: usize = 12;
const DAY_MODELS_LIMIT: usize = 12;

/// `usage:summary` in Magpie's shape: a period's totals plus its busiest
/// models. `days` is accepted beside `period`, and the gateway-only
/// `requests` / `totalTokens` aliases are attached for older pages.
fn usage_summary(db: &SqliteDbState, params: Option<&Value>) -> Result<Value, String> {
    let (period, days) = requested_period(params)?;
    let end = Local::now().date_naive();
    let start = end - Duration::days((days - 1) as i64);
    let rows = usage_rows(db, &date_string(start), &date_string(end))?;

    let mut total = UsageBucket::default();
    let mut by_model: BTreeMap<String, UsageBucket> = BTreeMap::new();
    for row in &rows {
        total.add(&row.bucket);
        by_model
            .entry(row.model.clone())
            .or_default()
            .add(&row.bucket);
    }

    let mut models: Vec<(String, UsageBucket)> = by_model.into_iter().collect();
    models.sort_by(|left, right| {
        right
            .1
            .calls
            .cmp(&left.1.calls)
            .then_with(|| left.0.cmp(&right.0))
    });
    let models = models
        .into_iter()
        .take(USAGE_MODELS_LIMIT)
        .map(|(model, bucket)| {
            json!({
                "model": model,
                "calls": bucket.calls,
                "input": bucket.input,
                "output": bucket.output,
                "cost": round_cost(bucket.cost),
            })
        })
        .collect::<Vec<_>>();

    Ok(json!({
        "period": period,
        "since": since_rfc3339(start),
        "calls": total.calls,
        "errors": total.errors,
        "input": total.input,
        "output": total.output,
        "cacheRead": total.cache_read,
        "cacheWrite": total.cache_write,
        "cost": round_cost(total.cost),
        "models": models,
        // Older gateway pages read these two aliases.
        "requests": total.calls,
        "totalTokens": total.total_tokens(),
    }))
}

/// Resolve `days` first (the gateway extension), then `period`.
fn requested_period(params: Option<&Value>) -> Result<(String, u32), String> {
    if let Some(raw) = params.and_then(|params| params.get("days")) {
        let days = raw
            .as_u64()
            .or_else(|| raw.as_str().and_then(|value| value.trim().parse().ok()))
            .filter(|days| (1..=365).contains(days))
            .ok_or_else(|| "days must be a number between 1 and 365".to_string())?
            as u32;
        let period = match days {
            1 => "today".to_string(),
            7 => "7d".to_string(),
            30 => "30d".to_string(),
            other => format!("{other}d"),
        };
        return Ok((period, days));
    }
    let period = params
        .and_then(|params| params.get("period"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|period| !period.is_empty())
        .unwrap_or("today");
    let days = match period {
        "today" => 1,
        "7d" => 7,
        "30d" => 30,
        other => return Err(format!("No period '{other}': today, 7d or 30d")),
    };
    Ok((period.to_string(), days))
}

fn since_rfc3339(date: NaiveDate) -> String {
    use chrono::TimeZone;
    Local
        .from_local_datetime(&date.and_hms_opt(0, 0, 0).expect("midnight is valid"))
        .single()
        .map(|at| at.to_rfc3339())
        .unwrap_or_else(|| format!("{date}T00:00:00"))
}

/// `usage:day` in Magpie's shape: one day or a span, by agent and model,
/// with the vendors' names as the Usage page shows them. The database groups
/// by this computer's local day; `tz` is accepted for compatibility.
fn usage_day(db: &SqliteDbState, params: Option<&Value>) -> Result<Value, String> {
    let today = Local::now().date_naive();
    let date = match params
        .and_then(|params| params.get("date"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(date) => NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map_err(|_| format!("Invalid date '{date}': expected YYYY-MM-DD"))?,
        None => today,
    };
    if date > today {
        return Err(format!("{date} is after today, {today}"));
    }

    let from = params
        .and_then(|params| params.get("from"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let start = match from {
        Some("all") => earliest_usage_date(db)?.map_or(date, |first| first.min(date)),
        Some(from) => {
            let from = NaiveDate::parse_from_str(from, "%Y-%m-%d")
                .map_err(|_| format!("Invalid date '{from}': expected YYYY-MM-DD"))?;
            if from > date {
                return Err(format!("{from} is after {date}"));
            }
            from
        }
        None => date,
    };

    let rows = usage_rows(db, &date_string(start), &date_string(date))?;
    let provider_names = load_provider_names(db)?;

    let mut total = UsageBucket::default();
    let mut by_agent: BTreeMap<String, (UsageBucket, BTreeMap<(String, String), UsageBucket>)> =
        BTreeMap::new();
    for row in &rows {
        total.add(&row.bucket);
        let agent = by_agent.entry(row.app_type.clone()).or_default();
        agent.0.add(&row.bucket);
        agent
            .1
            .entry((row.provider_id.clone(), row.model.clone()))
            .or_default()
            .add(&row.bucket);
    }

    // Magpie's `days` is the 53-week heatmap ending at `date`, not the span
    // the totals cover: a day card uses it for streaks and an average day.
    let mut by_day: BTreeMap<String, UsageBucket> = BTreeMap::new();
    for row in usage_rows(db, &date_string(heatmap_since(today)), &date_string(date))? {
        by_day.entry(row.date).or_default().add(&row.bucket);
    }

    let mut agents: Vec<(String, UsageBucket, BTreeMap<(String, String), UsageBucket>)> = by_agent
        .into_iter()
        .map(|(id, (bucket, models))| (id, bucket, models))
        .collect();
    agents.sort_by(|left, right| {
        right
            .1
            .total_tokens()
            .cmp(&left.1.total_tokens())
            .then_with(|| left.0.cmp(&right.0))
    });
    let more_agents = agents.len().saturating_sub(DAY_AGENTS_LIMIT);
    let agents = agents
        .into_iter()
        .take(DAY_AGENTS_LIMIT)
        .map(|(id, bucket, by_model)| {
            let mut models: Vec<((String, String), UsageBucket)> = by_model.into_iter().collect();
            models.sort_by(|left, right| {
                right
                    .1
                    .calls
                    .cmp(&left.1.calls)
                    .then_with(|| left.0.cmp(&right.0))
            });
            let more_models = models.len().saturating_sub(DAY_MODELS_LIMIT);
            let models = models
                .into_iter()
                .take(DAY_MODELS_LIMIT)
                .map(|((provider, model), bucket)| {
                    let provider_name = provider_names
                        .get(&provider)
                        .cloned()
                        .unwrap_or_else(|| provider.clone());
                    json!({
                        "model": model,
                        "provider": provider,
                        "providerName": provider_name,
                        "icon": "generic",
                        "calls": bucket.calls,
                        "errors": bucket.errors,
                        "input": bucket.input,
                        "output": bucket.output,
                        "cacheRead": bucket.cache_read,
                        "cacheWrite": bucket.cache_write,
                        "reasoning": 0,
                        "cost": round_cost(bucket.cost),
                        "unpriced": 0,
                        "cacheUnknown": 0,
                    })
                })
                .collect::<Vec<_>>();
            let mut agent = json!({
                "id": id,
                "name": id,
                "icon": "generic",
                "calls": bucket.calls,
                "errors": bucket.errors,
                "input": bucket.input,
                "output": bucket.output,
                "cacheRead": bucket.cache_read,
                "cacheWrite": bucket.cache_write,
                "reasoning": 0,
                "cost": round_cost(bucket.cost),
                "unpriced": 0,
                "cacheUnknown": 0,
                "models": models,
            });
            if more_models > 0 {
                agent["moreModels"] = json!(more_models);
            }
            agent
        })
        .collect::<Vec<_>>();

    let days = by_day
        .into_iter()
        .filter(|(_, bucket)| bucket.calls > 0)
        .map(|(date, bucket)| {
            json!({
                "date": date,
                "calls": bucket.calls,
                "tokens": bucket.total_tokens(),
                "cost": round_cost(bucket.cost),
            })
        })
        .collect::<Vec<_>>();

    let mut payload = json!({
        "from": date_string(start),
        "date": date_string(date),
        "today": date_string(today),
        "calls": total.calls,
        "errors": total.errors,
        "input": total.input,
        "output": total.output,
        "cacheRead": total.cache_read,
        "cacheWrite": total.cache_write,
        "reasoning": 0,
        "cost": round_cost(total.cost),
        "unpriced": 0,
        "cacheUnknown": 0,
        "agents": agents,
        "days": days,
        "icons": {},
        "currency": "USD",
        "rate": 1.0,
        // Older gateway pages read these two aliases.
        "requests": total.calls,
        "totalTokens": total.total_tokens(),
    });
    if more_agents > 0 {
        payload["moreAgents"] = json!(more_agents);
    }
    Ok(payload)
}

/// The first day any usage was recorded, for `from: "all"`.
fn earliest_usage_date(db: &SqliteDbState) -> Result<Option<NaiveDate>, String> {
    let earliest = db.with_conn(|conn| {
        conn.query_row(
            "SELECT MIN(day) FROM (
                SELECT MIN(date(created_at, 'unixepoch', 'localtime')) AS day FROM proxy_request_logs
                UNION ALL
                SELECT MIN(date) AS day FROM usage_daily_rollups
             )",
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .map_err(|error| format!("Failed to query the first usage day: {error}"))
    })?;
    Ok(earliest.and_then(|day| NaiveDate::parse_from_str(&day, "%Y-%m-%d").ok()))
}

fn date_string(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// Magpie's heatmap span: 53 weeks, starting on the Monday 52 weeks before
/// this week's Monday.
fn heatmap_since(today: NaiveDate) -> NaiveDate {
    today - Duration::days(today.weekday().num_days_from_monday() as i64 + 7 * 52)
}

/// Configured providers as the UI knows them: id, name, CLI and whether they
/// are active. The `data` JSONB is never echoed, so no key can leak.
fn providers_list(db: &SqliteDbState) -> Result<Value, String> {
    let providers = db.with_conn(|conn| {
        let mut statement = conn
            .prepare(
                "SELECT cli_key, id,
                        COALESCE(json_extract(data, '$.name'), id),
                        COALESCE(CAST(json_extract(data, '$.is_applied') AS INTEGER), 0),
                        COALESCE(CAST(json_extract(data, '$.is_disabled') AS INTEGER), 0)
                 FROM cli_provider
                 ORDER BY cli_key, id",
            )
            .map_err(|error| format!("Failed to prepare the provider query: {error}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|error| format!("Failed to query providers: {error}"))?;
        let mut providers = Vec::new();
        for row in rows {
            let (cli_key, id, name, applied, disabled) =
                row.map_err(|error| format!("Failed to read provider: {error}"))?;
            providers.push(json!({
                "id": id,
                "name": name
                    .map(|name| name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| id.clone()),
                "cliKey": cli_key,
                "enabled": applied != 0 && disabled == 0,
            }));
        }
        Ok(providers)
    })?;
    Ok(Value::Array(providers))
}

fn load_provider_names(db: &SqliteDbState) -> Result<HashMap<String, String>, String> {
    db.with_conn(|conn| {
        let mut statement = conn
            .prepare("SELECT id, COALESCE(json_extract(data, '$.name'), id) FROM cli_provider")
            .map_err(|error| format!("Failed to prepare the provider name query: {error}"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(|error| format!("Failed to query provider names: {error}"))?;
        let mut names = HashMap::new();
        for row in rows {
            let (id, name) =
                row.map_err(|error| format!("Failed to read provider name: {error}"))?;
            if let Some(name) = name
                .map(|name| name.trim().to_string())
                .filter(|n| !n.is_empty())
            {
                names.entry(id).or_insert(name);
            }
        }
        Ok(names)
    })
}

// ---- page-side images -------------------------------------------------------

fn decode_image_base64(data_base64: &str) -> Result<Vec<u8>, String> {
    let payload = data_base64.trim();
    let payload = match payload.split_once(',') {
        Some((header, body)) if header.starts_with("data:") && header.contains(";base64") => body,
        _ => payload,
    };
    if payload.len() > MAX_IMAGE_BYTES * 4 / 3 + 1024 {
        return Err(format!(
            "The picture is larger than {} MB",
            MAX_IMAGE_BYTES >> 20
        ));
    }
    let bytes = BASE64
        .decode(payload.trim())
        .map_err(|error| format!("The picture is not valid base64: {error}"))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "The picture is larger than {} MB",
            MAX_IMAGE_BYTES >> 20
        ));
    }
    Ok(bytes)
}

/// Largest picture a page may hand the host, per side. A 20 MB PNG can decode
/// into gigabytes of RGBA; the dimensions are checked before any pixels are.
const MAX_IMAGE_DIMENSION: u32 = 8192;

fn decode_rgba(bytes: &[u8]) -> Result<image::RgbaImage, String> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("The picture could not be read: {error}"))?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|error| format!("The picture could not be decoded: {error}"))?;
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(format!(
            "The picture is {width}x{height}; at most {MAX_IMAGE_DIMENSION}x{MAX_IMAGE_DIMENSION} is allowed"
        ));
    }
    let image = image::load_from_memory(bytes)
        .map_err(|error| format!("The picture could not be decoded: {error}"))?;
    Ok(image.to_rgba8())
}

/// Put a page's picture on the system clipboard.
pub fn copy_image_base64(data_base64: &str) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let bytes = decode_image_base64(data_base64)?;
        let rgba = decode_rgba(&bytes)?;
        let width = rgba.width() as usize;
        let height = rgba.height() as usize;
        let mut clipboard = arboard::Clipboard::new()
            .map_err(|error| format!("Failed to open the system clipboard: {error}"))?;
        clipboard
            .set_image(arboard::ImageData {
                width,
                height,
                bytes: std::borrow::Cow::Owned(rgba.into_raw()),
            })
            .map_err(|error| format!("Failed to copy the picture: {error}"))
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = data_base64;
        Err("unsupported_in_headless: system clipboard is not available in headless mode".to_string())
    }
}

/// Save a page's picture in Downloads (or Desktop / home) as a PNG and return
/// the absolute path. Existing files are never overwritten.
pub fn save_image_base64(data_base64: &str, filename: Option<&str>) -> Result<String, String> {
    let bytes = decode_image_base64(data_base64)?;
    let rgba = decode_rgba(&bytes)?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| format!("Failed to encode the picture: {error}"))?;

    let directory = dirs::download_dir()
        .or_else(dirs::desktop_dir)
        .or_else(dirs::home_dir)
        .ok_or_else(|| "No Downloads, Desktop or home folder is available".to_string())?;
    let path = save_png_to_dir(&directory, filename, &png)?;
    Ok(path.to_string_lossy().to_string())
}

fn save_png_to_dir(
    directory: &Path,
    filename: Option<&str>,
    png: &[u8],
) -> Result<PathBuf, String> {
    fs::create_dir_all(directory)
        .map_err(|error| format!("Failed to create '{}': {error}", directory.display()))?;
    let base = sanitize_image_filename(filename);
    for index in 0..1000 {
        let name = if index == 0 {
            format!("{base}.png")
        } else {
            format!("{base}-{index}.png")
        };
        let path = directory.join(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(png)
                    .map_err(|error| format!("Failed to write '{}': {error}", path.display()))?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Failed to create '{}': {error}", path.display())),
        }
    }
    Err("Too many files with that name in the Downloads folder".to_string())
}

/// A page's suggested file name, stripped to something a file system accepts
/// on every platform. Empty, reserved or path-like names become `magpie`.
pub fn sanitize_image_filename(asked: Option<&str>) -> String {
    let asked = asked.unwrap_or("magpie").trim();
    let lower = asked.to_ascii_lowercase();
    let stem = if lower.ends_with(".png") {
        &asked[..asked.len() - 4]
    } else {
        asked
    };

    let mut cleaned = String::new();
    for character in stem.chars() {
        if character.is_control()
            || matches!(
                character,
                '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
            )
        {
            cleaned.push('-');
        } else {
            cleaned.push(character);
        }
    }
    let trimmed = cleaned
        .trim_matches(|character: char| character == ' ' || character == '.' || character == '-');
    let mut name: String = trimmed.chars().take(80).collect();
    name = name
        .trim_matches(|character: char| character == ' ' || character == '.' || character == '-')
        .to_string();
    if name.is_empty() {
        return "magpie".to_string();
    }
    if is_reserved_windows_name(&name) {
        return format!("_{name}");
    }
    name
}

fn is_reserved_windows_name(name: &str) -> bool {
    let upper = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim()
        .to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper[3..]
                .chars()
                .all(|character| character.is_ascii_digit()))
}

/// Permissions for the custom-channel / plugin-account quota surface.
pub const CHANNELS_QUOTA_READ_PERMISSION: &str = "channels:quota:read";
pub const CHANNELS_QUOTA_WRITE_PERMISSION: &str = "channels:quota:write";

/// Sanitized quota view returned to plugins. Never contains plaintext keys or
/// account credentials.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelQuotasBridgeResult {
    pub plugin_accounts: Vec<PluginAccountSummary>,
    pub custom_channels: Vec<ChannelQuotaRecord>,
}

fn require_plugin_permission(
    db: &SqliteDbState,
    plugin_id: &str,
    permission: &str,
) -> Result<InstalledPluginRecord, String> {
    let plugin_id = plugin_id.trim();
    if plugin_id.is_empty() {
        return Err("Plugin id cannot be empty".to_string());
    }
    let plugin = store::get_installed_plugin(db, plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    if !plugin.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    if !plugin.permissions.iter().any(|item| item == permission) {
        return Err(format!(
            "Plugin '{}' does not declare the '{permission}' permission",
            plugin.display_name
        ));
    }
    Ok(plugin)
}

/// `channels:quota:read` bridge: merged sanitized snapshots for signed-in
/// plugin accounts and custom channels with cached quota data.
pub fn channels_list_quotas(
    manager: &PluginManagerState,
    plugin_id: &str,
) -> Result<ChannelQuotasBridgeResult, String> {
    let plugin_id = plugin_id.trim();
    require_plugin_permission(
        manager.db(),
        plugin_id,
        CHANNELS_QUOTA_READ_PERMISSION,
    )?;
    let plugin_accounts = plugin_auth::list_accounts(manager.db(), manager.paths())?;
    let custom_channels =
        super::channel_usage::list_quotas_for_existing_channels(manager)?;
    Ok(ChannelQuotasBridgeResult {
        plugin_accounts,
        custom_channels,
    })
}

/// `channels:quota:write` bridge: validate and store one plugin-reported
/// quota snapshot for an existing custom channel. The stored source is always
/// `"plugin"` with this plugin's id; payload `source` fields are ignored.
pub fn channels_report_quota(
    manager: &PluginManagerState,
    plugin_id: &str,
    channel_id: &str,
    payload: &Value,
) -> Result<ChannelKeyQuotaSnapshot, String> {
    let plugin_id = plugin_id.trim();
    require_plugin_permission(
        manager.db(),
        plugin_id,
        CHANNELS_QUOTA_WRITE_PERMISSION,
    )?;
    let channel_id = channel_id.trim();
    if channel_id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    if custom_channels::get_custom_channel_record(manager.db(), channel_id)?.is_none() {
        return Err(format!("Custom channel '{channel_id}' was not found"));
    }
    usage_cache::record_plugin_report(
        manager.paths(),
        plugin_id,
        channel_id,
        payload,
        Utc::now(),
    )
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_page_bridge_channels_list_quotas(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
) -> Result<ChannelQuotasBridgeResult, String> {
    channels_list_quotas(manager.inner(), &plugin_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_page_bridge_channels_report_quota<R: crate::host::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    channel_id: String,
    payload: Value,
) -> Result<ChannelKeyQuotaSnapshot, String> {
    let snapshot = channels_report_quota(manager.inner(), &plugin_id, &channel_id, &payload)?;
    let _ = app.emit("config-changed", "custom-channel-quotas");
    Ok(snapshot)
}

/// Permission for the read-only gateway statistics bridge.
pub const GATEWAY_STATS_READ_PERMISSION: &str = "gateway:stats:read";

struct GatewayStatsParams {
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<crate::coding::proxy_gateway::types::GatewayUsageToolFilter>,
    group_by: Option<crate::coding::proxy_gateway::types::GatewayModelStatsGroupBy>,
}

fn param_i64(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .as_i64()
        .or_else(|| value.as_f64().filter(|number| number.is_finite()).map(|number| number as i64))
}

fn parse_gateway_stats_params(params: Option<&Value>) -> Result<GatewayStatsParams, String> {
    let object = match params {
        None | Some(Value::Null) => None,
        Some(Value::Object(object)) => Some(object),
        Some(_) => return Err("Gateway stats params must be a JSON object".to_string()),
    };
    let get = |camel: &str, snake: &str| {
        object.and_then(|object| object.get(camel).or_else(|| object.get(snake)))
    };
    let start_date = param_i64(get("startDate", "start_date"));
    let end_date = param_i64(get("endDate", "end_date"));
    let cli_key = match get("cliKey", "cli_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => Some(
            serde_json::from_value::<crate::coding::proxy_gateway::types::GatewayUsageToolFilter>(
                Value::String(raw.to_string()),
            )
            .map_err(|error| format!("Invalid cliKey: {error}"))?,
        ),
        None => None,
    };
    let group_by = match get("groupBy", "group_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => Some(
            serde_json::from_value::<
                crate::coding::proxy_gateway::types::GatewayModelStatsGroupBy,
            >(Value::String(raw.to_string()))
            .map_err(|error| format!("Invalid groupBy: {error}"))?,
        ),
        None => None,
    };
    Ok(GatewayStatsParams {
        start_date,
        end_date,
        cli_key,
        group_by,
    })
}

fn gateway_stats_value<T: Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| format!("Failed to serialize gateway stats: {error}"))
}

/// Read-only gateway statistics bridge (`gateway:stats:read`).
///
/// Every action calls the exact `proxy_gateway::usage_stats` functions used by
/// the gateway home page so the widget reads the same numbers, filters and
/// session-usage toggle as the built-in statistics page.
pub fn gateway_stats_query(
    manager: &PluginManagerState,
    plugin_id: &str,
    action: &str,
    params: Option<&Value>,
) -> Result<Value, String> {
    let plugin_id = plugin_id.trim();
    require_plugin_permission(manager.db(), plugin_id, GATEWAY_STATS_READ_PERMISSION)?;
    let db = manager.db();
    let include_session = crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state(
        db,
    )?
    .session_usage_enabled;

    match action.trim() {
        "summary" => {
            let params = parse_gateway_stats_params(params)?;
            gateway_stats_value(crate::coding::proxy_gateway::usage_stats::usage_summary(
                db,
                params.start_date,
                params.end_date,
                params.cli_key.as_ref(),
                include_session,
            )?)
        }
        "trends" => {
            let params = parse_gateway_stats_params(params)?;
            gateway_stats_value(crate::coding::proxy_gateway::usage_stats::usage_trends(
                db,
                params.start_date,
                params.end_date,
                params.cli_key.as_ref(),
                include_session,
            )?)
        }
        "providerStats" => {
            let params = parse_gateway_stats_params(params)?;
            let plugin_rows = manager.gateway().cached_provider_rows();
            gateway_stats_value(
                crate::coding::proxy_gateway::usage_stats::provider_stats_with_plugin_rows(
                    db,
                    params.start_date,
                    params.end_date,
                    params.cli_key.as_ref(),
                    include_session,
                    &plugin_rows,
                )?,
            )
        }
        "modelStats" => {
            let params = parse_gateway_stats_params(params)?;
            let plugin_rows = manager.gateway().cached_provider_rows();
            gateway_stats_value(
                crate::coding::proxy_gateway::usage_stats::model_stats_with_options(
                    db,
                    params.start_date,
                    params.end_date,
                    params.cli_key.as_ref(),
                    include_session,
                    params.group_by.unwrap_or_default(),
                    &plugin_rows,
                )?,
            )
        }
        "projectStats" => {
            let params = parse_gateway_stats_params(params)?;
            gateway_stats_value(crate::coding::proxy_gateway::usage_stats::project_stats(
                db,
                params.start_date,
                params.end_date,
                params.cli_key.as_ref(),
                include_session,
            )?)
        }
        "summaryByCli" => {
            let params = parse_gateway_stats_params(params)?;
            gateway_stats_value(
                crate::coding::proxy_gateway::usage_stats::usage_summary_by_cli(
                    db,
                    params.start_date,
                    params.end_date,
                    include_session,
                )?,
            )
        }
        "tools" => {
            let agents = crate::plugins::agent_commands::active_agents(manager)?;
            let dynamic = crate::coding::proxy_gateway::usage_stats::list_dynamic_usage_tools(
                db,
                &agents,
                include_session,
            )?;
            let built_in = crate::coding::proxy_gateway::types::GatewayUsageTool::all()
                .into_iter()
                .map(|tool| tool.as_str().to_string())
                .collect::<Vec<_>>();
            Ok(json!({
                "builtIn": built_in,
                "dynamic": dynamic,
            }))
        }
        other => Err(format!("Unsupported gateway stats action '{other}'")),
    }
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_page_bridge_gateway_stats(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    action: String,
    params: Option<Value>,
) -> Result<Value, String> {
    gateway_stats_query(manager.inner(), &plugin_id, &action, params.as_ref())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_page_bridge_notify_send(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    title: Option<String>,
    body: Option<String>,
    data: Option<Value>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    super::tasks::notify::send_plugin_notification(
        Some(&app),
        &manager,
        &plugin_id,
        None,
        "plugin",
        title.as_deref().unwrap_or(""),
        body.as_deref().unwrap_or(""),
        data.as_ref(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::{Cli, DbTable};
    use crate::plugins::types::{PluginKind, PluginPagePolicy};

    fn test_manager() -> (super::super::PluginManagerState, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        (PluginManager::new(db, root.path().to_path_buf()), root)
    }

    fn insert_page_plugin(db: &SqliteDbState, id: &str, permissions: Vec<String>, enabled: bool) {
        store::upsert_installed_plugin(
            db,
            &InstalledPluginRecord {
                id: id.to_string(),
                package_name: id.to_string(),
                display_name: "Page Demo".to_string(),
                version: "1.2.3".to_string(),
                kind: PluginKind::Page,
                enabled,
                source_type: "local".to_string(),
                pages: vec![PluginPageManifest {
                    id: "default".to_string(),
                    title: "Daily".to_string(),
                    entry_file: "index.html".to_string(),
                    ..PluginPageManifest::default()
                }],
                permissions,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    fn insert_rollup(db: &SqliteDbState, date: &str) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, request_count, success_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, avg_latency_ms
                ) VALUES (?1, 'claude', 'provider-alpha', 'model-alpha', 4, 4, 100, 50, 10, 5, '0.25', 100)",
                [date],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .unwrap();
    }

    #[test]
    fn permission_gate_rejects_undeclared_and_unknown_reads() {
        let (manager, _root) = test_manager();
        insert_page_plugin(
            manager.db(),
            "page-demo",
            vec!["usage:summary".to_string()],
            true,
        );

        let error = read_scope(manager.db(), &manager, "page-demo", "usage:day", None).unwrap_err();
        assert!(error.contains("does not declare"), "{error}");

        let error =
            read_scope(manager.db(), &manager, "page-demo", "secrets:list", None).unwrap_err();
        assert!(error.contains("not supported"), "{error}");

        let value = read_scope(manager.db(), &manager, "page-demo", "usage:summary", None).unwrap();
        assert_eq!(value["period"], "today");
        assert_eq!(value["requests"], 0);
        assert_eq!(value["totalTokens"], 0);
        assert_eq!(value["models"].as_array().unwrap().len(), 0);
        assert_eq!(value["cost"], 0.0);
    }

    #[test]
    fn disabled_plugins_refuse_every_read() {
        let (manager, _root) = test_manager();
        insert_page_plugin(
            manager.db(),
            "page-demo",
            vec!["usage:summary".to_string()],
            false,
        );
        let error =
            read_scope(manager.db(), &manager, "page-demo", "usage:summary", None).unwrap_err();
        assert!(error.contains("disabled"), "{error}");
    }

    #[test]
    fn usage_reads_merge_rollups_and_live_logs() {
        let (manager, _root) = test_manager();
        insert_page_plugin(
            manager.db(),
            "page-demo",
            vec!["usage:summary".to_string(), "usage:day".to_string()],
            true,
        );
        let today = date_string(Local::now().date_naive());
        insert_rollup(manager.db(), &today);
        // Outside the 7d summary but inside the day card's 53-week heatmap.
        let ten_days_ago = date_string(Local::now().date_naive() - Duration::days(10));
        insert_rollup(manager.db(), &ten_days_ago);

        manager
            .db()
            .with_conn(|conn| {
                let now = Local::now().timestamp();
                conn.execute(
                    "INSERT INTO proxy_request_logs (
                        request_id, provider_id, app_type, model, input_tokens, output_tokens,
                        cache_read_tokens, cache_creation_tokens, total_cost_usd,
                        status_code, created_at, usage_request_count
                    ) VALUES (
                        'req-1', 'provider-beta', 'codex', 'model-beta', 20, 10,
                        2, 1, '0.5', 200, ?1, 1
                    )",
                    [now],
                )
                .map(|_| ())
                .map_err(|error| error.to_string())
            })
            .unwrap();

        let summary = read_scope(
            manager.db(),
            &manager,
            "page-demo",
            "usage:summary",
            Some(&json!({"period": "7d"})),
        )
        .unwrap();
        assert_eq!(summary["period"], "7d");
        assert_eq!(summary["requests"], 5);
        assert_eq!(summary["calls"], 5);
        assert_eq!(summary["input"], 120);
        assert_eq!(summary["output"], 60);
        assert_eq!(summary["cacheRead"], 12);
        assert_eq!(summary["cacheWrite"], 6);
        assert_eq!(summary["totalTokens"], 198);
        assert_eq!(summary["cost"], 0.75);
        let models = summary["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["model"], "model-alpha");
        assert_eq!(models[0]["calls"], 4);

        let day = read_scope(
            manager.db(),
            &manager,
            "page-demo",
            "usage:day",
            Some(&json!({"date": today})),
        )
        .unwrap();
        assert_eq!(day["date"], today);
        assert_eq!(day["from"], today);
        assert_eq!(day["requests"], 5);
        assert_eq!(day["calls"], 5);
        let agents = day["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[0]["id"], "claude");
        assert_eq!(agents[0]["calls"], 4);
        assert_eq!(agents[0]["models"][0]["provider"], "provider-alpha");
        assert_eq!(agents[0]["models"][0]["unpriced"], 0);
        assert!(agents[0].get("moreModels").is_none());
        assert_eq!(agents[1]["id"], "codex");
        assert_eq!(agents[1]["models"][0]["provider"], "provider-beta");
        assert!(day.get("moreAgents").is_none());
        let days = day["days"].as_array().unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0]["date"], ten_days_ago);
        assert_eq!(days[1]["date"], today);
        assert_eq!(days[1]["tokens"], 198);
        assert_eq!(day["currency"], "USD");

        let bad = read_scope(
            manager.db(),
            &manager,
            "page-demo",
            "usage:day",
            Some(&json!({"date": "not-a-date"})),
        )
        .unwrap_err();
        assert!(bad.contains("Invalid date"), "{bad}");
    }

    #[test]
    fn providers_list_does_not_leak_credentials() {
        let (manager, _root) = test_manager();
        insert_page_plugin(
            manager.db(),
            "page-demo",
            vec!["providers:list".to_string()],
            true,
        );
        manager
            .db()
            .with_conn(|conn| {
                crate::db::helpers::db_put(
                    conn,
                    DbTable::CliProvider(Cli::Claude),
                    "provider-alpha",
                    &json!({
                        "name": "Alpha",
                        "api_key": "sk-super-secret",
                        "auth": {"token": "tok-secret"},
                        "is_applied": true,
                    }),
                )
            })
            .unwrap();

        let value =
            read_scope(manager.db(), &manager, "page-demo", "providers:list", None).unwrap();
        let text = value.to_string();
        assert!(!text.contains("sk-super-secret"));
        assert!(!text.contains("tok-secret"));
        assert!(!text.contains("api_key"));
        assert_eq!(value[0]["id"], "provider-alpha");
        assert_eq!(value[0]["name"], "Alpha");
        assert_eq!(value[0]["cliKey"], "claude");
        assert_eq!(value[0]["enabled"], true);
    }

    #[test]
    fn image_filenames_are_cleaned_and_never_overwrite() {
        assert_eq!(sanitize_image_filename(Some("../evil?.png")), "evil");
        assert_eq!(
            sanitize_image_filename(Some("  report:2026/final.png  ")),
            "report-2026-final"
        );
        assert_eq!(sanitize_image_filename(Some("....")), "magpie");
        assert_eq!(sanitize_image_filename(None), "magpie");
        assert_eq!(sanitize_image_filename(Some("con")), "_con");
        let long = "a".repeat(120);
        assert_eq!(sanitize_image_filename(Some(&long)).chars().count(), 80);

        let root = tempfile::tempdir().unwrap();
        let first = save_png_to_dir(root.path(), Some("card.png"), b"png-one").unwrap();
        let second = save_png_to_dir(root.path(), Some("card.png"), b"png-two").unwrap();
        assert_eq!(first.file_name().unwrap(), "card.png");
        assert_eq!(second.file_name().unwrap(), "card-1.png");
        assert_eq!(fs::read(&first).unwrap(), b"png-one");
        assert_eq!(fs::read(&second).unwrap(), b"png-two");
    }

    #[test]
    fn data_url_prefixes_and_sizes_are_validated() {
        let png = BASE64.encode(b"not really a png");
        assert_eq!(
            decode_image_base64(&format!("data:image/png;base64,{png}")).unwrap(),
            b"not really a png"
        );
        assert_eq!(decode_image_base64(&png).unwrap(), b"not really a png");
        assert!(decode_image_base64("***").is_err());
    }

    #[test]
    fn service_port_follows_the_declared_option() {
        let page = PluginPageManifest {
            service_port: Some(3477),
            service_option: Some("port".to_string()),
            ..PluginPageManifest::default()
        };
        assert_eq!(resolve_service_port(&page, &json!({})), Some(3477));
        assert_eq!(
            resolve_service_port(&page, &json!({"port": 4000})),
            Some(4000)
        );
        assert_eq!(
            resolve_service_port(&page, &json!({"port": "4001"})),
            Some(4001)
        );
        assert_eq!(
            resolve_service_port(&page, &json!({"port": "nope"})),
            Some(3477)
        );

        let no_option = PluginPageManifest {
            service_port: Some(5000),
            service_option: None,
            ..PluginPageManifest::default()
        };
        assert_eq!(
            resolve_service_port(&no_option, &json!({"port": 1})),
            Some(5000)
        );
        assert_eq!(
            resolve_service_port(&PluginPageManifest::default(), &json!({})),
            None
        );
    }

    static SERVICE_PORT_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_service_port_tests() -> std::sync::MutexGuard<'static, ()> {
        let guard = SERVICE_PORT_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        clear_moved_service_ports_for_tests();
        guard
    }

    fn insert_service_plugin(
        db: &SqliteDbState,
        id: &str,
        enabled: bool,
        sort_order: Option<i64>,
        service_port: u16,
        service_option: Option<&str>,
        options: Value,
    ) -> InstalledPluginRecord {
        let mut record = InstalledPluginRecord {
            id: id.to_string(),
            package_name: id.to_string(),
            display_name: id.to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Page,
            enabled,
            source_type: "local".to_string(),
            has_provider_entry: true,
            pages: vec![PluginPageManifest {
                id: "default".to_string(),
                title: "Service".to_string(),
                entry_file: "index.html".to_string(),
                service_port: Some(service_port),
                service_option: service_option.map(str::to_string),
                ..PluginPageManifest::default()
            }],
            options,
            ..InstalledPluginRecord::default()
        };
        record.sort_order = sort_order;
        store::upsert_installed_plugin(db, &record).unwrap()
    }

    #[test]
    fn conflicting_page_service_ports_move_apart_and_stay_cached() {
        let _guard = lock_service_port_tests();
        let (manager, _root) = test_manager();
        let db = manager.db();
        let pulse = insert_service_plugin(
            db,
            "svc-pulse",
            true,
            Some(0),
            3498,
            Some("port"),
            json!({}),
        );
        let wall = insert_service_plugin(
            db,
            "svc-wall",
            true,
            Some(1),
            3498,
            Some("port"),
            json!({"siteUrl": "x"}),
        );

        assert_eq!(
            resolve_effective_service_port(db, "svc-pulse", &pulse.pages[0], &pulse.options),
            Some(3498)
        );
        let moved = resolve_effective_service_port(db, "svc-wall", &wall.pages[0], &wall.options)
            .expect("the second plugin on the same port must move");
        assert_ne!(moved, 3498);
        assert!(moved > 0);
        // Asked again, the moved service keeps the same port.
        assert_eq!(
            resolve_effective_service_port(db, "svc-wall", &wall.pages[0], &wall.options),
            Some(moved)
        );
        // Runtime options carry the moved port; stored options stay clean.
        let effective = effective_runtime_options_for_plugin(db, &wall);
        assert_eq!(effective["port"], json!(moved));
        assert_eq!(effective["siteUrl"], json!("x"));
        assert!(wall.options.get("port").is_none());
        assert_eq!(effective_runtime_options_for_plugin(db, &pulse), json!({}));

        // Writing the package's own port as an option is not a user choice.
        for options in [json!({"port": 3498}), json!({"port": "3498"})] {
            let mut record = wall.clone();
            record.options = options;
            store::upsert_installed_plugin(db, &record).unwrap();
            assert_eq!(
                resolve_effective_service_port(db, "svc-wall", &record.pages[0], &record.options),
                Some(moved)
            );
        }
    }

    #[test]
    fn user_chosen_or_unmovable_ports_are_not_moved() {
        let _guard = lock_service_port_tests();
        let (manager, _root) = test_manager();
        let db = manager.db();
        // The user-chosen port stays; the later default on another port keeps it.
        let chosen_first = insert_service_plugin(
            db,
            "svc-first",
            true,
            Some(0),
            3498,
            Some("port"),
            json!({"port": 4000}),
        );
        let later_default = insert_service_plugin(
            db,
            "svc-later",
            true,
            Some(1),
            3498,
            Some("port"),
            json!({}),
        );
        assert_eq!(
            resolve_effective_service_port(
                db,
                "svc-first",
                &chosen_first.pages[0],
                &chosen_first.options,
            ),
            Some(4000)
        );
        assert_eq!(
            resolve_effective_service_port(
                db,
                "svc-later",
                &later_default.pages[0],
                &later_default.options,
            ),
            Some(3498)
        );

        // Two plugins the user put on one port stay there; a third default on
        // that port moves off it.
        let kept = insert_service_plugin(
            db,
            "svc-kept",
            true,
            Some(2),
            4500,
            Some("port"),
            json!({}),
        );
        let user_same = insert_service_plugin(
            db,
            "svc-user-same",
            true,
            Some(3),
            4500,
            Some("port"),
            json!({"port": 4600}),
        );
        let late = insert_service_plugin(
            db,
            "svc-late",
            true,
            Some(4),
            4500,
            Some("port"),
            json!({}),
        );
        assert_eq!(
            resolve_effective_service_port(db, "svc-kept", &kept.pages[0], &kept.options),
            Some(4500)
        );
        assert_eq!(
            resolve_effective_service_port(
                db,
                "svc-user-same",
                &user_same.pages[0],
                &user_same.options,
            ),
            Some(4600)
        );
        let moved = resolve_effective_service_port(db, "svc-late", &late.pages[0], &late.options)
            .unwrap();
        assert_ne!(moved, 4500);
        assert_ne!(moved, 4600);

        // A page without a service_option cannot move and claims its port
        // before an earlier movable plugin on the same port.
        let movable_early = insert_service_plugin(
            db,
            "svc-movable-early",
            true,
            Some(5),
            4700,
            Some("port"),
            json!({}),
        );
        let fixed_late = insert_service_plugin(
            db,
            "svc-fixed-late",
            true,
            Some(6),
            4700,
            None,
            json!({}),
        );
        assert_eq!(
            resolve_effective_service_port(
                db,
                "svc-fixed-late",
                &fixed_late.pages[0],
                &fixed_late.options,
            ),
            Some(4700)
        );
        let moved_early = resolve_effective_service_port(
            db,
            "svc-movable-early",
            &movable_early.pages[0],
            &movable_early.options,
        )
        .unwrap();
        assert_ne!(moved_early, 4700);
    }

    #[test]
    fn disabling_the_first_plugin_releases_the_moved_service_port() {
        let _guard = lock_service_port_tests();
        let (manager, _root) = test_manager();
        let db = manager.db();
        let pulse = insert_service_plugin(
            db,
            "svc-pulse",
            true,
            Some(0),
            3498,
            Some("port"),
            json!({}),
        );
        let wall = insert_service_plugin(
            db,
            "svc-wall",
            true,
            Some(1),
            3498,
            Some("port"),
            json!({}),
        );
        let moved =
            resolve_effective_service_port(db, "svc-wall", &wall.pages[0], &wall.options).unwrap();
        assert_ne!(moved, 3498);

        store::set_plugin_enabled(db, "svc-pulse", false).unwrap();
        assert_eq!(
            resolve_effective_service_port(db, "svc-wall", &wall.pages[0], &wall.options),
            Some(3498)
        );
        let effective = effective_runtime_options_for_plugin(db, &wall);
        assert!(effective.get("port").is_none());

        // Re-enabling the first plugin moves the second one off the port again.
        store::set_plugin_enabled(db, "svc-pulse", true).unwrap();
        assert_eq!(
            resolve_effective_service_port(db, "svc-pulse", &pulse.pages[0], &pulse.options),
            Some(3498)
        );
        let moved_again =
            resolve_effective_service_port(db, "svc-wall", &wall.pages[0], &wall.options).unwrap();
        assert_ne!(moved_again, 3498);
    }

    #[test]
    fn set_page_options_does_not_persist_the_temporary_moved_port() {
        let _guard = lock_service_port_tests();
        let (manager, _root) = test_manager();
        let db = manager.db();
        let _pulse = insert_service_plugin(
            db,
            "svc-pulse",
            true,
            Some(0),
            3498,
            Some("port"),
            json!({}),
        );
        let wall = insert_service_plugin(
            db,
            "svc-wall",
            true,
            Some(1),
            3498,
            Some("port"),
            json!({"siteUrl": "a"}),
        );
        let moved =
            resolve_effective_service_port(db, "svc-wall", &wall.pages[0], &wall.options).unwrap();
        assert_ne!(moved, 3498);

        // The page echoes the temporary port together with a real option change.
        let saved =
            set_page_options(db, "svc-wall", &json!({"siteUrl": "b", "port": moved})).unwrap();
        assert_eq!(saved, json!({"siteUrl": "b"}));
        let stored = store::get_installed_plugin(db, "svc-wall")
            .unwrap()
            .unwrap();
        assert!(stored.options.get("port").is_none());
        assert_eq!(stored.options["siteUrl"], json!("b"));
        assert_eq!(
            resolve_effective_service_port(db, "svc-wall", &stored.pages[0], &stored.options),
            Some(moved)
        );

        // A stored value written explicitly (here the declared default) is
        // restored instead of being dropped.
        set_page_options(db, "svc-wall", &json!({"port": 3498, "siteUrl": "b"})).unwrap();
        let saved =
            set_page_options(db, "svc-wall", &json!({"port": moved, "siteUrl": "c"})).unwrap();
        assert_eq!(saved, json!({"port": 3498, "siteUrl": "c"}));

        // A port the user changes to explicitly is persisted.
        let saved = set_page_options(db, "svc-wall", &json!({"port": 4200})).unwrap();
        assert_eq!(saved["port"], json!(4200));
        let stored = store::get_installed_plugin(db, "svc-wall")
            .unwrap()
            .unwrap();
        assert_eq!(
            resolve_effective_service_port(db, "svc-wall", &stored.pages[0], &stored.options),
            Some(4200)
        );
    }

    #[tokio::test]
    async fn open_page_uses_the_moved_service_port_and_effective_options() {
        let _guard = lock_service_port_tests();
        let (manager, root) = test_manager();
        let db = manager.db();
        for id in ["svc-page-pulse", "svc-page-wall"] {
            let dir = root.path().join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("index.html"), "<html></html>").unwrap();
        }
        let mut pulse = insert_service_plugin(
            db,
            "svc-page-pulse",
            true,
            Some(0),
            3498,
            Some("port"),
            json!({}),
        );
        pulse.local_path = root.path().join("svc-page-pulse").to_string_lossy().to_string();
        store::upsert_installed_plugin(db, &pulse).unwrap();
        let mut wall = insert_service_plugin(
            db,
            "svc-page-wall",
            true,
            Some(1),
            3498,
            Some("port"),
            json!({"siteUrl": "x"}),
        );
        wall.local_path = root.path().join("svc-page-wall").to_string_lossy().to_string();
        store::upsert_installed_plugin(db, &wall).unwrap();

        let expected =
            resolve_effective_service_port(db, "svc-page-wall", &wall.pages[0], &wall.options)
                .unwrap();
        assert_ne!(expected, 3498);
        let session = open_page(&manager, "svc-page-wall", None).await.unwrap();
        #[cfg(feature = "desktop")]
        assert_eq!(
            session.service_url.as_deref(),
            Some(format!("http://127.0.0.1:{expected}").as_str())
        );
        #[cfg(not(feature = "desktop"))]
        assert_eq!(
            session.service_url.as_deref(),
            Some(crate::plugins::page_server::PAGE_SERVICE_PATH)
        );
        assert_eq!(session.options["port"], json!(expected));
        assert_eq!(session.options["siteUrl"], json!("x"));
        let stored = store::get_installed_plugin(db, "svc-page-wall")
            .unwrap()
            .unwrap();
        assert!(stored.options.get("port").is_none());
    }

    #[test]
    fn oversized_images_are_refused_before_decoding() {
        let image = image::RgbaImage::new(MAX_IMAGE_DIMENSION + 1, 1);
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let error = decode_rgba(&png).unwrap_err();
        assert!(error.contains("at most"), "{error}");
    }

    #[tokio::test]
    async fn a_page_only_plugin_never_reports_a_service_url() {
        let (manager, root) = test_manager();
        let plugin_dir = root.path().join("page-only");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(plugin_dir.join("index.html"), "<html></html>").unwrap();

        store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                id: "page-only".to_string(),
                package_name: "page-only".to_string(),
                display_name: "Page Only".to_string(),
                kind: PluginKind::Page,
                enabled: true,
                source_type: "local".to_string(),
                local_path: plugin_dir.to_string_lossy().to_string(),
                pages: vec![PluginPageManifest {
                    id: "default".to_string(),
                    entry_file: "index.html".to_string(),
                    // A stale record may still carry a service; the bridge
                    // must not hand it to the page.
                    service_port: Some(3477),
                    service_option: Some("port".to_string()),
                    ..PluginPageManifest::default()
                }],
                options: json!({"port": 4000}),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let session = open_page(&manager, "page-only", None).await.unwrap();
        assert_eq!(session.service_url, None);
    }

    #[tokio::test]
    async fn opening_a_page_returns_a_token_scoped_session() {
        let (manager, root) = test_manager();
        let plugin_dir = root.path().join("plugin");
        fs::create_dir_all(plugin_dir.join("page")).unwrap();
        fs::write(plugin_dir.join("page/index.html"), "<html></html>").unwrap();
        fs::write(plugin_dir.join("page/icon.svg"), "<svg></svg>").unwrap();

        store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                id: "page-demo".to_string(),
                package_name: "page-demo".to_string(),
                display_name: "Page Demo".to_string(),
                kind: PluginKind::Page,
                enabled: true,
                source_type: "local".to_string(),
                local_path: plugin_dir.to_string_lossy().to_string(),
                pages: vec![PluginPageManifest {
                    id: "default".to_string(),
                    title: "Daily".to_string(),
                    entry_file: "page/index.html".to_string(),
                    icon_file: Some("page/icon.svg".to_string()),
                    service_port: Some(3477),
                    service_option: Some("port".to_string()),
                    keep_alive: true,
                    ..PluginPageManifest::default()
                }],
                has_provider_entry: true,
                permissions: vec!["usage:summary".to_string()],
                options: json!({"port": 4000}),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let session = open_page(&manager, "page-demo", None).await.unwrap();
        assert_eq!(session.page_id, "default");
        #[cfg(feature = "desktop")]
        assert!(session.url.starts_with("http://127.0.0.1:"));
        #[cfg(not(feature = "desktop"))]
        assert!(session.url.starts_with("/_plugin/"));
        assert!(session.url.contains("/_plugin/"));
        assert!(session.url.ends_with("/index.html"));
        #[cfg(feature = "desktop")]
        assert_eq!(
            session.service_url.as_deref(),
            Some("http://127.0.0.1:4000")
        );
        #[cfg(not(feature = "desktop"))]
        assert_eq!(
            session.service_url.as_deref(),
            Some(crate::plugins::page_server::PAGE_SERVICE_PATH)
        );
        assert_eq!(session.permissions, vec!["usage:summary"]);
        assert!(session.keep_alive);

        let pages = list_registered_pages(manager.db(), manager.paths()).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].title, "Daily");
        assert_eq!(
            pages[0].icon_data_url.as_deref(),
            Some("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=")
        );

        assert!(
            open_page(&manager, "page-demo", Some("missing".to_string()))
                .await
                .is_err()
        );
    }

    fn insert_headless_page_plugin(manager: &PluginManager, id: &str, plugin_dir: &std::path::Path) {
        store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                id: id.to_string(),
                package_name: id.to_string(),
                display_name: "Headless Page".to_string(),
                kind: PluginKind::Page,
                enabled: true,
                source_type: "local".to_string(),
                local_path: plugin_dir.to_string_lossy().to_string(),
                pages: vec![PluginPageManifest {
                    id: "default".to_string(),
                    title: "Daily".to_string(),
                    entry_file: "index.html".to_string(),
                    ..PluginPageManifest::default()
                }],
                page_csp: PluginPageCspManifest {
                    script_src: vec!["https://cdn.example.com".to_string()],
                    ..PluginPageCspManifest::default()
                },
                page_policy: PluginPagePolicy {
                    allow_external_csp: true,
                    allow_same_origin: true,
                },
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    #[tokio::test]
    async fn headless_origin_config_drives_page_urls_and_policy() {
        let (manager, root) = test_manager();
        let plugin_dir = root.path().join("plugin");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(plugin_dir.join("index.html"), "<html></html>").unwrap();
        insert_headless_page_plugin(&manager, "page-demo", &plugin_dir);

        // Explicit plugin origin: absolute URL on that origin, same-origin allowed.
        manager.page_server().set_headless_origin_config(
            None,
            Some("https://plugins.example.com".to_string()),
            Some("https://panel.example.com".to_string()),
        );
        let session = open_page(&manager, "page-demo", None).await.unwrap();
        assert!(
            session
                .url
                .starts_with("https://plugins.example.com/_plugin/"),
            "{}",
            session.url
        );
        assert!(session.url.ends_with("/index.html"), "{}", session.url);
        assert_eq!(
            session.service_url, None,
            "pages without a service port stay service-less"
        );
        assert!(session.allow_same_origin);
        assert!(session.isolated_origin);

        // Isolated plugin port derived from the request origin.
        manager.page_server().set_headless_origin_config(
            Some(4100),
            None,
            Some("https://panel.example.com:8443".to_string()),
        );
        let session = super::super::page_server::with_request_origin(
            Some("https://panel.example.com:8443".to_string()),
            open_page(&manager, "page-demo", None),
        )
        .await
        .unwrap();
        assert!(
            session
                .url
                .starts_with("https://panel.example.com:4100/_plugin/"),
            "{}",
            session.url
        );

        // Isolated plugin port derived from the configured panel origin.
        let session = open_page(&manager, "page-demo", None).await.unwrap();
        assert!(
            session
                .url
                .starts_with("https://panel.example.com:4100/_plugin/"),
            "{}",
            session.url
        );

        // No origin at all: fail loudly instead of minting an unreachable URL.
        manager.page_server().set_headless_origin_config(Some(4100), None, None);
        let error = open_page(&manager, "page-demo", None).await.unwrap_err();
        assert!(
            error.contains("Could not determine the plugin page origin"),
            "{error}"
        );

        // Single-port headless mode cannot isolate the origin: relative URL and
        // same-origin stays disabled even though the stored policy asks for it.
        manager
            .page_server()
            .set_headless_origin_config(None, None, None);
        let session = open_page(&manager, "page-demo", None).await.unwrap();
        assert!(session.url.starts_with("/_plugin/"), "{}", session.url);
        assert!(!session.allow_same_origin);
        assert!(!session.isolated_origin);
        let view = get_page_policy(&manager, "page-demo").unwrap();
        assert!(!view.isolated_origin);
        assert!(view.allow_same_origin);
        assert!(!view.effective_allow_same_origin);
        assert!(view.isolated_origin_reason.is_some());
        assert!(view.has_declared_page_csp);
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn page_policy_round_trips_and_revokes_live_pages() {
        let (manager, root) = test_manager();
        let plugin_dir = root.path().join("plugin");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(plugin_dir.join("index.html"), "<html></html>").unwrap();
        insert_headless_page_plugin(&manager, "page-demo", &plugin_dir);
        let app = tauri::test::mock_app();
        tauri::Manager::manage(&app, manager.clone());

        let view = get_page_policy(&manager, "page-demo").unwrap();
        assert!(view.isolated_origin);
        assert!(view.has_declared_page_csp);
        assert_eq!(view.page_csp.script_src, vec!["https://cdn.example.com"]);
        assert!(view.allow_external_csp);
        assert!(view.allow_same_origin);
        assert!(view.effective_allow_same_origin);

        let entry = plugin_dir.join("index.html");
        let token = manager
            .page_server()
            .register_page_with_policy(
                "page-demo",
                "default",
                &entry,
                None,
                Some(view.page_csp.clone()),
                true,
                None,
            )
            .unwrap();
        assert!(manager.page_server().resolve_route_access(&token).is_some());

        let saved = save_page_policy(
            app.handle(),
            &manager,
            "page-demo",
            PluginPagePolicyPatch {
                allow_external_csp: Some(false),
                allow_same_origin: None,
            },
        )
        .unwrap();
        assert!(!saved.allow_external_csp);
        assert!(saved.allow_same_origin);
        assert!(
            manager.page_server().resolve_route_access(&token).is_none(),
            "saving a policy must revoke live page tokens"
        );
        let stored = store::get_installed_plugin(manager.db(), "page-demo")
            .unwrap()
            .unwrap();
        assert!(!stored.page_policy.allow_external_csp);
        assert!(stored.page_policy.allow_same_origin);

        let error = save_page_policy(
            app.handle(),
            &manager,
            "page-demo",
            PluginPagePolicyPatch::default(),
        )
        .unwrap_err();
        assert!(error.contains("Provide at least one"), "{error}");

        // Headless single-port mode refuses enabling same-origin.
        manager
            .page_server()
            .set_headless_origin_config(None, None, Some("https://panel.example.com".to_string()));
        let error = save_page_policy(
            app.handle(),
            &manager,
            "page-demo",
            PluginPagePolicyPatch {
                allow_external_csp: None,
                allow_same_origin: Some(true),
            },
        )
        .unwrap_err();
        assert!(error.contains("AI_TOOLBOX_PLUGIN_PORT"), "{error}");
    }

    #[test]
    fn page_bridge_script_exposes_notify_send() {
        let script = include_str!("page_bridge.js");
        assert!(script.contains("extension.notify.send"));
        assert!(script.contains("notify:"));
    }

    #[test]
    fn page_bridge_script_exposes_url_open_and_panel_surface() {
        let script = include_str!("page_bridge.js");
        assert!(script.contains("url.open"));
        assert!(script.contains("open: (url) => call(\"url.open\", { url })"));
        assert!(script.contains("data-magpie-panel"));
        assert!(script.contains(":where(html[data-magpie-panel]) { background: transparent; }"));
        assert!(script.contains("var(--magpie-pane, var(--magpie-card, ButtonFace))"));
        assert!(script.contains("var(--magpie-pane, var(--magpie-card, Field))"));
        assert!(script.contains("var(--magpie-pane, var(--magpie-card, Canvas))"));
    }

    #[tokio::test]
    async fn tab_only_plugins_open_a_token_scoped_session_and_share_the_page_reads() {
        let (manager, root) = test_manager();
        let plugin_dir = root.path().join("tab-plugin");
        fs::create_dir_all(plugin_dir.join("tab")).unwrap();
        fs::write(plugin_dir.join("tab/index.html"), "<html></html>").unwrap();
        fs::write(plugin_dir.join("tab/icon.svg"), "<svg></svg>").unwrap();

        store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                id: "tab-demo".to_string(),
                package_name: "tab-demo".to_string(),
                display_name: "Tab Demo".to_string(),
                version: "2.0.0".to_string(),
                kind: PluginKind::Extension,
                enabled: true,
                source_type: "local".to_string(),
                local_path: plugin_dir.to_string_lossy().to_string(),
                tabs: vec![crate::plugins::types::PluginTabManifest {
                    id: "board".to_string(),
                    title: String::new(),
                    titles: BTreeMap::from([("zh".to_string(), "看板".to_string())]),
                    entry_file: "tab/index.html".to_string(),
                    icon_file: Some("tab/icon.svg".to_string()),
                    keep_alive: true,
                }],
                permissions: vec!["usage:summary".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let tabs = list_registered_tabs(manager.db(), manager.paths()).unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].tab_id, "board");
        // An empty tab title falls back to the plugin display name.
        assert_eq!(tabs[0].title, "Tab Demo");
        assert_eq!(tabs[0].titles["zh"], "看板");
        assert_eq!(
            tabs[0].icon_data_url.as_deref(),
            Some("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=")
        );
        assert_eq!(tabs[0].permissions, vec!["usage:summary"]);
        assert!(tabs[0].keep_alive);

        let session = open_tab(&manager, "tab-demo", "board").await.unwrap();
        assert_eq!(session.page_id, "board");
        #[cfg(feature = "desktop")]
        assert!(session.url.starts_with("http://127.0.0.1:"));
        #[cfg(not(feature = "desktop"))]
        assert!(session.url.starts_with("/_plugin/"));
        assert!(session.url.ends_with("/index.html"));
        assert_eq!(session.service_url, None);
        assert!(session.keep_alive);
        assert_eq!(session.permissions, vec!["usage:summary"]);
        assert!(open_tab(&manager, "tab-demo", "missing").await.is_err());
        // Tabs do not turn `open_page` into a tab loader.
        assert!(open_page(&manager, "tab-demo", None).await.is_err());

        // The shared page read endpoint accepts a tab-only plugin too.
        let usage = read_scope(
            manager.db(),
            &manager,
            "tab-demo",
            "usage:summary",
            None,
        )
        .unwrap();
        assert_eq!(usage["requests"], 0);

        close_tab(&manager, "tab-demo", "board").unwrap();
        let reopened = open_tab(&manager, "tab-demo", "board").await.unwrap();
        assert_ne!(reopened.url, session.url);
    }

    fn gateway_widget_plugin(db: &SqliteDbState, id: &str, permissions: Vec<String>, enabled: bool) {
        store::upsert_installed_plugin(
            db,
            &InstalledPluginRecord {
                id: id.to_string(),
                package_name: id.to_string(),
                display_name: "Widget Demo".to_string(),
                version: "3.0.0".to_string(),
                kind: PluginKind::Extension,
                enabled,
                source_type: "local".to_string(),
                gateway_widgets: vec![crate::plugins::types::PluginGatewayWidgetManifest {
                    id: "usage-card".to_string(),
                    title: "Usage".to_string(),
                    titles: std::collections::HashMap::from([("zh".to_string(), "用量".to_string())]),
                    entry_file: "widget/index.html".to_string(),
                    replaces: vec!["trend".to_string()],
                    default_span: "half".to_string(),
                    default_height: 240,
                }],
                permissions,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    fn insert_usage_rows(db: &SqliteDbState) {
        db.with_conn(|conn| {
            let now = Local::now().timestamp();
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, input_tokens, output_tokens,
                    cache_read_tokens, cache_creation_tokens, total_cost_usd,
                    status_code, created_at, usage_request_count, latency_ms, data_source,
                    session_id, project_path
                ) VALUES (
                    'req-proxy', 'provider-alpha', 'claude', 'model-alpha', 100, 50,
                    10, 5, '0.25', 200, ?1, 1, 90, 'proxy', 'sess-1', '/work/alpha'
                )",
                [now],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())?;
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, input_tokens, output_tokens,
                    cache_read_tokens, cache_creation_tokens, total_cost_usd,
                    status_code, created_at, usage_request_count, latency_ms, data_source,
                    session_id, project_path
                ) VALUES (
                    'req-session', 'provider-beta', 'codex', 'model-beta', 40, 20,
                    0, 0, '0.10', 200, ?1, 1, 0, 'session', 'sess-2', '/work/beta'
                )",
                [now],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .unwrap();
    }

    #[test]
    fn gateway_stats_bridge_requires_the_declared_permission() {
        let (manager, _root) = test_manager();
        gateway_widget_plugin(manager.db(), "widget-demo", vec!["usage:summary".to_string()], true);

        let error = gateway_stats_query(&manager, "widget-demo", "summary", None).unwrap_err();
        assert!(error.contains("gateway:stats:read"), "{error}");
        let error = gateway_stats_query(&manager, "missing", "summary", None).unwrap_err();
        assert!(error.contains("not installed"), "{error}");

        gateway_widget_plugin(
            manager.db(),
            "disabled-widget",
            vec![GATEWAY_STATS_READ_PERMISSION.to_string()],
            false,
        );
        let error = gateway_stats_query(&manager, "disabled-widget", "summary", None).unwrap_err();
        assert!(error.contains("disabled"), "{error}");

        gateway_widget_plugin(
            manager.db(),
            "stats-widget",
            vec![GATEWAY_STATS_READ_PERMISSION.to_string()],
            true,
        );
        let error = gateway_stats_query(&manager, "stats-widget", "secrets", None).unwrap_err();
        assert!(error.contains("Unsupported gateway stats action"), "{error}");
    }

    #[test]
    fn gateway_stats_bridge_reads_the_same_rows_as_the_gateway_page() {
        use crate::coding::proxy_gateway::{types::GatewayUsageToolFilter, usage_stats};

        let (manager, _root) = test_manager();
        gateway_widget_plugin(
            manager.db(),
            "stats-widget",
            vec![GATEWAY_STATS_READ_PERMISSION.to_string()],
            true,
        );
        insert_usage_rows(manager.db());
        let db = manager.db();
        let canonical = |value: Value| {
            let mut items = value.as_array().cloned().unwrap_or_default();
            items.sort_by_key(|item| item.to_string());
            Value::Array(items)
        };

        let summary = gateway_stats_query(&manager, "stats-widget", "summary", None).unwrap();
        let direct = usage_stats::usage_summary(db, None, None, None, true).unwrap();
        assert_eq!(summary, serde_json::to_value(&direct).unwrap());
        assert_eq!(summary["total_requests"], 2);
        assert_eq!(summary["total_tokens"], 225);

        // Filters map onto the same arguments the gateway commands use.
        let filtered = gateway_stats_query(
            &manager,
            "stats-widget",
            "summary",
            Some(&json!({ "cliKey": "claude" })),
        )
        .unwrap();
        let filter = GatewayUsageToolFilter::BuiltIn(
            crate::coding::proxy_gateway::types::GatewayUsageTool::Claude,
        );
        assert_eq!(
            filtered,
            serde_json::to_value(
                usage_stats::usage_summary(db, None, None, Some(&filter), true).unwrap()
            )
            .unwrap()
        );
        assert_eq!(filtered["total_requests"], 1);

        let invalid = gateway_stats_query(
            &manager,
            "stats-widget",
            "summary",
            Some(&json!({ "cliKey": "not-a-tool" })),
        )
        .unwrap_err();
        assert!(invalid.contains("Invalid cliKey"), "{invalid}");

        let trends = gateway_stats_query(&manager, "stats-widget", "trends", None).unwrap();
        assert_eq!(
            canonical(trends.clone()),
            canonical(
                serde_json::to_value(usage_stats::usage_trends(db, None, None, None, true).unwrap())
                    .unwrap()
            )
        );
        assert_eq!(trends.as_array().unwrap().len(), 1);

        let providers =
            gateway_stats_query(&manager, "stats-widget", "providerStats", None).unwrap();
        assert_eq!(
            canonical(providers.clone()),
            canonical(
                serde_json::to_value(
                    usage_stats::provider_stats(db, None, None, None, true).unwrap()
                )
                .unwrap()
            )
        );
        assert_eq!(providers.as_array().unwrap().len(), 2);

        let models = gateway_stats_query(&manager, "stats-widget", "modelStats", None).unwrap();
        assert_eq!(
            canonical(models.clone()),
            canonical(
                serde_json::to_value(
                    usage_stats::model_stats(db, None, None, None, true).unwrap()
                )
                .unwrap()
            )
        );
        assert_eq!(models.as_array().unwrap().len(), 2);

        let projects =
            gateway_stats_query(&manager, "stats-widget", "projectStats", None).unwrap();
        assert_eq!(
            canonical(projects.clone()),
            canonical(
                serde_json::to_value(
                    usage_stats::project_stats(db, None, None, None, true).unwrap()
                )
                .unwrap()
            )
        );
        let project_paths = projects
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["project_path"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert!(project_paths.contains(&"/work/beta".to_string()));

        let by_cli = gateway_stats_query(&manager, "stats-widget", "summaryByCli", None).unwrap();
        assert_eq!(
            canonical(by_cli.clone()),
            canonical(
                serde_json::to_value(
                    usage_stats::usage_summary_by_cli(db, None, None, true).unwrap()
                )
                .unwrap()
            )
        );

        let tools = gateway_stats_query(&manager, "stats-widget", "tools", None).unwrap();
        let built_in = tools["builtIn"].as_array().unwrap();
        assert!(built_in.iter().any(|tool| tool == "claude"));
        assert!(built_in.iter().any(|tool| tool == "agent"));
        let dynamic = tools["dynamic"].as_array().unwrap();
        for item in dynamic {
            assert!(item["key"].as_str().unwrap().starts_with("agent:"));
        }
    }

    #[tokio::test]
    async fn gateway_widgets_open_close_and_revoke_like_tabs() {
        let (manager, root) = test_manager();
        let plugin_dir = root.path().join("widget-plugin");
        fs::create_dir_all(plugin_dir.join("widget")).unwrap();
        fs::write(plugin_dir.join("widget/index.html"), "<html></html>").unwrap();
        gateway_widget_plugin(
            manager.db(),
            "widget-demo",
            vec![GATEWAY_STATS_READ_PERMISSION.to_string()],
            true,
        );
        let mut record =
            store::get_installed_plugin(manager.db(), "widget-demo").unwrap().unwrap();
        record.local_path = plugin_dir.to_string_lossy().to_string();
        record.source_type = "local".to_string();
        store::upsert_installed_plugin(manager.db(), &record).unwrap();

        let widgets = list_registered_gateway_widgets(manager.db(), manager.paths()).unwrap();
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].widget_id, "usage-card");
        assert_eq!(widgets[0].plugin_id, "widget-demo");
        assert_eq!(widgets[0].title, "Usage");
        assert_eq!(widgets[0].titles["zh"], "用量");
        assert_eq!(widgets[0].replaces, vec!["trend"]);
        assert_eq!(widgets[0].default_span, "half");
        assert_eq!(widgets[0].default_height, 240);

        let session = open_gateway_widget(&manager, "widget-demo", "usage-card")
            .await
            .unwrap();
        assert_eq!(session.page_id, "usage-card");
        assert_eq!(session.service_url, None);
        assert!(!session.keep_alive);
        assert!(session.url.contains("/_plugin/"));
        assert!(session.url.ends_with("/index.html"));
        assert!(open_gateway_widget(&manager, "widget-demo", "missing")
            .await
            .is_err());
        // Widgets do not turn `open_tab` / `open_page` into widget loaders.
        assert!(open_tab(&manager, "widget-demo", "usage-card").await.is_err());
        assert!(open_page(&manager, "widget-demo", None).await.is_err());

        close_gateway_widget(&manager, "widget-demo", "usage-card").unwrap();
        let reopened = open_gateway_widget(&manager, "widget-demo", "usage-card")
            .await
            .unwrap();
        assert_ne!(reopened.url, session.url);

        // The shared page read endpoint accepts a widget-only plugin too.
        let usage = read_scope(
            manager.db(),
            &manager,
            "widget-demo",
            "usage:summary",
            None,
        );
        assert!(usage.is_err(), "usage:summary was not declared");
        let stats = gateway_stats_query(&manager, "widget-demo", "summary", None).unwrap();
        assert_eq!(stats["total_requests"], 0);

        store::set_plugin_enabled(manager.db(), "widget-demo", false).unwrap();
        assert!(gateway_stats_query(&manager, "widget-demo", "summary", None)
            .unwrap_err()
            .contains("disabled"));
        assert!(open_gateway_widget(&manager, "widget-demo", "usage-card")
            .await
            .is_err());
    }

    fn create_quota_test_channel(manager: &PluginManagerState) -> String {
        custom_channels::create_custom_channel(
            manager.db(),
            custom_channels::CustomChannelCreateInput {
                name: "Quota Channel".to_string(),
                protocol: "openai-chat".to_string(),
                base_url: "https://api.example.com".to_string(),
                api_key: "sk-quota-channel-secret-1234".to_string(),
                key_strategy: None,
                header_overrides: None,
                body_overrides: None,
                transform_options: None,
                endpoints: None,
                model_protocols: None,
                tags: None,
                models: Vec::new(),
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                usage_query: None,
                enabled: Some(true),
                remark: None,
                proxy: None,
                rate_limit: None,
            },
        )
        .expect("create custom channel")
        .id
    }

    #[test]
    fn channel_quota_bridge_enforces_enabled_plugin_and_permissions() {
        let (manager, _root) = test_manager();
        let channel_id = create_quota_test_channel(&manager);
        let payload = json!({
            "keyRef": "0123456789abcdef",
            "keyPreview": "sk-q...1234",
            "plan": "Relay",
            "items": [{"kind": "balance", "remaining": 3.5, "unit": "USD", "display": "$3.50"}]
        });

        let error = channels_list_quotas(&manager, "missing-plugin").unwrap_err();
        assert!(error.contains("not installed"));
        let error = channels_report_quota(&manager, "missing-plugin", &channel_id, &payload)
            .unwrap_err();
        assert!(error.contains("not installed"));

        insert_page_plugin(
            manager.db(),
            "no-quota-permission",
            vec!["usage:summary".to_string()],
            true,
        );
        let error = channels_list_quotas(&manager, "no-quota-permission").unwrap_err();
        assert!(error.contains("channels:quota:read"));
        let error =
            channels_report_quota(&manager, "no-quota-permission", &channel_id, &payload)
                .unwrap_err();
        assert!(error.contains("channels:quota:write"));

        insert_page_plugin(
            manager.db(),
            "read-only",
            vec!["channels:quota:read".to_string()],
            true,
        );
        let listed = channels_list_quotas(&manager, "read-only").expect("read allowed");
        assert!(listed.plugin_accounts.is_empty());
        assert!(listed.custom_channels.is_empty());
        let error = channels_report_quota(&manager, "read-only", &channel_id, &payload).unwrap_err();
        assert!(error.contains("channels:quota:write"));

        insert_page_plugin(
            manager.db(),
            "disabled-writer",
            vec![
                "channels:quota:read".to_string(),
                "channels:quota:write".to_string(),
            ],
            false,
        );
        assert!(channels_list_quotas(&manager, "disabled-writer")
            .unwrap_err()
            .contains("disabled"));
        assert!(
            channels_report_quota(&manager, "disabled-writer", &channel_id, &payload)
                .unwrap_err()
                .contains("disabled")
        );
    }

    #[test]
    fn channel_quota_report_writes_plugin_source_and_list_returns_sanitized_data() {
        let (manager, _root) = test_manager();
        let channel_id = create_quota_test_channel(&manager);
        insert_page_plugin(
            manager.db(),
            "quota-writer",
            vec![
                "channels:quota:read".to_string(),
                "channels:quota:write".to_string(),
            ],
            true,
        );
        let payload = json!({
            "accountScope": false,
            "keyRef": "0123456789abcdef",
            "keyPreview": "sk-q...1234",
            "plan": "Relay",
            "items": [{
                "kind": "balance",
                "label": "Balance",
                "remaining": 3.5,
                "unit": "USD",
                "display": "$3.50"
            }],
            "source": "builtin",
            "sourcePluginId": "spoofed"
        });

        let error = channels_report_quota(
            &manager,
            "quota-writer",
            "missing-channel",
            &payload,
        )
        .unwrap_err();
        assert!(error.contains("not found"));

        let snapshot = channels_report_quota(&manager, "quota-writer", &channel_id, &payload)
            .expect("report quota");
        assert_eq!(snapshot.source, "plugin");
        assert_eq!(snapshot.source_plugin_id.as_deref(), Some("quota-writer"));
        assert_eq!(snapshot.items[0].remaining, Some(3.5));

        let listed = channels_list_quotas(&manager, "quota-writer").expect("list quotas");
        assert_eq!(listed.custom_channels.len(), 1);
        assert_eq!(listed.custom_channels[0].channel_id, channel_id);
        assert_eq!(
            listed.custom_channels[0].entries[0]
                .source_plugin_id
                .as_deref(),
            Some("quota-writer")
        );
        let serialized = serde_json::to_string(&listed).unwrap();
        assert!(!serialized.contains("sk-quota-channel-secret-1234"));
        assert!(!serialized.contains("sk-quota-secret"));
        assert!(!serialized.contains("spoofed"));
    }

    #[test]
    fn page_options_are_limited_to_one_mib_of_compact_json() {
        let (manager, _root) = test_manager();
        insert_page_plugin(manager.db(), "options-limit", Vec::new(), true);
        let overhead = serde_json::to_vec(&json!({ "pad": "" })).unwrap().len();
        let exact_pad = "a".repeat(MAX_PAGE_OPTIONS_BYTES - overhead);
        let exact = json!({ "pad": exact_pad });
        assert_eq!(
            serde_json::to_vec(&exact).unwrap().len(),
            MAX_PAGE_OPTIONS_BYTES
        );
        let saved = set_page_options(manager.db(), "options-limit", &exact).unwrap();
        assert_eq!(saved["pad"].as_str().unwrap().len(), exact_pad.len());

        let over = json!({ "pad": "a".repeat(MAX_PAGE_OPTIONS_BYTES - overhead + 1) });
        let error = set_page_options(manager.db(), "options-limit", &over).unwrap_err();
        assert!(error.starts_with("options_too_large:"), "{error}");
        assert!(error.contains("1 MiB"), "{error}");

        let record = store::get_installed_plugin(manager.db(), "options-limit")
            .unwrap()
            .unwrap();
        assert_eq!(record.options["pad"].as_str().unwrap().len(), exact_pad.len());

        let error = set_page_options(manager.db(), "options-limit", &json!([])).unwrap_err();
        assert!(error.contains("must be a JSON object"), "{error}");
    }

    #[test]
    fn registered_pages_follow_the_saved_page_order_stably() {
        let (manager, _root) = test_manager();
        let insert = |id: &str, pages: &[(&str, &str)]| {
            store::upsert_installed_plugin(
                manager.db(),
                &InstalledPluginRecord {
                    id: id.to_string(),
                    package_name: id.to_string(),
                    display_name: id.to_string(),
                    version: "1.0.0".to_string(),
                    kind: PluginKind::Page,
                    enabled: true,
                    source_type: "local".to_string(),
                    pages: pages
                        .iter()
                        .map(|(page_id, title)| PluginPageManifest {
                            id: (*page_id).to_string(),
                            title: (*title).to_string(),
                            entry_file: "index.html".to_string(),
                            ..PluginPageManifest::default()
                        })
                        .collect(),
                    ..InstalledPluginRecord::default()
                },
            )
            .unwrap();
        };
        insert("alpha", &[("one", "One"), ("two", "Two")]);
        insert("beta", &[("main", "Main")]);

        let page_keys = |pages: Vec<RegisteredPluginPage>| {
            pages
                .into_iter()
                .map(|page| format!("{}:{}", page.plugin_id, page.page_id))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            page_keys(list_registered_pages(manager.db(), manager.paths()).unwrap()),
            vec!["alpha:one", "alpha:two", "beta:main"]
        );

        // Saving a custom order while in `default` mode stores it but still
        // returns the natural order.
        store::set_page_sort(
            manager.db(),
            None,
            Some(&[
                " beta:main ".to_string(),
                "missing:page".to_string(),
                "alpha:two".to_string(),
            ]),
        )
        .unwrap();
        let settings = store::get_plugin_settings(manager.db()).unwrap();
        assert_eq!(settings.page_sort_mode, "default");
        assert_eq!(
            settings.page_order,
            vec!["beta:main", "missing:page", "alpha:two"]
        );
        assert_eq!(
            page_keys(list_registered_pages(manager.db(), manager.paths()).unwrap()),
            vec!["alpha:one", "alpha:two", "beta:main"]
        );

        // `custom` mode applies the stored order: listed pages follow it;
        // unlisted pages keep their original relative order behind them.
        store::set_page_sort(manager.db(), Some("custom"), None).unwrap();
        assert_eq!(
            page_keys(list_registered_pages(manager.db(), manager.paths()).unwrap()),
            vec!["beta:main", "alpha:two", "alpha:one"]
        );

        // Switching back to `default` keeps the saved order stored but ignores
        // it again.
        store::set_page_sort(manager.db(), Some("default"), None).unwrap();
        let settings = store::get_plugin_settings(manager.db()).unwrap();
        assert_eq!(settings.page_sort_mode, "default");
        assert_eq!(
            settings.page_order,
            vec!["beta:main", "missing:page", "alpha:two"]
        );
        assert_eq!(
            page_keys(list_registered_pages(manager.db(), manager.paths()).unwrap()),
            vec!["alpha:one", "alpha:two", "beta:main"]
        );
    }
}
