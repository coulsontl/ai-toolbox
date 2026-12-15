//! Antigravity plugin and config-root discovery shared by MCP and Skills.
//!
//! `agy plugin install` stores plugins under `<gemini_home>/config/plugins` or
//! registers additional plugin/manifest directories through
//! `<gemini_home>/config/plugins.json`. On Windows desktop, Antigravity may
//! also be installed inside WSL2; we read its global config and plugins across
//! the WSL boundary over UNC without ever writing to them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::coding::runtime_location;
#[cfg(target_os = "windows")]
use crate::db::helpers::db_get;
#[cfg(target_os = "windows")]
use crate::db::schema::{DbTable, SyncEntityKind};
use crate::db::SqliteDbState;

/// Manifest locations checked in priority order for a plugin directory.
const ANTIGRAVITY_PLUGIN_MANIFEST_PATHS: [&str; 5] = [
    "plugin.json",
    ".antigravity-plugin/plugin.json",
    ".gemini-plugin/plugin.json",
    ".claude-plugin/plugin.json",
    "gemini-extension.json",
];

/// Resolved Antigravity config root (host-side path to `<gemini_home>/config`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityConfigRoot {
    /// `<gemini_home>/config` on the host; UNC when the root lives in WSL.
    pub config_dir: PathBuf,
    /// `None` for the main runtime root; `Some(distro)` for extra Windows WSL roots.
    pub wsl_distro: Option<String>,
    /// Linux `$HOME` when this root lives in WSL. Used to expand `~/` and
    /// absolute Linux paths inside `plugins.json` to UNC paths.
    pub linux_user_root: Option<String>,
}

/// One installed Antigravity plugin discovered from a config root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityPluginInfo {
    /// Stable unique id: plugin directory name, with a short distinguishing
    /// suffix when different paths share the same directory name.
    pub plugin_id: String,
    /// `displayName` -> `name` -> directory name.
    pub display_name: String,
    pub install_path: PathBuf,
    /// Passed through from [`AntigravityConfigRoot::wsl_distro`].
    pub wsl_distro: Option<String>,
}

#[cfg(target_os = "windows")]
static WSL_USER_HOME_CACHE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, Option<String>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Collect every Antigravity config root worth scanning.
///
/// The main runtime root is always included. On Windows an additional
/// read-only WSL root is appended when a distro can be resolved. All `wsl.exe`
/// probing runs inside `spawn_blocking`, and the per-distro `$HOME` result is
/// cached to avoid repeatedly waking a stopped WSL VM from the 60s background
/// Skills discovery loop.
pub async fn get_antigravity_config_roots(
    db: &SqliteDbState,
    allow_wsl_probe: bool,
) -> Vec<AntigravityConfigRoot> {
    let mut roots = Vec::new();
    #[cfg(target_os = "windows")]
    let mut covered_wsl_distro: Option<String> = None;

    match runtime_location::get_antigravity_runtime_location_async(db).await {
        Ok(location) => {
            let config_dir = runtime_location::antigravity_gemini_home_dir_for_location(&location)
                .join("config");
            #[cfg(target_os = "windows")]
            if let Some(wsl) = &location.wsl {
                covered_wsl_distro = Some(wsl.distro.clone());
            }
            roots.push(AntigravityConfigRoot {
                config_dir,
                wsl_distro: None,
                linux_user_root: location
                    .wsl
                    .as_ref()
                    .and_then(|wsl| wsl.linux_user_root.clone()),
            });
        }
        Err(error) => {
            log::debug!(
                "Failed to resolve Antigravity runtime location for plugin discovery: {}",
                error
            );
        }
    }

    #[cfg(target_os = "windows")]
    if let Some(wsl_root) =
        probe_windows_wsl_config_root(db, allow_wsl_probe, covered_wsl_distro.as_deref()).await
    {
        roots.push(wsl_root);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = allow_wsl_probe;

    roots
}

/// Extra WSL config roots discovered on Windows (for the WSL-side global
/// `mcp_config.json`). Empty outside Windows or when no WSL distro is usable.
pub async fn get_extra_wsl_config_roots(
    db: &SqliteDbState,
    allow_wsl_probe: bool,
) -> Vec<AntigravityConfigRoot> {
    get_antigravity_config_roots(db, allow_wsl_probe)
        .await
        .into_iter()
        .filter(|root| root.wsl_distro.is_some())
        .collect()
}

/// Discover installed Antigravity plugins across all config roots.
pub async fn get_installed_plugins(
    db: &SqliteDbState,
    allow_wsl_probe: bool,
) -> Vec<AntigravityPluginInfo> {
    let roots = get_antigravity_config_roots(db, allow_wsl_probe).await;
    if roots.is_empty() {
        return Vec::new();
    }

    tokio::task::spawn_blocking(move || discover_plugins_in_config_roots(&roots))
        .await
        .unwrap_or_default()
}

#[cfg(target_os = "windows")]
async fn probe_windows_wsl_config_root(
    db: &SqliteDbState,
    allow_wsl_probe: bool,
    covered_wsl_distro: Option<&str>,
) -> Option<AntigravityConfigRoot> {
    let (configured_distro, wsl_enabled) = load_wsl_config_for_plugin_scan(db);
    let covered = covered_wsl_distro.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        resolve_windows_wsl_config_root(configured_distro, wsl_enabled, covered, allow_wsl_probe)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(target_os = "windows")]
fn load_wsl_config_for_plugin_scan(db: &SqliteDbState) -> (String, bool) {
    let record = db
        .with_conn(|conn| {
            db_get(
                conn,
                DbTable::SyncEntity(SyncEntityKind::WslConfig),
                "config",
            )
        })
        .ok()
        .flatten();
    let Some(record) = record else {
        return (String::new(), false);
    };
    let distro = record
        .get("distro")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let enabled = record
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    (distro, enabled)
}

#[cfg(target_os = "windows")]
fn resolve_windows_wsl_config_root(
    configured_distro: String,
    wsl_enabled: bool,
    covered_wsl_distro: Option<String>,
    allow_wsl_probe: bool,
) -> Option<AntigravityConfigRoot> {
    resolve_wsl_config_root_policy(
        &configured_distro,
        wsl_enabled,
        allow_wsl_probe,
        covered_wsl_distro.as_deref(),
        crate::coding::wsl::sync::get_wsl_distros,
        crate::coding::wsl::sync::get_effective_distro,
        crate::coding::wsl::sync::get_wsl_distro_state,
        cached_wsl_user_home,
        |distro| {
            let result = query_and_cache_wsl_user_home(distro);
            if result.is_none() {
                log::debug!(
                    "Failed to query WSL $HOME for distro '{}' during Antigravity plugin scan",
                    distro
                );
            }
            result
        },
    )
}

#[cfg(any(target_os = "windows", test))]
fn is_docker_wsl_distro(distro: &str) -> bool {
    let trimmed = distro.trim();
    trimmed.eq_ignore_ascii_case("docker-desktop")
        || trimmed.eq_ignore_ascii_case("docker-desktop-data")
}

/// Pure WSL root-selection policy shared by the Windows probe and unit tests.
///
/// `wsl_enabled` is intentionally unused: a background scan must never wake a
/// stopped distro even when WSL sync is enabled. `allow_wsl_probe=false` is
/// only allowed to return a WSL root when the distro is already `Running`,
/// because even reading a UNC path can wake a stopped WSL2 VM over 9P.
#[cfg(any(target_os = "windows", test))]
#[allow(clippy::too_many_arguments)]
fn resolve_wsl_config_root_policy(
    configured_distro: &str,
    wsl_enabled: bool,
    allow_wsl_probe: bool,
    covered_wsl_distro: Option<&str>,
    list_distros: impl FnOnce() -> Result<Vec<String>, String>,
    effective_distro: impl FnOnce(&str) -> Result<String, String>,
    distro_state: impl FnOnce(&str) -> String,
    cached_home: impl FnOnce(&str) -> Option<Option<String>>,
    query_home: impl FnOnce(&str) -> Option<String>,
) -> Option<AntigravityConfigRoot> {
    let _ = wsl_enabled;
    let configured = configured_distro.trim();

    // Background sweep: the main runtime root already covers this distro, so
    // avoid even `wsl --list`.
    if !allow_wsl_probe
        && !configured.is_empty()
        && covered_wsl_distro.is_some_and(|covered| covered.eq_ignore_ascii_case(configured))
    {
        log::debug!(
            "Skipping Antigravity WSL scan for '{}': already covered by main runtime root",
            configured
        );
        return None;
    }

    let distro = if configured.is_empty() {
        match list_distros() {
            Ok(distros) => {
                let Some(selected) = distros
                    .into_iter()
                    .find(|distro| !is_docker_wsl_distro(distro))
                else {
                    log::debug!(
                        "No user WSL distro available for Antigravity plugin scan (only Docker distros found)"
                    );
                    return None;
                };
                selected
            }
            Err(error) => {
                log::debug!(
                    "Failed to list WSL distros for Antigravity plugin scan: {}",
                    error
                );
                return None;
            }
        }
    } else {
        match effective_distro(configured) {
            Ok(distro) => distro,
            Err(error) => {
                log::debug!(
                    "Failed to resolve configured WSL distro '{}' for Antigravity plugin scan: {}",
                    configured,
                    error
                );
                return None;
            }
        }
    };

    if covered_wsl_distro.is_some_and(|covered| covered.eq_ignore_ascii_case(&distro)) {
        return None;
    }

    if !allow_wsl_probe {
        let state = distro_state(&distro);
        if state != "Running" {
            log::debug!(
                "Skipping Antigravity WSL scan for '{}': WSL distro state is {}",
                distro,
                state
            );
            return None;
        }
    }

    let linux_home = match cached_home(&distro) {
        Some(Some(home)) => Some(home),
        // A failed probe is remembered so background ticks do not keep
        // querying the distro every 60 seconds.
        Some(None) if !allow_wsl_probe => None,
        _ => query_home(&distro),
    }?;

    let config_dir = runtime_location::build_windows_unc_path(
        &distro,
        &format!("{}/.gemini/config", linux_home.trim_end_matches('/')),
    );
    Some(AntigravityConfigRoot {
        config_dir,
        wsl_distro: Some(distro),
        linux_user_root: Some(linux_home),
    })
}

#[cfg(target_os = "windows")]
fn cached_wsl_user_home(distro: &str) -> Option<Option<String>> {
    let cache = WSL_USER_HOME_CACHE.lock().ok()?;
    cache.get(distro).cloned()
}

#[cfg(target_os = "windows")]
fn query_and_cache_wsl_user_home(distro: &str) -> Option<String> {
    let result = crate::coding::wsl::sync::get_wsl_user_home(distro).ok();
    if let Ok(mut cache) = WSL_USER_HOME_CACHE.lock() {
        cache.insert(distro.to_string(), result.clone());
    }
    result
}

/// Discover plugins inside one config root. Pure filesystem scan so it can be
/// unit-tested without any WSL environment.
pub fn discover_plugins_in_config_root(root: &AntigravityConfigRoot) -> Vec<AntigravityPluginInfo> {
    discover_plugins_in_config_roots(std::slice::from_ref(root))
}

/// Discover plugins across multiple already-resolved config roots.
///
/// Pure filesystem scan: callers that already probed WSL can reuse one root
/// list for both plugin discovery and global MCP config scanning without
/// invoking `wsl --list` again.
pub fn discover_plugins_in_config_roots(
    roots: &[AntigravityConfigRoot],
) -> Vec<AntigravityPluginInfo> {
    let entries: Vec<DiscoveredPluginEntry> = roots
        .iter()
        .flat_map(collect_plugin_entries)
        .collect();
    assign_plugin_ids(entries)
}

struct DiscoveredPluginEntry {
    dir_name: String,
    display_name: String,
    install_path: PathBuf,
    wsl_distro: Option<String>,
}

fn collect_plugin_entries(root: &AntigravityConfigRoot) -> Vec<DiscoveredPluginEntry> {
    let mut candidate_paths: Vec<PathBuf> = Vec::new();

    // 1. Default install location: `<config>/plugins/<dir>`.
    let plugins_dir = root.config_dir.join("plugins");
    if let Ok(entries) = std::fs::read_dir(&plugins_dir) {
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .filter(|path| {
                path.file_name()
                    .map(|name| !name.to_string_lossy().starts_with('.'))
                    .unwrap_or(false)
            })
            .collect();
        children.sort();
        candidate_paths.extend(children);
    }

    // 2. Manifest-registered directories: `<config>/plugins.json`.
    let manifest_path = root.config_dir.join("plugins.json");
    if manifest_path.is_file() {
        let mut visited = HashSet::new();
        for (plugin_path, _relative) in collect_manifest_entries(root, &manifest_path, &mut visited)
        {
            candidate_paths.push(plugin_path);
        }
    }

    // Deduplicate by physical path (canonicalize, falling back to the raw path).
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut deduped_paths: Vec<PathBuf> = Vec::new();
    for path in candidate_paths {
        let key = path_dedup_key(&path);
        if seen_paths.insert(key) {
            deduped_paths.push(path);
        }
    }

    let mut entries = Vec::new();
    for path in deduped_paths {
        let Some(dir_name) = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let Some(display_name) = resolve_plugin_display_name(&path, &dir_name) else {
            continue;
        };
        entries.push(DiscoveredPluginEntry {
            dir_name,
            display_name,
            install_path: path,
            wsl_distro: root.wsl_distro.clone(),
        });
    }
    entries
}

fn assign_plugin_ids(mut entries: Vec<DiscoveredPluginEntry>) -> Vec<AntigravityPluginInfo> {
    entries.sort_by(|left, right| {
        left.wsl_distro
            .as_deref()
            .unwrap_or("")
            .cmp(right.wsl_distro.as_deref().unwrap_or(""))
            .then_with(|| left.dir_name.cmp(&right.dir_name))
            .then_with(|| {
                left.install_path
                    .to_string_lossy()
                    .cmp(&right.install_path.to_string_lossy())
            })
    });

    // Deduplicate within each WSL scope (host vs a given distro) so a plugin
    // installed on both Windows and WSL keeps the same bare directory-name id
    // in each scope and does not drift when one side is uninstalled.
    let mut used_ids: HashSet<(String, String)> = HashSet::new();
    let mut plugins = Vec::with_capacity(entries.len());
    for entry in entries {
        let scope = entry
            .wsl_distro
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut plugin_id = if used_ids.contains(&(scope.clone(), entry.dir_name.clone())) {
            format!(
                "{}-{}",
                entry.dir_name,
                short_path_hash(&entry.install_path)
            )
        } else {
            entry.dir_name.clone()
        };
        if !used_ids.insert((scope.clone(), plugin_id.clone())) {
            let base_id = plugin_id.clone();
            let mut suffix = 2usize;
            loop {
                let candidate = format!("{}-{}", base_id, suffix);
                if used_ids.insert((scope.clone(), candidate.clone())) {
                    plugin_id = candidate;
                    break;
                }
                suffix += 1;
            }
        }
        plugins.push(AntigravityPluginInfo {
            plugin_id,
            display_name: entry.display_name,
            install_path: entry.install_path,
            wsl_distro: entry.wsl_distro,
        });
    }

    plugins.sort_by(|left, right| {
        left.wsl_distro
            .as_deref()
            .unwrap_or("")
            .cmp(right.wsl_distro.as_deref().unwrap_or(""))
            .then_with(|| left.plugin_id.cmp(&right.plugin_id))
    });
    plugins
}

fn path_dedup_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn short_path_hash(path: &Path) -> String {
    let normalized = path_dedup_key(path)
        .to_string_lossy()
        .replace('\\', "/");
    // FNV-1a: deterministic across runs and platforms, unlike DefaultHasher.
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", (hash & 0xffff_ffff) as u32)
}

fn is_plugin_directory(dir: &Path) -> bool {
    if ANTIGRAVITY_PLUGIN_MANIFEST_PATHS
        .iter()
        .any(|relative| dir.join(relative).is_file())
    {
        return true;
    }
    dir.join("mcp_config.json").is_file() || dir.join("skills").is_dir()
}

fn resolve_plugin_display_name(dir: &Path, dir_name: &str) -> Option<String> {
    if !dir.is_dir() || !is_plugin_directory(dir) {
        return None;
    }

    let mut display_name: Option<String> = None;
    for relative in ANTIGRAVITY_PLUGIN_MANIFEST_PATHS {
        let manifest_path = dir.join(relative);
        if !manifest_path.is_file() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Tolerate malformed/JSONC manifests: a bad file must not hide the plugin.
        let Ok(value) = json5::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };
        let display = non_empty_string_field(object.get("displayName"));
        let name = non_empty_string_field(object.get("name"));
        if let Some(candidate) = display.or(name) {
            display_name = Some(candidate);
            break;
        }
    }

    Some(display_name.unwrap_or_else(|| dir_name.to_string()))
}

fn non_empty_string_field(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Clone, Default)]
struct PluginFilter {
    include_only: Vec<String>,
    exclude: Vec<String>,
}

impl PluginFilter {
    fn is_empty(&self) -> bool {
        self.include_only.is_empty() && self.exclude.is_empty()
    }
}

fn parse_plugin_filter(value: &Value) -> PluginFilter {
    let mut filter = PluginFilter::default();
    let Some(object) = value.as_object() else {
        return filter;
    };
    filter.include_only = string_list(
        object
            .get("include_only")
            .or_else(|| object.get("includeOnly")),
    );
    filter.exclude = string_list(object.get("exclude"));
    filter
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Match a filter item against a relative plugin path.
///
/// Exact item names match direct children; patterns containing `/` match a
/// normalized path suffix (`deep/z` matches `a/deep/z`). Globs and regexes are
/// intentionally not supported, matching `docs/json_configs.md`.
fn filter_matches(pattern: &str, relative_path: &str) -> bool {
    let pattern = pattern.trim().replace('\\', "/");
    let pattern = pattern.trim_matches('/');
    if pattern.is_empty() {
        return false;
    }
    let relative = relative_path.replace('\\', "/");
    let relative = relative.trim_matches('/');
    if !pattern.contains('/') {
        return relative == pattern;
    }
    relative == pattern || relative.ends_with(&format!("/{pattern}"))
}

fn filter_allows(filter: &PluginFilter, relative_path: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    if !filter.include_only.is_empty()
        && !filter
            .include_only
            .iter()
            .any(|pattern| filter_matches(pattern, relative_path))
    {
        return false;
    }
    if filter
        .exclude
        .iter()
        .any(|pattern| filter_matches(pattern, relative_path))
    {
        return false;
    }
    true
}

fn collect_manifest_entries(
    root: &AntigravityConfigRoot,
    manifest_path: &Path,
    visited: &mut HashSet<PathBuf>,
) -> Vec<(PathBuf, String)> {
    let visited_key = path_dedup_key(manifest_path);
    if visited.contains(&visited_key) {
        return Vec::new();
    }
    // Track the active recursion stack, not every manifest ever visited: the
    // same shared manifest may legitimately be inherited twice with different
    // filters, while ancestor cycles are still rejected.
    visited.insert(visited_key.clone());
    let results = collect_manifest_entries_inner(root, manifest_path, visited);
    visited.remove(&visited_key);
    results
}

fn collect_manifest_entries_inner(
    root: &AntigravityConfigRoot,
    manifest_path: &Path,
    visited: &mut HashSet<PathBuf>,
) -> Vec<(PathBuf, String)> {
    let Ok(content) = std::fs::read_to_string(manifest_path) else {
        return Vec::new();
    };
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(value) = json5::from_str::<Value>(trimmed) else {
        log::debug!(
            "Ignoring invalid Antigravity plugins manifest {}",
            manifest_path.display()
        );
        return Vec::new();
    };
    let Some(manifest_object) = value.as_object() else {
        return Vec::new();
    };
    let manifest_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));

    let mut results = Vec::new();

    if let Some(entries) = manifest_object.get("entries").and_then(Value::as_array) {
        for entry in entries {
            let Some(entry_object) = entry.as_object() else {
                continue;
            };
            let Some(raw_path) = entry_object.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Some(entry_dir) = resolve_entry_path(root, manifest_dir, raw_path) else {
                continue;
            };
            if !entry_dir.is_dir() {
                continue;
            }
            let entry_filter = parse_plugin_filter(entry);
            let mut candidates = Vec::new();
            collect_entry_candidates(&entry_dir, &entry_filter, &mut candidates);
            for (candidate_path, relative) in candidates {
                if filter_allows(&entry_filter, &relative) {
                    results.push((candidate_path, relative));
                }
            }
        }
    }

    if let Some(inherits) = manifest_object.get("inherits").and_then(Value::as_array) {
        for inherit in inherits {
            let Some(inherit_object) = inherit.as_object() else {
                continue;
            };
            let Some(raw_path) = inherit_object.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Some(inherited_manifest) = resolve_entry_path(root, manifest_dir, raw_path) else {
                continue;
            };
            if !inherited_manifest.is_file() {
                continue;
            }
            let inherit_filter = parse_plugin_filter(inherit);
            for (candidate_path, relative) in
                collect_manifest_entries(root, &inherited_manifest, visited)
            {
                if filter_allows(&inherit_filter, &relative) {
                    results.push((candidate_path, relative));
                }
            }
        }
    }

    results
}

fn collect_entry_candidates(
    entry_dir: &Path,
    entry_filter: &PluginFilter,
    output: &mut Vec<(PathBuf, String)>,
) {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut push_candidate = |path: PathBuf, relative: String| {
        let key = path_dedup_key(&path);
        if seen.insert(key) {
            output.push((path, relative));
        }
    };

    let entry_name = entry_dir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();

    // The entry may point at a single plugin directory.
    if !entry_name.is_empty() && is_plugin_directory(entry_dir) {
        push_candidate(entry_dir.to_path_buf(), entry_name.clone());
    }

    // A directory entry normally contains plugin folders one level deep.
    if let Ok(entries) = std::fs::read_dir(entry_dir) {
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .filter(|path| {
                path.file_name()
                    .map(|name| !name.to_string_lossy().starts_with('.'))
                    .unwrap_or(false)
            })
            .collect();
        children.sort();
        for child in children {
            let relative = child
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            push_candidate(child, relative);
        }
    }

    // `include_only` may name nested items (`category/plugin`), which the
    // one-level directory scan above would otherwise never see.
    for pattern in &entry_filter.include_only {
        let normalized = pattern.trim().replace('\\', "/");
        let normalized = normalized.trim_matches('/');
        if !normalized.contains('/') {
            continue;
        }
        let candidate = entry_dir.join(crate::coding::tools::path_utils::to_platform_path(
            normalized,
        ));
        if candidate.is_dir() {
            push_candidate(candidate, normalized.to_string());
        }
    }
}

/// Expand a `plugins.json` path entry against its manifest directory and the
/// root's platform (local host, UNC WSL, or Linux absolute inside WSL).
fn resolve_entry_path(
    root: &AntigravityConfigRoot,
    manifest_dir: &Path,
    raw: &str,
) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    let wsl_distro = wsl_distro_for_root(root);

    if normalized == "~" || normalized.starts_with("~/") {
        let rest = normalized.strip_prefix("~/").unwrap_or("");
        if let Some(linux_home) = root.linux_user_root.as_deref() {
            let linux_path = if rest.is_empty() {
                linux_home.trim_end_matches('/').to_string()
            } else {
                format!("{}/{}", linux_home.trim_end_matches('/'), rest)
            };
            let distro = wsl_distro?;
            return Some(runtime_location::build_windows_unc_path(
                &distro, &linux_path,
            ));
        }
        let home = dirs::home_dir()?;
        let relative = crate::coding::tools::path_utils::to_platform_path(rest);
        return Some(if relative.is_empty() {
            home
        } else {
            home.join(relative)
        });
    }

    // A WSL-side Linux absolute path (or an explicitly provided UNC path).
    if normalized.starts_with('/') && !normalized.starts_with("//") {
        if let Some(distro) = wsl_distro.as_deref() {
            return Some(runtime_location::build_windows_unc_path(
                &distro, &normalized,
            ));
        }
        return Some(PathBuf::from(trimmed));
    }

    if normalized.starts_with("//") {
        return Some(PathBuf::from(trimmed));
    }
    if normalized.len() >= 2 && normalized.as_bytes()[1] == b':' {
        return Some(PathBuf::from(trimmed));
    }

    let relative_platform = crate::coding::tools::path_utils::to_platform_path(&normalized);
    Some(manifest_dir.join(relative_platform))
}

fn wsl_distro_for_root(root: &AntigravityConfigRoot) -> Option<String> {
    if let Some(distro) = &root.wsl_distro {
        return Some(distro.clone());
    }
    if let Some(wsl) = runtime_location::parse_wsl_unc_path(&root.config_dir.to_string_lossy()) {
        return Some(wsl.distro);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_json(path: &Path, value: Value) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create fixture dir");
        }
        std::fs::write(path, serde_json::to_string_pretty(&value).unwrap())
            .expect("write fixture json");
    }

    fn local_root(config_dir: PathBuf) -> AntigravityConfigRoot {
        AntigravityConfigRoot {
            config_dir,
            wsl_distro: None,
            linux_user_root: None,
        }
    }

    fn find_plugin<'a>(
        plugins: &'a [AntigravityPluginInfo],
        plugin_id: &str,
    ) -> &'a AntigravityPluginInfo {
        plugins
            .iter()
            .find(|plugin| plugin.plugin_id == plugin_id)
            .unwrap_or_else(|| {
                panic!(
                    "plugin '{}' not found in {:?}",
                    plugin_id,
                    plugins
                        .iter()
                        .map(|plugin| plugin.plugin_id.as_str())
                        .collect::<Vec<_>>()
                )
            })
    }

    #[test]
    fn discovers_manifest_variants_and_fallback_plugin_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let config_dir = temp.path().join("config");
        let plugins = config_dir.join("plugins");

        write_json(
            &plugins.join("alpha/plugin.json"),
            json!({ "name": "alpha", "displayName": "Alpha Plugin" }),
        );

        // Shape used by googlecolab/google-colab-cli: manifest hidden in
        // `.antigravity-plugin/`, with MCP config and a skill.
        let colab = plugins.join("google-colab-cli");
        write_json(
            &colab.join(".antigravity-plugin/plugin.json"),
            json!({ "name": "google-colab", "displayName": "Google Colab" }),
        );
        write_json(
            &colab.join("mcp_config.json"),
            json!({
                "mcpServers": {
                    "colab-mcp": {
                        "command": "uvx",
                        "args": ["colab-mcp"]
                    }
                }
            }),
        );
        let colab_skill = colab.join("skills/colab-operator");
        std::fs::create_dir_all(&colab_skill).unwrap();
        std::fs::write(
            colab_skill.join("SKILL.md"),
            "---\nname: colab-operator\n---\n\nbody\n",
        )
        .unwrap();

        write_json(
            &plugins.join("gemini-extension/.gemini-plugin/plugin.json"),
            json!({ "name": "gemini-ext-name" }),
        );
        write_json(
            &plugins.join("claude-style/.claude-plugin/plugin.json"),
            json!({ "name": "claude-style-name" }),
        );
        write_json(
            &plugins.join("gemini-json/gemini-extension.json"),
            json!({ "name": "gemini-json-name" }),
        );

        // No manifest, but a direct mcp_config.json / skills directory.
        write_json(
            &plugins.join("mcp-only/mcp_config.json"),
            json!({ "mcpServers": {} }),
        );
        std::fs::create_dir_all(plugins.join("skills-only/skills/demo")).unwrap();
        std::fs::write(plugins.join("skills-only/skills/demo/SKILL.md"), "x").unwrap();

        // Hidden and non-plugin directories must be skipped.
        write_json(
            &plugins.join(".hidden/plugin.json"),
            json!({ "displayName": "Hidden" }),
        );
        std::fs::create_dir_all(plugins.join("not-a-plugin")).unwrap();
        std::fs::write(plugins.join("not-a-plugin/README.md"), "nope").unwrap();

        let plugins = discover_plugins_in_config_root(&local_root(config_dir));

        let ids: Vec<&str> = plugins.iter().map(|p| p.plugin_id.as_str()).collect();
        assert_eq!(ids, vec![
            "alpha",
            "claude-style",
            "gemini-extension",
            "gemini-json",
            "google-colab-cli",
            "mcp-only",
            "skills-only",
        ]);

        assert_eq!(find_plugin(&plugins, "alpha").display_name, "Alpha Plugin");
        let colab_plugin = find_plugin(&plugins, "google-colab-cli");
        assert_eq!(colab_plugin.display_name, "Google Colab");
        assert_eq!(colab_plugin.install_path, colab);
        assert!(colab_plugin.wsl_distro.is_none());
        assert_eq!(
            find_plugin(&plugins, "gemini-extension").display_name,
            "gemini-ext-name"
        );
        assert_eq!(
            find_plugin(&plugins, "claude-style").display_name,
            "claude-style-name"
        );
        assert_eq!(
            find_plugin(&plugins, "gemini-json").display_name,
            "gemini-json-name"
        );
        assert_eq!(find_plugin(&plugins, "mcp-only").display_name, "mcp-only");
        assert_eq!(find_plugin(&plugins, "skills-only").display_name, "skills-only");
    }

    #[test]
    fn plugins_json_entries_inherits_cycles_and_filters() {
        let temp = tempfile::tempdir().unwrap();
        let config_dir = temp.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();

        let shared = temp.path().join("shared");
        for name in ["keep-a", "keep-b", "drop"] {
            write_json(
                &shared.join(name).join("plugin.json"),
                json!({ "displayName": format!("Shared {name}") }),
            );
        }
        write_json(
            &shared.join("nested/deep-plugin/plugin.json"),
            json!({ "displayName": "Deep Plugin" }),
        );

        let extra = temp.path().join("extra");
        for name in ["excluded-plugin", "kept-plugin"] {
            write_json(
                &extra.join(name).join("plugin.json"),
                json!({ "displayName": format!("Extra {name}") }),
            );
        }

        write_json(
            &config_dir.join("base-plugins.json"),
            json!({
                "inherits": [{ "path": "plugins.json" }],
                "entries": [{ "path": "../shared", "exclude": ["drop"] }]
            }),
        );
        write_json(
            &config_dir.join("plugins.json"),
            json!({
                "inherits": [
                    { "path": "base-plugins.json", "include_only": ["keep-b"] }
                ],
                "entries": [
                    {
                        "path": "../shared",
                        "include_only": ["keep-a", "keep-b", "nested/deep-plugin"]
                    },
                    {
                        "path": "../extra",
                        "exclude": ["excluded-plugin"]
                    }
                ]
            }),
        );

        let plugins = discover_plugins_in_config_root(&local_root(config_dir));

        let ids: Vec<&str> = plugins.iter().map(|p| p.plugin_id.as_str()).collect();
        assert_eq!(ids, vec![
            "deep-plugin",
            "keep-a",
            "keep-b",
            "kept-plugin",
        ]);
        assert_eq!(
            find_plugin(&plugins, "deep-plugin").display_name,
            "Deep Plugin"
        );
    }

    #[test]
    fn plugins_json_expands_wsl_linux_user_root_paths() {
        let manifest_dir = Path::new(r"\\wsl.localhost\Ubuntu\home\tester\.gemini\config");
        let wsl_root = AntigravityConfigRoot {
            config_dir: manifest_dir.to_path_buf(),
            wsl_distro: Some("Ubuntu".to_string()),
            linux_user_root: Some("/home/tester".to_string()),
        };

        assert_eq!(
            resolve_entry_path(&wsl_root, manifest_dir, "~/projects/plugins")
                .unwrap()
                .to_string_lossy(),
            r"\\wsl.localhost\Ubuntu\home\tester\projects\plugins"
        );
        assert_eq!(
            resolve_entry_path(&wsl_root, manifest_dir, "/opt/antigravity/plugins")
                .unwrap()
                .to_string_lossy(),
            r"\\wsl.localhost\Ubuntu\opt\antigravity\plugins"
        );
        assert_eq!(
            resolve_entry_path(&wsl_root, manifest_dir, "local-plugins").unwrap(),
            manifest_dir.join("local-plugins")
        );

        // Main WSL Direct root has `wsl_distro = None`; the distro still comes
        // from the UNC config dir.
        let main_wsl_root = AntigravityConfigRoot {
            config_dir: manifest_dir.to_path_buf(),
            wsl_distro: None,
            linux_user_root: Some("/home/tester".to_string()),
        };
        assert_eq!(
            resolve_entry_path(&main_wsl_root, manifest_dir, "~/plugins")
                .unwrap()
                .to_string_lossy(),
            r"\\wsl.localhost\Ubuntu\home\tester\plugins"
        );
        assert_eq!(
            resolve_entry_path(&main_wsl_root, manifest_dir, "/var/lib/agy/plugins")
                .unwrap()
                .to_string_lossy(),
            r"\\wsl.localhost\Ubuntu\var\lib\agy\plugins"
        );
    }

    #[test]
    fn dedups_same_path_and_disambiguates_same_directory_name() {
        let temp = tempfile::tempdir().unwrap();
        let config_dir = temp.path().join("config");
        write_json(
            &config_dir.join("plugins/foo/plugin.json"),
            json!({ "displayName": "Local Foo" }),
        );
        write_json(
            &temp.path().join("external/foo/plugin.json"),
            json!({ "displayName": "External Foo" }),
        );
        write_json(
            &config_dir.join("plugins.json"),
            json!({
                "entries": [
                    { "path": "plugins" },
                    { "path": "../external" }
                ]
            }),
        );

        let plugins = discover_plugins_in_config_root(&local_root(config_dir.clone()));

        // `plugins` dir is seen from both the default scan and plugins.json,
        // but deduplicated by path; `foo` appears in two distinct paths.
        assert_eq!(plugins.len(), 2);
        let ids: Vec<&str> = plugins.iter().map(|p| p.plugin_id.as_str()).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert!(ids.contains(&"foo"));
        assert!(ids.iter().any(|id| id.starts_with("foo-")));

        let mut display_names: Vec<&str> = plugins
            .iter()
            .map(|plugin| plugin.display_name.as_str())
            .collect();
        display_names.sort();
        assert_eq!(display_names, vec!["External Foo", "Local Foo"]);

        let mut paths: Vec<&Path> = plugins
            .iter()
            .map(|plugin| plugin.install_path.as_path())
            .collect();
        paths.sort();
        assert_ne!(paths[0], paths[1]);
    }

    #[test]
    fn same_named_plugins_across_wsl_scopes_keep_bare_plugin_ids() {
        let temp = tempfile::tempdir().unwrap();
        let local_config = temp.path().join("local-config");
        let wsl_config = temp.path().join("wsl-config");
        write_json(
            &local_config.join("plugins/google-colab-cli/plugin.json"),
            json!({ "displayName": "Google Colab" }),
        );
        write_json(
            &wsl_config.join("plugins/google-colab-cli/plugin.json"),
            json!({ "displayName": "Google Colab" }),
        );

        let local_root = local_root(local_config);
        let wsl_root = AntigravityConfigRoot {
            config_dir: wsl_config,
            wsl_distro: Some("Ubuntu".to_string()),
            linux_user_root: Some("/home/tester".to_string()),
        };

        let plugins = discover_plugins_in_config_roots(&[local_root, wsl_root]);
        assert_eq!(plugins.len(), 2);
        assert_eq!(plugins[0].plugin_id, "google-colab-cli");
        assert_eq!(plugins[0].wsl_distro, None);
        assert_eq!(plugins[1].plugin_id, "google-colab-cli");
        assert_eq!(plugins[1].wsl_distro.as_deref(), Some("Ubuntu"));
    }

    #[test]
    fn shared_inherited_manifest_applies_each_reference_filters() {
        let temp = tempfile::tempdir().unwrap();
        let config_dir = temp.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let shared_plugins = temp.path().join("shared-plugins");
        for name in ["a", "b"] {
            write_json(
                &shared_plugins.join(name).join("plugin.json"),
                json!({ "name": name }),
            );
        }
        write_json(
            &config_dir.join("shared.json"),
            json!({
                "entries": [{ "path": "../shared-plugins" }]
            }),
        );
        write_json(
            &config_dir.join("plugins.json"),
            json!({
                "inherits": [
                    { "path": "shared.json", "include_only": ["a"] },
                    { "path": "shared.json", "include_only": ["b"] }
                ]
            }),
        );

        let plugins = discover_plugins_in_config_root(&local_root(config_dir));
        let ids: Vec<&str> = plugins.iter().map(|plugin| plugin.plugin_id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[test]
    fn background_wsl_root_policy_skips_stopped_distro_without_querying_home() {
        let queried = std::cell::Cell::new(false);
        let root = resolve_wsl_config_root_policy(
            "Ubuntu",
            true, // wsl_enabled must not bypass the Running check
            false,
            None,
            || panic!("configured distro should not list distros"),
            |distro| Ok(distro.to_string()),
            |distro| {
                assert_eq!(distro, "Ubuntu");
                "Stopped".to_string()
            },
            |_| Some(Some("/home/tester".to_string())),
            |_| {
                queried.set(true);
                Some("/home/tester".to_string())
            },
        );
        assert!(root.is_none());
        assert!(!queried.get());
    }

    #[test]
    fn background_wsl_root_policy_skips_covered_distro_before_listing() {
        let root = resolve_wsl_config_root_policy(
            "Ubuntu",
            false,
            false,
            Some("ubuntu"),
            || panic!("must not list distros"),
            |_| panic!("must not resolve configured distro"),
            |_| panic!("must not query distro state"),
            |_| panic!("must not read cached home"),
            |_| panic!("must not query home"),
        );
        assert!(root.is_none());
    }

    #[test]
    fn background_wsl_root_policy_uses_running_distro() {
        let queried = std::cell::Cell::new(false);
        let root = resolve_wsl_config_root_policy(
            "Ubuntu",
            false,
            false,
            None,
            || panic!("configured distro should not list distros"),
            |distro| Ok(distro.to_string()),
            |_| "Running".to_string(),
            |_| None,
            |_| {
                queried.set(true);
                Some("/home/tester".to_string())
            },
        )
        .expect("running distro should produce a WSL root");
        assert!(queried.get());
        assert_eq!(root.wsl_distro.as_deref(), Some("Ubuntu"));
        assert_eq!(root.linux_user_root.as_deref(), Some("/home/tester"));
        assert_eq!(
            root.config_dir.to_string_lossy(),
            r"\\wsl.localhost\Ubuntu\home\tester\.gemini\config"
        );
    }

    #[test]
    fn explicit_wsl_probe_allows_stopped_distro() {
        let root = resolve_wsl_config_root_policy(
            "Ubuntu",
            false,
            true,
            None,
            || panic!("configured distro should not list distros"),
            |distro| Ok(distro.to_string()),
            |_| "Stopped".to_string(),
            |_| None,
            |_| Some("/home/tester".to_string()),
        )
        .expect("explicit probe should allow a stopped distro");
        assert_eq!(root.wsl_distro.as_deref(), Some("Ubuntu"));
    }

    #[test]
    fn wsl_root_policy_skips_docker_desktop_distros_when_unconfigured() {
        let root = resolve_wsl_config_root_policy(
            "",
            false,
            false,
            None,
            || {
                Ok(vec![
                    "docker-desktop".to_string(),
                    "docker-desktop-data".to_string(),
                    "Ubuntu".to_string(),
                ])
            },
            |_| panic!("must not resolve configured distro when unconfigured"),
            |_| "Running".to_string(),
            |_| None,
            |_| Some("/home/tester".to_string()),
        )
        .expect("first non-Docker user distro should be selected");
        assert_eq!(root.wsl_distro.as_deref(), Some("Ubuntu"));

        let none_root = resolve_wsl_config_root_policy(
            "",
            false,
            false,
            None,
            || Ok(vec!["docker-desktop".to_string(), "docker-desktop-data".to_string()]),
            |_| panic!("must not resolve configured distro when unconfigured"),
            |_| panic!("must not query distro state when no user distro"),
            |_| panic!("must not read cached home when no user distro"),
            |_| panic!("must not query home when no user distro"),
        );
        assert!(none_root.is_none());
    }

    #[test]
    fn filter_matching_handles_exact_names_and_nested_suffixes() {
        assert!(filter_matches("alpha", "alpha"));
        assert!(!filter_matches("alpha", "beta"));
        assert!(!filter_matches("alpha", "nested/alpha"));
        assert!(filter_matches("nested/alpha", "nested/alpha"));
        assert!(filter_matches("nested/alpha", "root/nested/alpha"));
        assert!(!filter_matches("nested/alpha", "nested/alpha-extra"));
    }
}
