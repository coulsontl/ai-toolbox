pub mod all_api_hub;
pub mod auth_refresh;
pub mod cc_switch;
pub mod claude_code;
pub mod claude_desktop;
pub mod cli_extensions;
pub mod cli_launch_terminal;
pub mod cli_resolver;
// CodeBuddy Code CLI: same engine as WorkBuddy desktop, different config root.
pub mod codebuddy;
pub mod codex;
pub mod config_cleanup;
// Structured TOML/YAML merge for whole-file CLI config text (Hard Rule 15:
// adapters must not re-implement it).
pub mod config_patch;
// Shared host (local vs WSL Direct) for provider config value resolution.
pub mod config_value_host;
// Shared desktop app detection and graceful restart (Claude Desktop / Antigravity).
pub mod desktop_app;
#[cfg(feature = "desktop")]
pub mod deeplink;
pub mod dsh;
pub mod gemini_cli;
pub mod grok;
pub mod hermes;
pub mod host_local_config;
pub mod image;
pub mod kimi;
// Shared identity of the "local file bridge" record every CLI shows when no
// preset is applied (`__local__` / `default`).
pub mod local_bridge;
pub mod magic_context;
pub mod mcp;
pub mod oh_my_openagent;
pub mod oh_my_opencode_slim;
pub mod oh_my_pi;
// Comment-preserving JSONC patch helpers for the shared `~/.omo/omo.jsonc`
// (used by both `oh_my_openagent` for `[opencode]` and `omo_native` for `[native]`).
// Public so the isolation integration test can assert the two blocks stay independent.
pub mod omo_jsonc_patch;
pub mod omo_native;
// Resolver for OMP-style config values (exact env name or literal / !command).
pub mod omp_config_value;
pub mod open_claw;
pub mod oauth_relay;
pub mod open_code;
// Mirror applied Claude Code / Codex model lists into Paseo's config.json.
pub mod paseo;
pub mod pi;
// Resolver for Pi-style config values (env interpolation / !command) used by the
// common model-discovery and connectivity commands.
pub mod pi_config_value;
// Shared `models[].cost` normalization for Pi-family schemas (Pi / OmO Native /
// Oh My Pi / OpenClaw).
pub(crate) mod pi_model_cost;
pub mod preset_models;
// Rebuild a provider map in a new key order; shared by the drag-sortable CLIs
// (pi / oh_my_pi / dsh) so the rule cannot drift between their reorder commands.
pub(crate) mod provider_order;
pub mod proxy_gateway;
pub mod reapply_applied_runtime;
pub mod resource_refresh;
pub mod runtime_location;
pub mod session_manager;
pub mod skills;
pub mod ssh;
pub mod sync_hash;
pub mod tools;
pub(crate) mod url_utils;
// WorkBuddy desktop and CodeBuddy Code share one engine for their custom-model
// contract.
pub mod workbuddy;
pub mod workbuddy_family;
pub mod wsl;
pub mod zcode;

mod db_id;
pub(crate) mod file_io;
#[cfg(test)]
pub(crate) mod test_env {
    use std::sync::{LazyLock, Mutex, MutexGuard};

    static TEST_ENV_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    pub(crate) fn lock() -> MutexGuard<'static, ()> {
        // Recover from a poisoned lock instead of propagating the panic: other
        // tests still need to take this lock even after one holder panicked
        // (e.g. an optional CLI helper that only exists on some dev machines).
        TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub(crate) mod prompt_file;
pub use db_id::{
    db_build_id, db_clean_id, db_extract_id, db_extract_id_opt, db_new_id, db_record_id,
};

mod path_expand;
pub use path_expand::expand_local_path;

/// Masks a credential for display: empty input yields `None`, tokens of at
/// most 12 characters are shown verbatim, longer tokens keep the first and
/// last 6 characters around `...`.
pub(crate) fn mask_token_preview(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let char_count = trimmed.chars().count();
    if char_count <= 12 {
        return Some(trimmed.to_string());
    }
    let head: String = trimmed.chars().take(6).collect();
    let tail: String = trimmed
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Some(format!("{head}...{tail}"))
}

/// Resolves the user's home directory, preferring `USERPROFILE` then `HOME`
/// (skipping empty values) before falling back to `dirs::home_dir()`.
///
/// `dirs::home_dir()` resolves the Windows profile through the Known Folder
/// API, which ignores `USERPROFILE`/`HOME`; honoring those variables first lets
/// an isolated launcher keep the app away from the real user profile.
pub(crate) fn env_home_dir() -> Result<std::path::PathBuf, String> {
    resolve_home_dir(|key| std::env::var_os(key), dirs::home_dir)
        .ok_or_else(|| "Failed to get home directory".to_string())
}

fn resolve_home_dir(
    get_env: impl Fn(&str) -> Option<std::ffi::OsString>,
    fallback: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    ["USERPROFILE", "HOME"]
        .into_iter()
        .filter_map(get_env)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .next()
        .or_else(fallback)
}

#[cfg(test)]
mod env_home_dir_tests {
    use super::resolve_home_dir;
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), OsString::from(value)))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn non_empty_env_vars_take_priority_over_fallback() {
        assert_eq!(
            resolve_home_dir(
                lookup(&[("USERPROFILE", r"C:\Users\alice"), ("HOME", "/home/alice")]),
                || Some(PathBuf::from("/fallback")),
            ),
            Some(PathBuf::from(r"C:\Users\alice"))
        );
        assert_eq!(
            resolve_home_dir(lookup(&[("HOME", "/home/alice")]), || Some(
                PathBuf::from("/fallback")
            )),
            Some(PathBuf::from("/home/alice"))
        );
    }

    #[test]
    fn empty_env_vars_are_skipped() {
        assert_eq!(
            resolve_home_dir(lookup(&[("USERPROFILE", ""), ("HOME", "/home/alice")]), || Some(
                PathBuf::from("/fallback")
            )),
            Some(PathBuf::from("/home/alice"))
        );
        assert_eq!(
            resolve_home_dir(lookup(&[("USERPROFILE", ""), ("HOME", "")]), || Some(
                PathBuf::from("/fallback")
            )),
            Some(PathBuf::from("/fallback"))
        );
    }

    #[test]
    fn missing_env_vars_use_fallback_and_report_none_without_one() {
        assert_eq!(
            resolve_home_dir(lookup(&[]), || Some(PathBuf::from("/fallback"))),
            Some(PathBuf::from("/fallback"))
        );
        assert_eq!(resolve_home_dir(lookup(&[]), || None), None);
    }
}
