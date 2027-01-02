//! Every path the plugin system owns, derived from one app data directory.
//!
//! Keeping these in one place means a future per-user or portable data-root
//! change only has to move `app_data_dir`; no caller builds a plugin path by
//! hand.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginPaths {
    app_data_dir: PathBuf,
}

impl PluginPaths {
    pub fn new(app_data_dir: impl Into<PathBuf>) -> Self {
        Self {
            app_data_dir: app_data_dir.into(),
        }
    }

    /// `<app_data>/plugins`.
    pub fn root(&self) -> PathBuf {
        self.app_data_dir.join("plugins")
    }

    /// `<app_data>/plugins/packages` — the Bun workspace (`package.json`,
    /// `node_modules`) npm and GitHub packages are installed into.
    pub fn packages_dir(&self) -> PathBuf {
        self.root().join("packages")
    }

    /// `<app_data>/plugins/magpie-compat` — read-only Magpie-layout config
    /// view (`plugins.json`, `library.json`) used as the plugin host's
    /// working directory. Rebuilt on every host start and deliberately not
    /// backed up: everything in it is derived or empty scaffolding.
    pub fn magpie_compat_dir(&self) -> PathBuf {
        self.root().join("magpie-compat")
    }

    /// `<app_data>/plugins/magpie-compat/plugins.json`.
    pub fn magpie_compat_plugins_path(&self) -> PathBuf {
        self.magpie_compat_dir().join("plugins.json")
    }

    /// `<app_data>/plugins/magpie-compat/library.json`.
    pub fn magpie_compat_library_path(&self) -> PathBuf {
        self.magpie_compat_dir().join("library.json")
    }

    /// `<app_data>/plugins/plugin-auth.json` — OpenCode-shaped sign-in state.
    pub fn auth_path(&self) -> PathBuf {
        self.root().join("plugin-auth.json")
    }

    /// `<app_data>/plugins/plugin-auth.json.lock` — cross-process writer lock
    /// shared by Rust and the Bun host.
    pub fn auth_lock_path(&self) -> PathBuf {
        self.root().join("plugin-auth.json.lock")
    }

    /// `<app_data>/plugins/account-ref.key` — the HMAC key gateway middleware
    /// `onAccount` refs are made with. Created once and never overwritten.
    pub fn account_ref_key_path(&self) -> PathBuf {
        self.root().join("account-ref.key")
    }

    /// `<app_data>/plugins/agents/builtin` — embedded official agent packages,
    /// materialised so users can read the source the host actually runs.
    pub fn builtin_agents_dir(&self) -> PathBuf {
        self.root().join("agents").join("builtin")
    }

    /// `<app_data>/plugins/builtin-plugins` — embedded official plugin
    /// packages, materialised on install and rebuilt from the app binary on
    /// refresh. Deliberately not backed up: these bytes ship with the app.
    pub fn builtin_plugins_dir(&self) -> PathBuf {
        self.root().join("builtin-plugins")
    }

    /// `<app_data>/plugins/git-plugins` — Git monorepo subdirectory plugins
    /// materialised by cloning the repository and copying one subdirectory.
    pub fn git_plugins_dir(&self) -> PathBuf {
        self.root().join("git-plugins")
    }

    /// `<app_data>/plugins/git-plugins/<slug>-<hash8>`, a collision-free
    /// directory for one Git subdirectory plugin. Reuses the same deterministic
    /// name scheme as plugin data directories so the name can never escape
    /// `git-plugins/`.
    pub fn git_plugin_dir(&self, package_name: &str) -> PathBuf {
        self.git_plugins_dir().join(plugin_data_dir_name(package_name))
    }

    /// `<app_data>/plugins/cache/markets`.
    pub fn market_cache_dir(&self) -> PathBuf {
        self.root().join("cache").join("markets")
    }

    /// `<app_data>/plugins/cache/markets/<market_id>.json`.
    pub fn market_cache_path(&self, market_id: &str) -> PathBuf {
        self.market_cache_dir().join(format!("{market_id}.json"))
    }

    /// `<app_data>/plugins/cache/npm-meta.json`.
    pub fn npm_cache_path(&self) -> PathBuf {
        self.root().join("cache").join("npm-meta.json")
    }

    /// `<app_data>/plugins/cache/magpie-dist-index.json` — the cached index of
    /// the official Magpie `dist` branch.
    pub fn dist_index_cache_path(&self) -> PathBuf {
        self.root().join("cache").join("magpie-dist-index.json")
    }

    /// `<app_data>/plugins/packages/.dist-tarballs` — sha512-verified tarballs
    /// downloaded from the official Magpie `dist` branch.
    pub fn dist_tarball_dir(&self) -> PathBuf {
        self.packages_dir().join(".dist-tarballs")
    }

    /// `<app_data>/plugins/runtime-host` — the Bun host bundle.
    pub fn runtime_host_dir(&self) -> PathBuf {
        self.root().join("runtime-host")
    }

    /// `<app_data>/plugins/runtimes/bun`.
    pub fn bun_runtimes_dir(&self) -> PathBuf {
        self.root().join("runtimes").join("bun")
    }

    /// `<app_data>/plugins/test-runs` — daily JSONL traces of connectivity tests.
    ///
    /// These are diagnostic data, not configuration: they are intentionally kept
    /// outside SQLite so backups and restores never carry test bodies.
    pub fn test_runs_dir(&self) -> PathBuf {
        self.root().join("test-runs")
    }

    /// `<app_data>/plugins/checkin-runs` — daily JSONL traces of plugin
    /// check-ins, named by Beijing calendar day (`YYYY-MM-DD.jsonl`). Like
    /// `test-runs/`, this is disposable local diagnostics and stays out of
    /// backups; the newest 30 days are retained.
    pub fn checkin_runs_dir(&self) -> PathBuf {
        self.root().join("checkin-runs")
    }

    /// `<app_data>/logs/tool-call-logs` — per-tool JSONL traces of MCP
    /// `tools/call` summaries. Like `test-runs/` and `checkin-runs/`, this is
    /// disposable local diagnostics and stays out of backups; each tool keeps
    /// only its newest 100 records on disk and nothing is held in memory.
    pub fn tool_call_logs_dir(&self) -> PathBuf {
        self.app_data_dir.join("logs").join("tool-call-logs")
    }

    /// `<app_data>/logs/tool-call-logs/<slug>-<hash8>.jsonl`.
    ///
    /// Reuses the plugin data directory naming scheme so a tool name can never
    /// escape the log directory, collide with a Windows reserved device name,
    /// or collide case-insensitively with another tool.
    pub fn tool_call_log_path(&self, tool_name: &str) -> PathBuf {
        self.tool_call_logs_dir()
            .join(format!("{}.jsonl", plugin_data_dir_name(tool_name)))
    }

    /// `<app_data>/plugins/extension-grants.json` — approved file/directory
    /// grants of host extensions.
    pub fn extension_grants_path(&self) -> PathBuf {
        self.root().join("extension-grants.json")
    }

    /// `<app_data>/plugins/custom-channel-quotas.json` — cached usage/balance
    /// snapshots for custom channels (disposable local state, not backed up).
    pub fn custom_channel_quotas_path(&self) -> PathBuf {
        self.root().join("custom-channel-quotas.json")
    }

    /// `<app_data>/plugins/channel-rate-limit-state.json` — persisted RPH/RPD
    /// rate-limit buckets (disposable local state, not backed up).
    pub fn channel_rate_limit_state_path(&self) -> PathBuf {
        self.root().join("channel-rate-limit-state.json")
    }

    /// `<app_data>/plugins/api-key-rate-limit-state.json` — persisted API-key
    /// RPH/RPD rate-limit buckets (disposable local state, not backed up).
    pub fn api_key_rate_limit_state_path(&self) -> PathBuf {
        self.root().join("api-key-rate-limit-state.json")
    }

    /// `<app_data>/plugins/extension-process-grants.json` — remembered
    /// executable approvals of host extensions.
    pub fn extension_process_grants_path(&self) -> PathBuf {
        self.root().join("extension-process-grants.json")
    }

    /// `<app_data>/plugins/webview-profiles` — isolated webview data
    /// directories for plugin extension webviews.
    pub fn webview_profiles_dir(&self) -> PathBuf {
        self.root().join("webview-profiles")
    }

    /// `<app_data>/plugins/webview-profiles/<hash8>/<profile>`.
    pub fn webview_profile_dir(&self, plugin_id: &str, profile: &str) -> PathBuf {
        self.webview_profiles_dir()
            .join(plugin_hash_prefix(plugin_id))
            .join(profile)
    }

    /// `<app_data>/plugins/data` — private per-plugin persistent storage.
    pub fn data_dir(&self) -> PathBuf {
        self.root().join("data")
    }

    /// `<app_data>/plugins/data/<slug>-<hash>`, a collision-free directory for
    /// one plugin. The slug is cosmetic; the SHA-256 prefix is what keeps two
    /// plugin ids with the same slug apart, and the joined name can never
    /// escape `data/`.
    pub fn plugin_data_dir(&self, plugin_id: &str) -> PathBuf {
        self.data_dir().join(plugin_data_dir_name(plugin_id))
    }

    /// `<plugin_data_dir>/kv.json`.
    pub fn plugin_kv_path(&self, plugin_id: &str) -> PathBuf {
        self.plugin_data_dir(plugin_id).join("kv.json")
    }

    /// `<plugin_data_dir>/files` — the plugin's private file tree.
    pub fn plugin_files_dir(&self, plugin_id: &str) -> PathBuf {
        self.plugin_data_dir(plugin_id).join("files")
    }

    /// `<app_data>/plugins/task-secrets.key` — the AES-256-GCM key shared by
    /// scheduled-task secrets and notification channels. Created once and never
    /// overwritten.
    pub fn task_secrets_key_path(&self) -> PathBuf {
        self.root().join("task-secrets.key")
    }

    /// `<app_data>/plugins/task-runs` — per-task JSONL execution traces.
    pub fn task_runs_dir(&self) -> PathBuf {
        self.root().join("task-runs")
    }

    /// `<app_data>/plugins/task-runs/<sha16>.jsonl`.
    ///
    /// The file name is a hash, so a task id can never inject path separators
    /// or reserved device names.
    pub fn task_runs_path(&self, task_id: &str) -> PathBuf {
        self.task_runs_dir()
            .join(format!("{}.jsonl", task_hash_prefix(task_id)))
    }

    /// `<app_data>/plugins/task-storage` — encrypted per-task key/value storage.
    pub fn task_storage_dir(&self) -> PathBuf {
        self.root().join("task-storage")
    }

    /// `<app_data>/plugins/task-storage/<sha16>.enc`.
    pub fn task_storage_path(&self, task_id: &str) -> PathBuf {
        self.task_storage_dir()
            .join(format!("{}.enc", task_hash_prefix(task_id)))
    }

    /// `<app_data>/plugins/task-browser-profiles` — isolated, persistent
    /// built-in browser profiles for scheduled tasks (disposable local state,
    /// not backed up).
    pub fn task_browser_profiles_dir(&self) -> PathBuf {
        self.root().join("task-browser-profiles")
    }

    /// `<app_data>/plugins/task-browser-profiles/<sha16>`.
    pub fn task_browser_profile_dir(&self, task_id: &str) -> PathBuf {
        self.task_browser_profiles_dir()
            .join(task_hash_prefix(task_id))
    }

    /// Create the directories the plugin system writes into.
    pub fn ensure_dirs(&self) -> Result<(), String> {
        for dir in [
            self.root(),
            self.packages_dir(),
            self.magpie_compat_dir(),
            self.market_cache_dir(),
            self.runtime_host_dir(),
            self.bun_runtimes_dir(),
            self.data_dir(),
            self.git_plugins_dir(),
        ] {
            fs::create_dir_all(&dir)
                .map_err(|error| format!("Failed to create {}: {error}", dir.display()))?;
        }
        Ok(())
    }

    pub fn app_data_dir(&self) -> &Path {
        &self.app_data_dir
    }
}

fn plugin_data_dir_name(plugin_id: &str) -> String {
    format!("{}-{}", plugin_slug(plugin_id), plugin_hash_prefix(plugin_id))
}

/// First 8 hex characters of the plugin id's SHA-256, used where a short,
/// filesystem- and label-safe discriminator is needed.
pub(crate) fn plugin_hash_prefix(plugin_id: &str) -> String {
    let digest = Sha256::digest(plugin_id.as_bytes());
    hex::encode(&digest[..4])
}

/// First 16 hex characters of the task id's SHA-256. Task ids come from the
/// frontend and may contain slashes or other path syntax, so they only ever
/// reach the filesystem as this digest.
pub(crate) fn task_hash_prefix(task_id: &str) -> String {
    let digest = Sha256::digest(task_id.as_bytes());
    hex::encode(&digest[..8])
}

fn plugin_slug(plugin_id: &str) -> String {
    let mut slug = String::new();
    for character in plugin_id.chars() {
        let lowered = character.to_ascii_lowercase();
        if lowered.is_ascii_lowercase() || lowered.is_ascii_digit() || matches!(lowered, '-' | '_')
        {
            slug.push(lowered);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() == 32 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() || is_reserved_windows_name(slug) {
        "plugin".to_string()
    } else {
        slug.to_string()
    }
}

/// Whether `name` is one of Windows' reserved device names (`CON`, `NUL`,
/// `COM1`…), with or without an extension.
pub(crate) fn is_reserved_windows_name(name: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_plugin_paths_live_under_the_app_data_plugins_dir() {
        let paths = PluginPaths::new(PathBuf::from("/data/app"));
        let root = paths.root();

        assert_eq!(paths.packages_dir(), root.join("packages"));
        assert_eq!(paths.magpie_compat_dir(), root.join("magpie-compat"));
        assert_eq!(
            paths.magpie_compat_plugins_path(),
            root.join("magpie-compat").join("plugins.json")
        );
        assert_eq!(
            paths.magpie_compat_library_path(),
            root.join("magpie-compat").join("library.json")
        );
        assert_eq!(paths.auth_path(), root.join("plugin-auth.json"));
        assert_eq!(paths.auth_lock_path(), root.join("plugin-auth.json.lock"));
        assert_eq!(paths.account_ref_key_path(), root.join("account-ref.key"));
        assert_eq!(paths.builtin_plugins_dir(), root.join("builtin-plugins"));
        assert_eq!(paths.git_plugins_dir(), root.join("git-plugins"));
        assert_eq!(
            paths.git_plugin_dir("@scope/demo"),
            root.join("git-plugins").join("scope-demo-6b73fbdc")
        );
        assert_eq!(paths.market_cache_dir(), root.join("cache").join("markets"));
        assert_eq!(
            paths.market_cache_path("magpie-community"),
            root.join("cache")
                .join("markets")
                .join("magpie-community.json")
        );
        assert_eq!(
            paths.npm_cache_path(),
            root.join("cache").join("npm-meta.json")
        );
        assert_eq!(
            paths.dist_index_cache_path(),
            root.join("cache").join("magpie-dist-index.json")
        );
        assert_eq!(
            paths.dist_tarball_dir(),
            root.join("packages").join(".dist-tarballs")
        );
        assert_eq!(paths.runtime_host_dir(), root.join("runtime-host"));
        assert_eq!(paths.bun_runtimes_dir(), root.join("runtimes").join("bun"));
        assert_eq!(paths.data_dir(), root.join("data"));
        assert_eq!(
            paths.task_secrets_key_path(),
            root.join("task-secrets.key")
        );
        assert_eq!(paths.task_runs_dir(), root.join("task-runs"));
        assert_eq!(paths.checkin_runs_dir(), root.join("checkin-runs"));
        assert_eq!(
            paths.tool_call_logs_dir(),
            paths.app_data_dir().join("logs").join("tool-call-logs")
        );
        assert_eq!(
            paths.tool_call_log_path("demo_echo"),
            paths
                .app_data_dir()
                .join("logs")
                .join("tool-call-logs")
                .join(format!("{}.jsonl", plugin_data_dir_name("demo_echo")))
        );
        assert_eq!(paths.task_storage_dir(), root.join("task-storage"));
        assert_eq!(
            paths.task_browser_profiles_dir(),
            root.join("task-browser-profiles")
        );
        assert_eq!(
            paths.extension_grants_path(),
            root.join("extension-grants.json")
        );
        assert_eq!(
            paths.extension_process_grants_path(),
            root.join("extension-process-grants.json")
        );
        assert_eq!(
            paths.custom_channel_quotas_path(),
            root.join("custom-channel-quotas.json")
        );
        assert_eq!(
            paths.channel_rate_limit_state_path(),
            root.join("channel-rate-limit-state.json")
        );
        assert_eq!(
            paths.api_key_rate_limit_state_path(),
            root.join("api-key-rate-limit-state.json")
        );
        assert_eq!(
            paths.webview_profiles_dir(),
            root.join("webview-profiles")
        );
        assert_eq!(
            paths.webview_profile_dir("@scope/demo", "default"),
            root.join("webview-profiles").join("6b73fbdc").join("default")
        );

        let data = paths.plugin_data_dir("@scope/demo");
        assert_eq!(data.parent(), Some(paths.data_dir().as_path()));
        assert_eq!(data.file_name().unwrap(), "scope-demo-6b73fbdc");
        assert_eq!(paths.plugin_kv_path("@scope/demo"), data.join("kv.json"));
        assert_eq!(paths.plugin_files_dir("@scope/demo"), data.join("files"));
    }

    #[test]
    fn task_paths_are_hash_named_and_cannot_escape_their_directories() {
        let paths = PluginPaths::new(PathBuf::from("/data/app"));
        for task_id in ["demo", "../../evil", "..\\..\\evil", "C:/Windows", ""] {
            let runs = paths.task_runs_path(task_id);
            let storage = paths.task_storage_path(task_id);
            let browser_profile = paths.task_browser_profile_dir(task_id);
            assert_eq!(runs.parent(), Some(paths.task_runs_dir().as_path()));
            assert_eq!(storage.parent(), Some(paths.task_storage_dir().as_path()));
            assert_eq!(
                browser_profile.parent(),
                Some(paths.task_browser_profiles_dir().as_path())
            );
            let stem = runs.file_stem().unwrap().to_string_lossy().to_string();
            assert_eq!(stem.len(), 16);
            assert!(stem.chars().all(|ch| ch.is_ascii_hexdigit()), "{stem}");
            assert_eq!(
                storage.file_stem().unwrap().to_string_lossy(),
                stem,
                "both files share the task hash"
            );
            assert_eq!(
                browser_profile.file_name().unwrap().to_string_lossy(),
                stem,
                "browser profile shares the task hash"
            );
        }
        assert_eq!(
            paths.task_runs_path("demo"),
            paths
                .task_runs_dir()
                .join(format!("{}.jsonl", task_hash_prefix("demo")))
        );
    }

    #[test]
    fn tool_call_log_paths_cannot_escape_the_logs_dir() {
        let paths = PluginPaths::new(PathBuf::from("/data/app"));
        for tool_name in [
            "../../evil",
            "..\\..\\evil",
            "C:/Windows",
            "CON",
            "",
            "   ",
            "demo_echo",
            "Demo_Echo",
        ] {
            let path = paths.tool_call_log_path(tool_name);
            assert_eq!(path.parent(), Some(paths.tool_call_logs_dir().as_path()));
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            assert!(!name.contains(".."), "{name}");
            assert!(!name.contains('/'), "{name}");
            assert!(!name.contains('\\'), "{name}");
            assert!(!name.contains(':'), "{name}");
            assert!(name.ends_with(".jsonl"), "{name}");
            assert!(!is_reserved_windows_name(&name), "{name}");
        }
        assert_ne!(
            paths.tool_call_log_path("Demo_Echo"),
            paths.tool_call_log_path("demo_echo")
        );
    }

    #[test]
    fn ensure_dirs_creates_every_directory() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());

        paths.ensure_dirs().unwrap();

        for dir in [
            paths.root(),
            paths.packages_dir(),
            paths.magpie_compat_dir(),
            paths.market_cache_dir(),
            paths.runtime_host_dir(),
            paths.bun_runtimes_dir(),
            paths.data_dir(),
            paths.git_plugins_dir(),
        ] {
            assert!(dir.is_dir(), "{} was not created", dir.display());
        }
    }

    #[test]
    fn git_plugin_dirs_are_deterministic_and_cannot_escape_the_git_plugins_dir() {
        let paths = PluginPaths::new(PathBuf::from("/data/app"));
        assert_eq!(
            paths.git_plugin_dir("@scope/demo"),
            paths.git_plugin_dir("@scope/demo")
        );
        assert_ne!(
            paths.git_plugin_dir("@scope/demo"),
            paths.git_plugin_dir("scope-demo")
        );
        assert_eq!(
            paths.git_plugin_dir("@scope/demo").parent(),
            Some(paths.git_plugins_dir().as_path())
        );

        for package_name in ["../../evil", "..\\..\\evil", "C:/Windows", "CON", "", "   "] {
            let directory = paths.git_plugin_dir(package_name);
            assert_eq!(directory.parent(), Some(paths.git_plugins_dir().as_path()));
            let name = directory
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string();
            assert!(!name.contains(".."), "{name}");
            assert!(!name.contains('/'), "{name}");
            assert!(!name.contains('\\'), "{name}");
            assert!(!name.contains(':'), "{name}");
            assert!(!is_reserved_windows_name(&name), "{name}");
            assert!(name.len() <= 32 + 1 + 8, "{name}");
        }
    }

    #[test]
    fn plugin_data_dirs_are_deterministic_and_collision_free() {
        let paths = PluginPaths::new(PathBuf::from("/data/app"));
        assert_eq!(
            paths.plugin_data_dir("@scope/demo"),
            paths.plugin_data_dir("@scope/demo")
        );
        assert_ne!(
            paths.plugin_data_dir("@scope/demo"),
            paths.plugin_data_dir("scope-demo")
        );

        // The slug is cosmetic: ids that sanitize to the same text still get
        // different folders.
        assert_ne!(
            paths.plugin_data_dir("../../evil"),
            paths.plugin_data_dir("..\\..\\evil")
        );
        for plugin_id in ["../../evil", "..\\..\\evil", "C:/Windows", "CON", "", "   "] {
            let name = paths
                .plugin_data_dir(plugin_id)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string();
            assert!(!name.contains(".."), "{name}");
            assert!(!name.contains('/'), "{name}");
            assert!(!name.contains('\\'), "{name}");
            assert!(!name.contains(':'), "{name}");
            assert!(!is_reserved_windows_name(&name), "{name}");
            assert!(name.len() <= 32 + 1 + 8, "{name}");
        }
        assert!(paths
            .plugin_data_dir("CON")
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("plugin-"));
        assert!(paths
            .plugin_data_dir("")
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("plugin-"));

        let long = "A".repeat(80);
        let name = paths
            .plugin_data_dir(&long)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(name.starts_with("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-"));
        assert_eq!(name.len(), 32 + 1 + 8);
    }
}
