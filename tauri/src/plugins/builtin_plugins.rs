//! Embedded official plugins shipped with the app.
//!
//! The Bun host loads plugins from real package directories, so a built-in
//! plugin is materialised under `<app_data>/plugins/builtin-plugins/<id>` on
//! install and restored from the app binary on every refresh. The directory is
//! deliberately not backed up: the embedded bytes are the only source of truth.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;

use super::paths::PluginPaths;
use super::types::InstalledPluginRecord;

pub struct BuiltinPluginDef {
    /// Directory name and `builtin:<id>` suffix.
    pub id: &'static str,
    /// Package spec recorded in `spec` and `id` of the installed record.
    pub spec: &'static str,
    pub package_name: &'static str,
    pub display_name: &'static str,
    pub version: &'static str,
    /// Market listing kind (`provider`, `agent`, …).
    pub kind: &'static str,
    pub summary_zh: &'static str,
    pub summary_en: &'static str,
    /// Package-relative files materialised into the plugin directory.
    pub files: &'static [(&'static str, &'static [u8])],
}

impl BuiltinPluginDef {
    pub fn file(&self, name: &str) -> Option<&'static [u8]> {
        self.files
            .iter()
            .find(|(file_name, _)| *file_name == name)
            .map(|(_, bytes)| *bytes)
    }

    /// `icon.svg` embedded as `data:image/svg+xml;base64,…` for market cards.
    pub fn icon_data_url(&self) -> String {
        let icon = self.file("icon.svg").unwrap_or_default();
        format!(
            "data:image/svg+xml;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(icon)
        )
    }
}

static SEARCH_X_FILES: &[(&str, &[u8])] = &[
    (
        "package.json",
        include_bytes!("../../resources/builtin_plugins/search-x/package.json"),
    ),
    (
        "icon.svg",
        include_bytes!("../../resources/builtin_plugins/search-x/icon.svg"),
    ),
    (
        "index.mjs",
        include_bytes!("../../resources/builtin_plugins/search-x/index.mjs"),
    ),
    (
        "page.html",
        include_bytes!("../../resources/builtin_plugins/search-x/page.html"),
    ),
];

static BUILTIN_PLUGINS: &[BuiltinPluginDef] = &[BuiltinPluginDef {
    id: "search-x",
    spec: "builtin:search-x",
    package_name: "@ai-toolbox/search-x",
    display_name: "SearchX",
    version: "1.0.0",
    kind: "provider",
    summary_zh: "内置多渠道聚合搜索与网页抓取插件（Exa / Tavily / Firecrawl / TinyFish / Keenable / SearXNG / Grok / GitHub）",
    summary_en: "Built-in multi-channel web search & page fetch plugin (Exa / Tavily / Firecrawl / TinyFish / Keenable / SearXNG / Grok / GitHub)",
    files: SEARCH_X_FILES,
}];

/// Every official plugin embedded in the app.
pub fn all_builtin_plugins() -> &'static [BuiltinPluginDef] {
    BUILTIN_PLUGINS
}

/// Finds a built-in plugin by id, `builtin:<id>` spec or package name.
pub fn find_builtin_plugin(spec_or_id: &str) -> Option<&'static BuiltinPluginDef> {
    let raw = spec_or_id.trim();
    if raw.is_empty() {
        return None;
    }
    let id = raw.strip_prefix("builtin:").unwrap_or(raw).trim();
    BUILTIN_PLUGINS
        .iter()
        .find(|def| def.id == id || def.spec == raw || def.package_name == raw)
}

/// `<app_data>/plugins/builtin-plugins/<id>`.
pub fn builtin_plugin_dir(paths: &PluginPaths, id: &str) -> PathBuf {
    paths.builtin_plugins_dir().join(id)
}

/// Materialised directory of an installed record. Unknown ids are reduced to a
/// single safe path component so a corrupt record can never traverse or make
/// uninstall delete the shared `builtin-plugins` root.
pub fn builtin_plugin_dir_for_record(
    paths: &PluginPaths,
    record: &InstalledPluginRecord,
) -> PathBuf {
    if let Some(def) = find_builtin_plugin(&record.spec).or_else(|| find_builtin_plugin(&record.id))
    {
        return builtin_plugin_dir(paths, def.id);
    }
    let raw = record
        .spec
        .trim()
        .strip_prefix("builtin:")
        .unwrap_or(record.id.trim());
    let safe: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(64)
        .collect();
    builtin_plugin_dir(
        paths,
        if safe.is_empty() { "unknown" } else { &safe },
    )
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes the embedded files into the plugin directory, touching only files
/// whose bytes are missing or differ from the app binary. Writes go through a
/// sibling temporary file and an atomic rename so the Bun host never reads a
/// half-written module.
pub fn materialize_builtin_plugin(
    paths: &PluginPaths,
    def: &BuiltinPluginDef,
) -> Result<PathBuf, String> {
    let dir = builtin_plugin_dir(paths, def.id);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create '{}': {error}", dir.display()))?;
    for (relative, bytes) in def.files {
        if relative.is_empty()
            || relative.contains('/')
            || relative.contains('\\')
            || relative.contains("..")
        {
            return Err(format!("Invalid built-in plugin file name '{relative}'"));
        }
        let target = dir.join(relative);
        if fs::read(&target).is_ok_and(|existing| existing == *bytes) {
            continue;
        }
        let temporary = dir.join(format!(
            ".{relative}.{}.{}.tmp",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        if let Err(error) = fs::write(&temporary, bytes) {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "Failed to write '{}': {error}",
                temporary.display()
            ));
        }
        if let Err(error) = fs::rename(&temporary, &target) {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "Failed to replace '{}': {error}",
                target.display()
            ));
        }
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_x_is_registered_and_embeds_every_file() {
        let def = find_builtin_plugin("builtin:search-x").expect("SearchX built-in plugin");
        assert_eq!(def.id, "search-x");
        assert_eq!(def.spec, "builtin:search-x");
        assert_eq!(def.package_name, "@ai-toolbox/search-x");
        assert_eq!(def.version, "1.0.0");
        assert_eq!(def.kind, "provider");
        assert_eq!(find_builtin_plugin("search-x").unwrap().spec, def.spec);
        assert_eq!(
            find_builtin_plugin("@ai-toolbox/search-x").unwrap().id,
            "search-x"
        );
        assert!(find_builtin_plugin("builtin:missing").is_none());
        assert!(find_builtin_plugin("").is_none());

        let mut names: Vec<&str> = def.files.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        assert_eq!(names, vec!["icon.svg", "index.mjs", "package.json", "page.html"]);
        for (name, bytes) in def.files {
            assert!(!bytes.is_empty(), "{name} is empty");
        }
        assert!(def.icon_data_url().starts_with("data:image/svg+xml;base64,"));
        let encoded = def.icon_data_url();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim_start_matches("data:image/svg+xml;base64,"))
            .unwrap();
        assert_eq!(decoded, def.file("icon.svg").unwrap());
        assert!(def.icon_data_url().len() < 4096);
    }

    #[test]
    fn package_manifest_keeps_provider_entry_and_config_page() {
        let def = find_builtin_plugin("search-x").unwrap();
        let package: serde_json::Value =
            serde_json::from_slice(def.file("package.json").unwrap()).unwrap();
        assert_eq!(package["name"], "@ai-toolbox/search-x");
        assert_eq!(package["version"], "1.0.0");
        assert_eq!(package["type"], "module");
        assert_eq!(package["private"], true);
        assert_eq!(package["main"], "./index.mjs");
        assert!(package.get("keywords").is_none());
        assert_eq!(package["magpie"]["name"], "SearchX");
        assert_eq!(package["magpie"]["icon"], "./icon.svg");
        assert_eq!(package["magpie"]["page"]["id"], "config");
        assert_eq!(package["magpie"]["page"]["file"], "./page.html");
        assert_eq!(package["magpie"]["page"]["titles"]["zh"], "SearchX 配置");
        assert_eq!(package["magpie"]["page"]["titles"]["en"], "SearchX Config");
        assert!(package["magpie"]["summary"]["zh"]
            .as_str()
            .unwrap()
            .contains("GitHub"));
        assert!(package["magpie"]["summary"]["zh"]
            .as_str()
            .unwrap()
            .contains("Keenable"));
        assert!(def.summary_zh.contains("Keenable"));
        assert!(def.summary_en.contains("Keenable"));
        let index = std::str::from_utf8(def.file("index.mjs").unwrap()).unwrap();
        assert!(!index.to_lowercase().contains("workbuddy"));
    }

    #[test]
    fn materialize_writes_missing_or_changed_files_only() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let def = find_builtin_plugin("search-x").unwrap();

        let dir = materialize_builtin_plugin(&paths, def).unwrap();
        assert_eq!(dir, paths.builtin_plugins_dir().join("search-x"));
        for (name, bytes) in def.files {
            assert_eq!(fs::read(dir.join(name)).unwrap(), *bytes);
        }

        fs::write(dir.join("index.mjs"), "corrupted").unwrap();
        fs::remove_file(dir.join("page.html")).unwrap();
        fs::write(dir.join("package.json"), def.file("package.json").unwrap()).unwrap();
        let package_modified = fs::metadata(dir.join("package.json"))
            .unwrap()
            .modified()
            .unwrap();

        materialize_builtin_plugin(&paths, def).unwrap();
        assert_eq!(
            fs::read(dir.join("index.mjs")).unwrap(),
            def.file("index.mjs").unwrap()
        );
        assert_eq!(
            fs::read(dir.join("page.html")).unwrap(),
            def.file("page.html").unwrap()
        );
        assert_eq!(
            fs::metadata(dir.join("package.json"))
                .unwrap()
                .modified()
                .unwrap(),
            package_modified,
            "an identical file is left untouched"
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }
}
