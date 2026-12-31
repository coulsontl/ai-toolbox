//! Plugin source parsing, package inspection and local/Bun installation.
//!
//! A plugin is an npm package (installed with `bun add` into
//! `plugins/packages`), a `github:owner/repo` repository, or a local directory
//! / single `*.middleware.js` file. Local paths are referenced in place; the
//! user's files are never copied or deleted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde_json::Value;

use crate::coding::cli_resolver::apply_create_no_window_tokio;
use crate::db::SqliteDbState;

use super::bun_runtime::{BunProbe, BunRuntime};
use super::dist;
use super::git_plugin::{self, BeforeReplaceHook};
use super::market;
use super::paths::PluginPaths;
use super::store;
use super::tasks::types::{
    TaskRunner, DEFAULT_TIMEOUT_SECS, MAX_ACTIONS as MAX_TASK_ACTIONS,
    MAX_FIELDS as MAX_TASK_FIELDS, MAX_SCRIPT_BYTES, MAX_STATUS_FIELDS as MAX_TASK_STATUS_FIELDS,
};
use super::types::{
    empty_json_object, normalize_page_csp_source, InstalledPluginRecord, PluginActionManifest,
    PluginContributions, PluginDeclaredFsRoot, PluginGatewayWidgetManifest, PluginKind,
    PluginLocalizedText, PluginPageCspManifest, PluginPageManifest, PluginPanelManifest,
    PluginPrivacyModelsLauncher, PluginPrivacyRuleCategory, PluginPrivacyRulesManifest,
    PluginReaderManifest, PluginReaderSupport, PluginTabManifest, PluginTaskManifest,
    ProviderRiskManifest,
    PluginTrayManifest, PluginTrayMenuItem, DEFAULT_GATEWAY_WIDGET_HEIGHT,
    DEFAULT_GATEWAY_WIDGET_SPAN, MAX_PAGE_CSP_SOURCES_PER_DIRECTIVE,
};
use super::version::is_newer_version;

/// Single-file middleware entries Magpie accepts, in match order.
const MIDDLEWARE_FILE_SUFFIXES: [&str; 4] = [
    ".middleware.js",
    ".middleware.mjs",
    ".gateway.js",
    ".gateway.mjs",
];
/// Magpie asynchronous gateway hook entries, run in the Bun host.
const HOOKS_FILE_SUFFIXES: [&str; 4] = [".hooks.js", ".hooks.mjs", ".hooks.ts", ".hooks.mts"];
/// Single-file CLI agent packages (`magpie.agent`). They run in the rquickjs
/// agent sandbox, never in Bun.
const AGENT_FILE_SUFFIXES: [&str; 2] = [".agent.js", ".agent.mjs"];
/// How many actions one plugin may add, matching Magpie's `maxActions`.
const MAX_ACTIONS: usize = 32;
/// How many panels one plugin may add, matching Magpie's `maxPanels`.
const MAX_PANELS: usize = 32;
/// How many read-only source readers one package may declare.
const MAX_READERS: usize = 32;
/// How many custom top-bar tabs one package may declare.
const MAX_TABS: usize = 32;
/// How many gateway dashboard widgets one package may declare.
const MAX_GATEWAY_WIDGETS: usize = 32;
/// Built-in dashboard slots a gateway widget may replace.
const GATEWAY_WIDGET_REPLACES_SLOTS: [&str; 4] = ["overview", "trend", "breakdown", "heatmap"];
/// How many scheduled tasks one package may declare.
const MAX_TASKS: usize = 32;
/// How many task-scoped network domains one task may declare.
const MAX_TASK_DOMAINS: usize = 64;
/// How many declared directories/files one package may ask for.
const MAX_FS_ROOTS: usize = 64;
/// How many outbound hosts one package may allow-list.
const MAX_NET_ALLOW_HOSTS: usize = 256;
/// How many items one package's system-tray menu may declare, nested levels
/// included.
pub(crate) const MAX_TRAY_ITEMS: usize = 64;
/// Longest tray item / menu title, in characters.
const MAX_TRAY_TITLE_CHARS: usize = 120;
/// Kinds a tray menu item may take.
const TRAY_ITEM_KINDS: [&str; 4] = ["item", "check", "separator", "submenu"];
/// Actions a clickable tray item may take.
const TRAY_ACTIONS: [&str; 3] = ["openTab", "openWindow", "event"];
/// Capabilities a reader may declare (protocol v1).
const READER_CAPABILITIES: [&str; 3] = ["discover", "stat", "read"];
/// Runtimes a reader worker may run on.
const READER_RUNTIMES: [&str; 3] = ["node", "bun", "binary"];
/// Menus a plugin action can go in (`ActionMenus` in Magpie's page.go).
const ACTION_MENUS: [&str; 2] = ["provider", "agent"];
/// Pages a panel can go in (`PanelSlots` in Magpie's page.go).
const PANEL_SLOTS: [&str; 4] = ["provider", "settings", "usage", "agents"];
const BUN_ADD_TIMEOUT: Duration = Duration::from_secs(300);
const BUN_REMOVE_TIMEOUT: Duration = Duration::from_secs(120);
const BUN_UPDATE_TIMEOUT: Duration = Duration::from_secs(300);
/// Pause before retrying a dist add whose copy was not whole: whatever held a
/// file (an antivirus scan, a host still letting go) gets a moment to finish.
const DIST_ADD_RETRY_DELAY: Duration = Duration::from_secs(2);
/// How many times a directory/file removal is retried while another process
/// (a just-exited host, an antivirus scan or the Windows file indexer) still
/// holds a handle inside it.
const CLEANUP_REMOVE_ATTEMPTS: u32 = 5;
/// First retry pause; each following attempt doubles it (100, 200, 400, 800 ms).
const CLEANUP_RETRY_BASE_DELAY_MS: u64 = 100;

fn middleware_suffix(file_name: &str) -> Option<&'static str> {
    suffix_of(file_name, &MIDDLEWARE_FILE_SUFFIXES)
}

fn hooks_suffix(file_name: &str) -> Option<&'static str> {
    suffix_of(file_name, &HOOKS_FILE_SUFFIXES)
}

fn agent_suffix(file_name: &str) -> Option<&'static str> {
    suffix_of(file_name, &AGENT_FILE_SUFFIXES)
}

fn suffix_of(file_name: &str, suffixes: &'static [&'static str]) -> Option<&'static str> {
    let lower = file_name.to_ascii_lowercase();
    suffixes
        .iter()
        .copied()
        .find(|suffix| lower.ends_with(suffix))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PluginSource {
    Npm {
        spec: String,
        package_name: String,
    },
    Github {
        spec: String,
        owner: String,
        repo: String,
    },
    /// Any other git source `bun add` accepts (GitLab/Bitbucket, `git+https://`,
    /// `git+ssh://`). Recorded with source type `github` so update checks keep
    /// reinstalling it through the saved spec.
    Git {
        spec: String,
    },
    /// A Git repository subdirectory (`#<ref>:<subdir>` or `#:<subdir>`),
    /// shallow-cloned and materialised into `plugins/git-plugins/`.
    GitSubdir {
        spec: String,
        clone_url: String,
        reference: Option<String>,
        subdir: String,
    },
    Local {
        spec: String,
        path: PathBuf,
    },
    /// Official plugin embedded in the app (`builtin:<id>`); materialised
    /// under `plugins/builtin-plugins/<id>` instead of installed via Bun.
    Builtin {
        id: String,
        spec: String,
    },
}

impl PluginSource {
    pub fn spec(&self) -> &str {
        match self {
            Self::Npm { spec, .. }
            | Self::Github { spec, .. }
            | Self::Git { spec }
            | Self::GitSubdir { spec, .. }
            | Self::Local { spec, .. }
            | Self::Builtin { spec, .. } => spec,
        }
    }

    pub fn source_type(&self) -> &'static str {
        match self {
            Self::Npm { .. } => "npm",
            Self::Github { .. } | Self::Git { .. } => "github",
            Self::GitSubdir { .. } => "git",
            Self::Local { .. } => "local",
            Self::Builtin { .. } => "builtin",
        }
    }

    pub fn package_name(&self) -> Option<&str> {
        match self {
            Self::Npm { package_name, .. } => Some(package_name),
            _ => None,
        }
    }
}

/// Resolve what the user typed into a source. Local paths win over npm names so
/// `./plugin.middleware.js` is never mistaken for a package.
pub fn parse_source(spec: &str) -> Result<PluginSource, String> {
    let raw_spec = spec.trim();
    if raw_spec.is_empty() {
        return Err("A plugin source is required".to_string());
    }
    let normalized_spec = normalize_source_scheme_case(raw_spec);
    let spec = normalized_spec.as_str();

    if let Some(rest) = strip_ascii_prefix_ignore_case(spec, "builtin:") {
        let id = rest.trim();
        let def = super::builtin_plugins::find_builtin_plugin(id)
            .filter(|def| def.id == id)
            .ok_or_else(|| {
                format!(
                    "Unknown built-in plugin '{}'",
                    dist::redact_url_userinfo(spec)
                )
            })?;
        return Ok(PluginSource::Builtin {
            id: def.id.to_string(),
            spec: def.spec.to_string(),
        });
    }

    if let Some(rest) = strip_ascii_prefix_ignore_case(spec, "npm:") {
        let after = rest.trim();
        if after.is_empty() || contains_unsafe_source_chars(after) {
            return Err(format!(
                "'{}' is not an npm package name",
                dist::redact_url_userinfo(after)
            ));
        }
        let (package_name, _version) = split_npm_spec(after);
        if !market::is_valid_package_name(package_name) {
            return Err(format!(
                "'{}' is not an npm package name",
                dist::redact_url_userinfo(after)
            ));
        }
        return Ok(PluginSource::Npm {
            spec: after.to_string(),
            package_name: package_name.to_string(),
        });
    }

    if let Some(rest) = strip_ascii_prefix_ignore_case(spec, "github:") {
        let (owner, repo, fragment) = parse_git_repo_spec(rest)?;
        if let Some(subdir) = fragment.as_ref().and_then(|fragment| fragment.subdir.clone()) {
            return Ok(PluginSource::GitSubdir {
                spec: spec.to_string(),
                clone_url: format!("https://github.com/{owner}/{repo}.git"),
                reference: fragment.and_then(|fragment| fragment.reference),
                subdir,
            });
        }
        return Ok(PluginSource::Github {
            spec: spec.to_string(),
            owner,
            repo,
        });
    }
    if let Some(rest) = strip_ascii_prefix_ignore_case(spec, "gitlab:") {
        return parse_hosted_git_shorthand(spec, "gitlab.com", rest);
    }
    if let Some(rest) = strip_ascii_prefix_ignore_case(spec, "bitbucket:") {
        return parse_hosted_git_shorthand(spec, "bitbucket.org", rest);
    }

    if spec.starts_with("git+") || spec.starts_with("git://") {
        return parse_git_url_source(spec);
    }

    if spec.starts_with("https://") || spec.starts_with("http://") {
        return parse_hosted_git_url(spec);
    }

    if spec.starts_with("file:") && !spec.starts_with("file://") {
        return Err(
            "file: sources are not supported; give a local path or file:// URL".to_string(),
        );
    }

    if looks_like_local_path(spec) {
        let path = resolve_local_path(spec)?;
        return Ok(PluginSource::Local {
            spec: spec.to_string(),
            path,
        });
    }

    // `owner/repo[#ref]` is GitHub shorthand unless a local path with that
    // exact name exists.
    if let Ok((owner, repo, fragment)) = parse_github_shorthand(spec) {
        if Path::new(spec).exists() {
            let path = resolve_local_path(spec)?;
            return Ok(PluginSource::Local {
                spec: spec.to_string(),
                path,
            });
        }
        if let Some(subdir) = fragment.as_ref().and_then(|fragment| fragment.subdir.clone()) {
            let reference_part = fragment
                .as_ref()
                .and_then(|fragment| fragment.reference.clone())
                .unwrap_or_default();
            return Ok(PluginSource::GitSubdir {
                spec: format!("github:{owner}/{repo}#{reference_part}:{subdir}"),
                clone_url: format!("https://github.com/{owner}/{repo}.git"),
                reference: fragment.and_then(|fragment| fragment.reference),
                subdir,
            });
        }
        let normalized = match fragment.and_then(|fragment| fragment.reference) {
            Some(reference) => format!("github:{owner}/{repo}#{reference}"),
            None => format!("github:{owner}/{repo}"),
        };
        return Ok(PluginSource::Github {
            spec: normalized,
            owner,
            repo,
        });
    }

    if !contains_unsafe_source_chars(spec) {
        let (package_name, _version) = split_npm_spec(spec);
        if market::is_valid_package_name(package_name) {
            return Ok(PluginSource::Npm {
                spec: spec.to_string(),
                package_name: package_name.to_string(),
            });
        }
    }

    Err(format!(
        "'{}' is not an npm package name, npm:<pkg>, github:owner/repo, owner/repo, a git URL, or a local plugin path",
        dist::redact_url_userinfo(spec)
    ))
}

fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let value_bytes = value.as_bytes();
    let prefix_bytes = prefix.as_bytes();
    if value_bytes.len() >= prefix_bytes.len()
        && value_bytes[..prefix_bytes.len()].eq_ignore_ascii_case(prefix_bytes)
    {
        Some(&value[prefix_bytes.len()..])
    } else {
        None
    }
}

/// Normalize the scheme of a recognized source spec to lowercase while leaving
/// the repository path, ref and subdirectory untouched. Drive-rooted local
/// paths such as `C://...` are never mistaken for a URL scheme.
fn normalize_source_scheme_case(spec: &str) -> String {
    if is_drive_path(spec) {
        return spec.to_string();
    }
    for prefix in ["builtin:", "npm:", "github:", "gitlab:", "bitbucket:"] {
        if let Some(rest) = strip_ascii_prefix_ignore_case(spec, prefix) {
            return format!("{prefix}{rest}");
        }
    }
    if let Some(index) = spec.find("://") {
        let scheme = &spec[..index];
        if !scheme.is_empty()
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        {
            return format!("{}://{}", scheme.to_ascii_lowercase(), &spec[index + 3..]);
        }
    }
    spec.to_string()
}

/// Characters that must never reach a package/git spec handed to Bun: shell
/// metacharacters, whitespace and control characters. `#` is handled by the
/// git-spec parsers because it separates a ref.
fn contains_unsafe_source_chars(value: &str) -> bool {
    value.chars().any(|character| {
        character.is_control()
            || character.is_whitespace()
            || matches!(
                character,
                ';' | '&' | '|' | '$' | '`' | '>' | '<' | '(' | ')' | '{' | '}' | '[' | ']'
                    | '*' | '?' | '!' | '\'' | '"' | '~' | '^' | '%'
            )
    })
}

fn is_safe_git_ref(reference: &str) -> bool {
    !reference.is_empty()
        && reference.len() <= 256
        && !reference.starts_with('-')
        && !reference.starts_with('/')
        && !reference.ends_with('/')
        && !reference.contains("..")
        && !reference.contains("@{")
        && !reference.contains(':')
        && !reference.contains('#')
        && !reference.contains('\\')
        && !contains_unsafe_source_chars(reference)
}

/// Validate a monorepo subdirectory inside a Git plugin spec: relative,
/// `/`-separated, at most 256 bytes, no empty/`.`/`..` segments, and no
/// whitespace, control characters, backslashes or shell metacharacters.
pub(super) fn validate_git_subdir(subdir: &str) -> Result<(), String> {
    if subdir.is_empty() {
        return Err("Git subdirectory must not be empty".to_string());
    }
    if subdir.len() > 256 {
        return Err("Git subdirectory is too long (at most 256 bytes)".to_string());
    }
    if subdir.starts_with('/') {
        return Err("Git subdirectory must be relative (no leading '/')".to_string());
    }
    if subdir.contains('\\')
        || subdir.contains(':')
        || subdir.contains('#')
        || subdir.contains('\0')
    {
        return Err("Git subdirectory contains unsafe characters".to_string());
    }
    if contains_unsafe_source_chars(subdir) {
        return Err("Git subdirectory contains unsafe characters".to_string());
    }
    for segment in subdir.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!(
                "Git subdirectory '{subdir}' contains an invalid path segment"
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RepoFragment {
    reference: Option<String>,
    subdir: Option<String>,
}

/// Parse the `#...` fragment shared by Git sources: either `ref`, `ref:subdir`
/// or `:subdir` (an empty ref means the repository default branch).
fn parse_repo_fragment(fragment: &str) -> Result<RepoFragment, String> {
    match fragment.split_once(':') {
        Some((reference, subdir)) => {
            let reference = if reference.is_empty() {
                None
            } else {
                if !is_safe_git_ref(reference) {
                    return Err("Git source refs contain unsafe characters".to_string());
                }
                Some(reference.to_string())
            };
            validate_git_subdir(subdir)?;
            Ok(RepoFragment {
                reference,
                subdir: Some(subdir.to_string()),
            })
        }
        None => {
            if !is_safe_git_ref(fragment) {
                return Err("Git source refs contain unsafe characters".to_string());
            }
            Ok(RepoFragment {
                reference: Some(fragment.to_string()),
                subdir: None,
            })
        }
    }
}

fn split_git_fragment(spec: &str) -> (&str, Option<&str>) {
    match spec.split_once('#') {
        Some((head, fragment)) => (head, Some(fragment)),
        None => (spec, None),
    }
}

/// Parse the `owner/repo[#ref|#ref:subdir|#:subdir]` tail shared by
/// `github:`, `gitlab:` and `bitbucket:` specs.
fn parse_git_repo_spec(rest: &str) -> Result<(String, String, Option<RepoFragment>), String> {
    if contains_unsafe_source_chars(rest) {
        return Err("Git sources contain unsafe characters".to_string());
    }
    let (path, fragment) = split_git_fragment(rest);
    let parsed_fragment = fragment.map(parse_repo_fragment).transpose()?;
    let path = path.trim_end_matches('/');
    let (owner, repo) = path
        .split_once('/')
        .ok_or_else(|| "Git sources must be owner/repo".to_string())?;
    if !is_valid_git_repo_part(owner, true) || !is_valid_git_repo_part(repo, false) {
        return Err("Git sources must be owner/repo".to_string());
    }
    Ok((owner.to_string(), repo.to_string(), parsed_fragment))
}

fn parse_hosted_git_shorthand(
    spec: &str,
    host: &str,
    rest: &str,
) -> Result<PluginSource, String> {
    let (owner, repo, fragment) = parse_git_repo_spec(rest)?;
    if let Some(subdir) = fragment.as_ref().and_then(|fragment| fragment.subdir.clone()) {
        return Ok(PluginSource::GitSubdir {
            spec: spec.to_string(),
            clone_url: format!("https://{host}/{owner}/{repo}.git"),
            reference: fragment.and_then(|fragment| fragment.reference),
            subdir,
        });
    }
    Ok(PluginSource::Git {
        spec: spec.to_string(),
    })
}

fn is_valid_git_repo_part(value: &str, require_leading_alnum: bool) -> bool {
    if value.is_empty() || value == "." || value == ".." {
        return false;
    }
    if require_leading_alnum
        && !value.starts_with(|character: char| character.is_ascii_alphanumeric())
    {
        return false;
    }
    value
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
}

/// GitHub's `owner/repo[#ref|#ref:subdir|#:subdir]` shorthand. A scoped npm
/// name (`@scope/pkg`), paths, drive-rooted values and anything with unsafe
/// characters are not shorthand.
fn parse_github_shorthand(
    spec: &str,
) -> Result<(String, String, Option<RepoFragment>), String> {
    if spec.starts_with('@')
        || spec.starts_with('.')
        || spec.starts_with('/')
        || spec.starts_with('\\')
        || is_drive_path(spec)
    {
        return Err("not a GitHub shorthand".to_string());
    }
    let (path, fragment) = split_git_fragment(spec);
    if path.contains(':') {
        return Err("not a GitHub shorthand".to_string());
    }
    let parsed_fragment = fragment.map(parse_repo_fragment).transpose()?;
    if contains_unsafe_source_chars(path) {
        return Err("git shorthand contains unsafe characters".to_string());
    }
    let mut parts = path.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err("not a GitHub shorthand".to_string());
    };
    if !is_valid_git_repo_part(owner, true) || !is_valid_git_repo_part(repo, false) {
        return Err("not a GitHub shorthand".to_string());
    }
    Ok((owner.to_string(), repo.to_string(), parsed_fragment))
}

fn git_url_authority(raw_url: &str) -> &str {
    let after_scheme = raw_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(raw_url);
    after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme)
}

fn raw_git_url_path(raw_url: &str) -> Option<&str> {
    let after_scheme = raw_url.split_once("://").map(|(_, rest)| rest)?;
    let slash = after_scheme.find('/')?;
    let path = &after_scheme[slash..];
    Some(path.split(['?', '#']).next().unwrap_or(path))
}

/// Validate a Git remote URL with `url::Url` so host:port addresses parse
/// correctly. Rejects query strings, empty hosts/paths, `.`/`..` segments and
/// embedded credentials: HTTP(S) URLs never carry userinfo (use git's
/// credential helper or an SSH key), SSH URLs may carry `git@` but no password.
fn validate_git_clone_url(raw_url: &str) -> Result<url::Url, String> {
    if raw_url.contains("file://") {
        return Err("Git URLs must name a repository host".to_string());
    }
    let raw_path = raw_git_url_path(raw_url)
        .ok_or_else(|| "Git URLs must include a repository path".to_string())?;
    let trimmed_path = raw_path.trim_matches('/');
    if trimmed_path.is_empty()
        || trimmed_path
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err("Git URLs must include a repository path".to_string());
    }
    let url = url::Url::parse(raw_url).map_err(|error| {
        format!(
            "Invalid Git URL '{}': {error}",
            dist::redact_url_userinfo(raw_url)
        )
    })?;
    let scheme = url.scheme().to_ascii_lowercase();
    if url
        .host_str()
        .map(str::trim)
        .unwrap_or_default()
        .is_empty()
    {
        return Err("Git URLs must include a repository host".to_string());
    }
    if url.query().is_some() {
        return Err("Git URLs must not carry a query string".to_string());
    }
    let authority = git_url_authority(raw_url);
    match scheme.as_str() {
        "http" | "https" => {
            if !url.username().is_empty() || url.password().is_some() || authority.contains('@') {
                return Err(
                    "Git HTTP(S) URLs must not embed credentials; configure a system git credential helper or use an SSH key instead"
                        .to_string(),
                );
            }
        }
        "ssh" => {
            if url.password().is_some() {
                return Err(
                    "SSH Git URLs must not embed a password; use an SSH key instead".to_string(),
                );
            }
            if authority.contains('@') && url.username().is_empty() {
                return Err("SSH Git URLs have an empty user name".to_string());
            }
        }
        "git" => {
            if !url.username().is_empty() || url.password().is_some() || authority.contains('@') {
                return Err("git:// URLs must not embed credentials".to_string());
            }
        }
        other => return Err(format!("Unsupported Git URL scheme '{other}'")),
    }
    Ok(url)
}

/// Validate and classify `git+http://`, `git+https://`, `git+ssh://` and
/// `git://` specs, with or without a `#ref:subdir` fragment.
fn parse_git_url_source(spec: &str) -> Result<PluginSource, String> {
    if contains_unsafe_source_chars(spec) || spec.contains('\\') {
        return Err("Git URLs contain unsafe characters".to_string());
    }
    let (repo_part, fragment) = split_git_fragment(spec);
    let clone_url = if let Some(rest) = repo_part.strip_prefix("git+") {
        if !(rest.starts_with("http://")
            || rest.starts_with("https://")
            || rest.starts_with("ssh://"))
        {
            return Err(
                "Only git+https://, git+http://, git+ssh:// and git:// URLs are supported for git sources"
                    .to_string(),
            );
        }
        rest.to_string()
    } else if repo_part.starts_with("git://") {
        repo_part.to_string()
    } else {
        return Err(
            "Only git+https://, git+http://, git+ssh:// and git:// URLs are supported for git sources"
                .to_string(),
        );
    };
    validate_git_clone_url(&clone_url)?;
    let parsed_fragment = fragment.map(parse_repo_fragment).transpose()?;
    if let Some(parsed_fragment) = parsed_fragment {
        if let Some(subdir) = parsed_fragment.subdir {
            return Ok(PluginSource::GitSubdir {
                spec: spec.to_string(),
                clone_url,
                reference: parsed_fragment.reference,
                subdir,
            });
        }
    }
    Ok(PluginSource::Git {
        spec: spec.to_string(),
    })
}

fn parse_github_url_path(path: &str) -> Result<(String, String), String> {
    let (owner, repo) = path
        .split_once('/')
        .ok_or_else(|| "GitHub URLs must name an owner and repository".to_string())?;
    if repo.contains('/') {
        return Err("GitHub URLs must name an owner and repository".to_string());
    }
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if !is_valid_git_repo_part(owner, true) || !is_valid_git_repo_part(repo, false) {
        return Err("GitHub URLs must name an owner and repository".to_string());
    }
    Ok((owner.to_string(), repo.to_string()))
}

/// Accept hosted repository pages: GitHub URLs are normalized to
/// `github:owner/repo[#ref[:subdir]]`; GitLab and Bitbucket URLs keep their
/// form (and support `#ref:subdir`); any other host is accepted only for bare
/// HTTP(S) URLs whose path ends in `.git`, normalized to `git+http(s)://...`.
fn parse_hosted_git_url(spec: &str) -> Result<PluginSource, String> {
    if contains_unsafe_source_chars(spec) || spec.contains('\\') {
        return Err("Git URLs contain unsafe characters".to_string());
    }
    let (repo_part, fragment) = split_git_fragment(spec);
    let parsed_url = validate_git_clone_url(repo_part)?;
    let parsed_fragment = fragment.map(parse_repo_fragment).transpose()?;
    let reference = parsed_fragment
        .as_ref()
        .and_then(|fragment| fragment.reference.clone());
    let subdir = parsed_fragment
        .as_ref()
        .and_then(|fragment| fragment.subdir.clone());
    let host = parsed_url
        .host_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if matches!(host.as_str(), "github.com" | "gitlab.com" | "bitbucket.org")
        && parsed_url.port().is_some()
    {
        return Err("Hosted Git URLs must not include a port".to_string());
    }
    let raw_path = raw_git_url_path(repo_part)
        .unwrap_or_default()
        .trim_matches('/');
    let clone_without_fragment = repo_part.trim_end_matches('/').to_string();
    match host.as_str() {
        "github.com" => {
            let (owner, repo) = parse_github_url_path(raw_path)?;
            if let Some(subdir) = subdir {
                let reference_part = reference.clone().unwrap_or_default();
                return Ok(PluginSource::GitSubdir {
                    spec: format!("github:{owner}/{repo}#{reference_part}:{subdir}"),
                    clone_url: format!("https://github.com/{owner}/{repo}.git"),
                    reference,
                    subdir,
                });
            }
            let normalized = match reference {
                Some(reference) => format!("github:{owner}/{repo}#{reference}"),
                None => format!("github:{owner}/{repo}"),
            };
            Ok(PluginSource::Github {
                spec: normalized,
                owner,
                repo,
            })
        }
        "gitlab.com" | "bitbucket.org" => {
            if let Some(subdir) = subdir {
                return Ok(PluginSource::GitSubdir {
                    spec: spec.to_string(),
                    clone_url: clone_without_fragment,
                    reference,
                    subdir,
                });
            }
            Ok(PluginSource::Git {
                spec: spec.to_string(),
            })
        }
        _ => {
            if !raw_path.ends_with(".git") {
                return Err(format!(
                    "Unsupported git host '{host}'; use github.com, gitlab.com, bitbucket.org, a repository URL ending in .git, or add a git+https:// / git+http:// prefix"
                ));
            }
            let normalized = match fragment {
                Some(fragment) => format!("git+{clone_without_fragment}#{fragment}"),
                None => format!("git+{clone_without_fragment}"),
            };
            parse_git_url_source(&normalized)
        }
    }
}

fn looks_like_local_path(spec: &str) -> bool {
    spec.starts_with("file://")
        || spec.starts_with('.')
        || spec.starts_with('/')
        || spec.starts_with('\\')
        || middleware_suffix(spec).is_some()
        || hooks_suffix(spec).is_some()
        || is_drive_path(spec)
        || Path::new(spec).is_absolute()
}

fn is_drive_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

fn resolve_local_path(spec: &str) -> Result<PathBuf, String> {
    let raw = spec.strip_prefix("file://").unwrap_or(spec);
    let path = PathBuf::from(raw);
    if !path.exists() {
        return Err(format!(
            "Local plugin path '{}' does not exist",
            path.display()
        ));
    }
    fs::canonicalize(&path).map_err(|error| {
        format!(
            "Failed to resolve local plugin path '{}': {error}",
            path.display()
        )
    })
}

/// Split `@scope/name@1.2.3` into the package name and optional version. The
/// leading `@` of a scope is never a version separator.
pub(super) fn split_npm_spec(spec: &str) -> (&str, Option<&str>) {
    match spec.rfind('@') {
        Some(index) if index > 0 => (&spec[..index], Some(&spec[index + 1..])),
        _ => (spec, None),
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
struct PackageJson {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    main: String,
    #[serde(default)]
    exports: Value,
    /// npm keywords, any shape: only an array of strings names a keyword.
    #[serde(default)]
    keywords: Value,
    #[serde(default)]
    magpie: Value,
    /// Host-extension namespace. Readers live here as `aiToolbox.readers`;
    /// they are deliberately not part of the Magpie compatibility surface.
    #[serde(rename = "aiToolbox", default)]
    ai_toolbox: Option<Value>,
}

/// Everything installation and refresh need to know about one package on disk.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PackageInspection {
    pub package_name: String,
    pub version: String,
    pub description: String,
    pub display_name: String,
    pub kind: PluginKind,
    pub middleware_entry: String,
    pub has_provider_entry: bool,
    pub providers: Vec<String>,
    pub provider_risks: BTreeMap<String, ProviderRiskManifest>,
    pub local_folder_providers: Vec<String>,
    pub pages: Vec<PluginPageManifest>,
    pub actions: Vec<PluginActionManifest>,
    pub panels: Vec<PluginPanelManifest>,
    pub readers: Vec<PluginReaderManifest>,
    pub tabs: Vec<PluginTabManifest>,
    pub gateway_widgets: Vec<PluginGatewayWidgetManifest>,
    pub tray: Option<PluginTrayManifest>,
    pub tasks: Vec<PluginTaskManifest>,
    pub fs_roots: Vec<PluginDeclaredFsRoot>,
    pub net_allow_hosts: Vec<String>,
    pub permissions: Vec<String>,
    pub page_csp: PluginPageCspManifest,
    pub contributions: PluginContributions,
    pub privacy_rules: Option<PluginPrivacyRulesManifest>,
    pub options: Value,
    pub summary: BTreeMap<String, String>,
    pub icon: String,
}

impl PackageInspection {
    /// A package that only contributes UI (pages/panels/tabs/readers) or a
    /// privacy-model launcher: no provider entry, no middleware, no
    /// asynchronous gateway hooks, and no page declaring a local service, so
    /// installing it must not start Bun.
    pub fn is_page_only(&self) -> bool {
        let has_ui = !self.pages.is_empty()
            || !self.panels.is_empty()
            || !self.tabs.is_empty()
            || !self.gateway_widgets.is_empty()
            || !self.readers.is_empty()
            || !self.tasks.is_empty()
            || self.contributions.has_privacy_models
            || self.contributions.has_privacy_rules
            || self
                .tray
                .as_ref()
                .is_some_and(|tray| !tray.items.is_empty());
        !self.has_provider_entry
            && !self.contributions.has_hooks
            && self.middleware_entry.trim().is_empty()
            && has_ui
            && self.pages.iter().all(|page| page.service_port.is_none())
    }
}

/// Read a package directory (or a single `*.middleware.js` file) and decide
/// what it contributes. A directory without a readable `package.json` is an
/// error; a package that names neither a provider nor a middleware entry is
/// reported as [`PluginKind::Unknown`] so the caller can refuse it.
pub fn inspect_installed_package(path: &Path) -> Result<PackageInspection, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Failed to read plugin path '{}': {error}", path.display()))?;

    if metadata.is_file() {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("Plugin file '{}' has no usable name", path.display()))?;
        if let Some(suffix) = middleware_suffix(file_name) {
            let package_name = file_name[..file_name.len() - suffix.len()].to_string();
            return Ok(PackageInspection {
                package_name: package_name.clone(),
                display_name: package_name,
                kind: PluginKind::Middleware,
                middleware_entry: file_name.to_string(),
                options: empty_json_object(),
                ..PackageInspection::default()
            });
        }
        if let Some(suffix) = hooks_suffix(file_name) {
            // A single `.hooks.*` file is a gateway-hook plugin: the Bun host
            // imports it directly (`host.js` takes `target` as `gateway`).
            // `middleware_entry` stays empty so the rquickjs engine never
            // tries to load it.
            let package_name = file_name[..file_name.len() - suffix.len()].to_string();
            return Ok(PackageInspection {
                package_name: package_name.clone(),
                display_name: package_name,
                kind: PluginKind::Middleware,
                contributions: PluginContributions {
                    has_hooks: true,
                    hooks_entry: file_name.to_string(),
                    ..PluginContributions::default()
                },
                options: empty_json_object(),
                ..PackageInspection::default()
            });
        }
        if let Some(suffix) = agent_suffix(file_name) {
            // A single `.agent.*` file is a complete CLI agent package: no
            // provider entry and no Bun involvement.
            let package_name = file_name[..file_name.len() - suffix.len()].to_string();
            return Ok(PackageInspection {
                package_name: package_name.clone(),
                display_name: package_name,
                kind: PluginKind::Agent,
                contributions: PluginContributions {
                    has_agent: true,
                    ..PluginContributions::default()
                },
                options: empty_json_object(),
                ..PackageInspection::default()
            });
        }
        return Err(format!(
            "Single-file plugins must be a middleware entry ({}), a hooks entry ({}) or an agent entry ({}): {}",
            MIDDLEWARE_FILE_SUFFIXES.join(", "),
            HOOKS_FILE_SUFFIXES.join(", "),
            AGENT_FILE_SUFFIXES.join(", "),
            path.display()
        ));
    }

    let package_json_path = path.join("package.json");
    let bytes = fs::read(&package_json_path)
        .map_err(|error| format!("Failed to read '{}': {error}", package_json_path.display()))?;
    let package: PackageJson = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid package.json at '{}': {error}",
            package_json_path.display()
        )
    })?;

    let magpie = package.magpie;
    let declared_providers = parse_declared_providers(&magpie);
    let middleware_marker = magpie_entry(&magpie, "middleware");
    let gateway_marker = magpie_entry(&magpie, "gateway");
    let middleware_file = find_middleware_file(path);
    let has_middleware =
        middleware_marker.is_some() || gateway_marker.is_some() || middleware_file.is_some();
    let has_provider_entry = provider_entry_present(&package.main, &package.exports);
    // Magpie only attaches a page service when the package has a host part:
    // a page-only package must never expose an arbitrary local port.
    let pages = parse_pages(path, &magpie, has_provider_entry)?;
    // Actions open the plugin's page, so a package with no page has none.
    let actions = parse_actions(&magpie, !pages.is_empty());
    let panels = parse_panels(path, &magpie);
    let (readers, reader_errors) = parse_readers(path, package.ai_toolbox.as_ref());
    for error in &reader_errors {
        log::warn!(
            "Skipping a reader declaration in plugin '{}': {error}",
            path.display()
        );
    }
    let (tabs, tab_errors) = parse_tabs(path, package.ai_toolbox.as_ref());
    for error in &tab_errors {
        log::warn!(
            "Skipping a tab declaration in plugin '{}': {error}",
            path.display()
        );
    }
    let (gateway_widgets, gateway_widget_errors) =
        parse_gateway_widgets(path, package.ai_toolbox.as_ref());
    for error in &gateway_widget_errors {
        log::warn!(
            "Skipping a gateway widget declaration in plugin '{}': {error}",
            path.display()
        );
    }
    let (tray, tray_errors) = parse_tray(package.ai_toolbox.as_ref());
    for error in &tray_errors {
        log::warn!(
            "Skipping the tray menu in plugin '{}': {error}",
            path.display()
        );
    }
    let (tasks, task_errors) = parse_tasks(path, package.ai_toolbox.as_ref());
    for error in &task_errors {
        log::warn!(
            "Skipping a task declaration in plugin '{}': {error}",
            path.display()
        );
    }
    let has_tray = tray.as_ref().is_some_and(|tray| !tray.items.is_empty());
    let (fs_roots, fs_root_errors) = parse_fs_roots(package.ai_toolbox.as_ref());
    for error in &fs_root_errors {
        log::warn!(
            "Skipping an fsRoots declaration in plugin '{}': {error}",
            path.display()
        );
    }
    let net_allow_hosts = parse_net_allow_hosts(package.ai_toolbox.as_ref());
    let page_csp = parse_page_csp(package.ai_toolbox.as_ref());
    // Both permission namespaces grant the same host capabilities; Magpie's
    // spelling stays first so its declaration order is preserved.
    let mut permissions = magpie_string_array(&magpie, "permissions");
    if let Some(ai_permissions) = package
        .ai_toolbox
        .as_ref()
        .and_then(|value| value.get("permissions"))
        .and_then(Value::as_array)
    {
        permissions.extend(
            ai_permissions
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
        );
    }
    let permissions = dedupe_strings(permissions);
    let (contributions, privacy_rules) = package_contributions(
        &magpie,
        path,
        !readers.is_empty(),
        !tabs.is_empty(),
        !gateway_widgets.is_empty(),
        has_tray,
        !tasks.is_empty(),
    );
    let has_hooks = contributions.has_hooks;

    // Classification follows Magpie's `npmkind.go` order:
    //   1. `magpie.agent` wins even when the package also has `main`/`exports`;
    //      that module is what keeps the agent working and stays flagged as
    //      `has_provider_entry` so the Bun host still loads it.
    //   2. Tabs, readers, tray, tasks and gateway widgets stay host extensions.
    //   3. `magpie.page(s)` is a Page when the package has no host entry, or
    //      says `magpie-page` in its keywords (Magpie `SaysPage`); a provider
    //      with a settings page beside it and no keyword stays a provider.
    //   4. Privacy launchers, gateway hooks and middleware alone are host
    //      extensions/middleware; a host entry plus hooks/middleware is Both.
    //   5. Everything else with a host entry is a provider.
    let has_ui_extension = !tabs.is_empty()
        || !gateway_widgets.is_empty()
        || !readers.is_empty()
        || has_tray
        || !tasks.is_empty();
    let has_privacy_launcher =
        contributions.has_privacy_models || contributions.has_privacy_rules;
    let says_page = !pages.is_empty()
        && (!has_provider_entry || keyword_present(&package.keywords, "magpie-page"));
    let kind = if contributions.has_agent {
        PluginKind::Agent
    } else if !has_provider_entry && (has_middleware || has_hooks) {
        // Hooks/middleware without a host entry: the rquickjs engine ignores a
        // hooks-only package because `middleware_entry` stays empty, and the
        // Bun host picks it up by capability.
        PluginKind::Middleware
    } else if !has_provider_entry && has_ui_extension {
        // A package that also declares a Magpie page or panel is still an
        // Extension: the tab UI wins, and the page keeps working beside it.
        PluginKind::Extension
    } else if says_page {
        PluginKind::Page
    } else if !has_provider_entry && has_privacy_launcher {
        PluginKind::Extension
    } else if has_provider_entry && (has_middleware || has_hooks) {
        PluginKind::Both
    } else if has_provider_entry {
        PluginKind::Provider
    } else if !panels.is_empty() {
        PluginKind::Page
    } else {
        PluginKind::Unknown
    };

    // A package whose only declared capability was an invalid reader or tab
    // would otherwise collapse into the generic "not a plugin" error. Name
    // the problems instead so the install dialog can explain them.
    if kind == PluginKind::Unknown && !reader_errors.is_empty() {
        return Err(format!(
            "Invalid aiToolbox.readers declarations in '{}': {}",
            path.display(),
            reader_errors.join("; ")
        ));
    }
    if kind == PluginKind::Unknown && !tab_errors.is_empty() {
        return Err(format!(
            "Invalid aiToolbox.tabs declarations in '{}': {}",
            path.display(),
            tab_errors.join("; ")
        ));
    }
    if kind == PluginKind::Unknown && !gateway_widget_errors.is_empty() {
        return Err(format!(
            "Invalid aiToolbox.gatewayWidgets declarations in '{}': {}",
            path.display(),
            gateway_widget_errors.join("; ")
        ));
    }
    if kind == PluginKind::Unknown && !tray_errors.is_empty() {
        return Err(format!(
            "Invalid aiToolbox.tray declaration in '{}': {}",
            path.display(),
            tray_errors.join("; ")
        ));
    }
    if kind == PluginKind::Unknown && !task_errors.is_empty() {
        return Err(format!(
            "Invalid aiToolbox.tasks declarations in '{}': {}",
            path.display(),
            task_errors.join("; ")
        ));
    }

    let middleware_entry = [middleware_marker, gateway_marker, middleware_file]
        .into_iter()
        .flatten()
        .find(|entry| !entry.is_empty())
        .unwrap_or_default();

    let package_name = if package.name.trim().is_empty() {
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string()
    } else {
        package.name.trim().to_string()
    };
    let display_name = magpie_string(&magpie, "name")
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| package_name.clone());
    let description = package.description.trim().to_string();
    let icon = resolve_package_icon(path, &magpie, package.ai_toolbox.as_ref(), &pages, &tabs);

    Ok(PackageInspection {
        package_name,
        version: package.version.trim().to_string(),
        summary: package_summary(&magpie, &description),
        description,
        display_name,
        kind,
        middleware_entry,
        has_provider_entry,
        providers: declared_providers.providers,
        provider_risks: declared_providers.risks,
        local_folder_providers: declared_providers.local_folders,
        pages,
        actions,
        panels,
        readers,
        tabs,
        gateway_widgets,
        tray,
        tasks,
        fs_roots,
        net_allow_hosts,
        permissions,
        page_csp,
        contributions,
        privacy_rules,
        options: magpie
            .get("options")
            .filter(|options| options.is_object())
            .cloned()
            .unwrap_or_else(empty_json_object),
        icon,
    })
}

/// The icon the plugin list should show for this package.
///
/// `aiToolbox.icon` wins over `magpie.icon`. A remote `http(s)` icon or an
/// existing `data:image/` URL is kept as declared; a package-relative image
/// path is turned into a `data:` URL so the list never has to reach the disk
/// (or the network) itself. Any other string, such as a brand name like
/// `deepseek`, is returned unchanged. When no top-level icon is declared, the
/// first tab icon, then the first page icon, stands in. Every conversion
/// failure falls back silently: a bad icon must never fail an installation.
fn resolve_package_icon(
    root: &Path,
    magpie: &Value,
    ai_toolbox: Option<&Value>,
    pages: &[PluginPageManifest],
    tabs: &[PluginTabManifest],
) -> String {
    let declared = ai_toolbox
        .and_then(|value| value.get("icon"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| magpie_string(magpie, "icon"));

    if let Some(icon) = declared {
        return resolve_declared_icon(root, &icon);
    }

    tabs.iter()
        .filter_map(|tab| tab.icon_file.as_deref())
        .chain(pages.iter().filter_map(|page| page.icon_file.as_deref()))
        .find_map(|icon_file| super::page_bridge::read_icon_data_url(root, icon_file))
        .unwrap_or_default()
}

/// Keep remote and `data:` icons, embed package-relative images, and pass
/// everything else through untouched.
fn resolve_declared_icon(root: &Path, icon: &str) -> String {
    let icon = icon.trim();
    let lower = icon.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:image/")
    {
        return icon.to_string();
    }
    if is_image_file_name(&lower) {
        if let Some(data_url) = super::page_bridge::read_icon_data_url(root, icon) {
            return data_url;
        }
    }
    icon.to_string()
}

fn is_image_file_name(value: &str) -> bool {
    [".png", ".svg", ".jpg", ".jpeg", ".webp", ".ico"]
        .iter()
        .any(|extension| value.ends_with(extension))
}

fn provider_entry_present(main: &str, exports: &Value) -> bool {
    if !main.trim().is_empty() {
        return true;
    }
    match exports {
        Value::Null => false,
        Value::String(value) => !value.trim().is_empty() && value != "null",
        _ => true,
    }
}

/// A `magpie.<key>` marker. A string is the entry file, an object may name one
/// in `entry` / `path`, and `true` only marks the package (the file scan finds
/// the entry).
fn magpie_entry(magpie: &Value, key: &str) -> Option<String> {
    match magpie.get(key) {
        Some(Value::String(value)) if !value.trim().is_empty() => Some(value.trim().to_string()),
        Some(Value::Object(object)) => object
            .get("entry")
            .or_else(|| object.get("path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| Some(String::new())),
        Some(Value::Bool(true)) => Some(String::new()),
        _ => None,
    }
}

fn find_middleware_file(dir: &Path) -> Option<String> {
    find_file_with_suffix(dir, middleware_suffix)
}

fn find_hooks_file(dir: &Path) -> Option<String> {
    find_file_with_suffix(dir, hooks_suffix)
}

fn find_file_with_suffix(
    dir: &Path,
    suffix_of: fn(&str) -> Option<&'static str>,
) -> Option<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
        })
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| suffix_of(name).is_some())
        .collect();
    names.sort();
    names.into_iter().next()
}

/// Resolve every capability a package declares, plus the ones this build does
/// not consume yet. The order of `unsupported_features` is fixed so the
/// frontend can render it without sorting.
fn package_contributions(
    magpie: &Value,
    dir: &Path,
    has_readers: bool,
    has_tabs: bool,
    has_gateway_widgets: bool,
    has_tray: bool,
    has_tasks: bool,
) -> (PluginContributions, Option<PluginPrivacyRulesManifest>) {
    let hooks_marker = magpie_entry(magpie, "hooks");
    let hooks_entry = hooks_marker
        .clone()
        .filter(|entry| !entry.is_empty())
        .or_else(|| find_hooks_file(dir))
        .unwrap_or_default();
    let has_hooks = hooks_marker.is_some() || !hooks_entry.is_empty();

    let has_panels = non_empty_array(magpie.get("panels"));
    let has_actions = non_empty_array(magpie.get("actions"));
    let has_replaces = page_replaces_declared(magpie);
    let has_agent = agent_declared(magpie.get("agent"));
    // A package that declares a valid rule pack is a rule pack, not a model:
    // Magpie does not list it in the model picker even when it also carries a
    // `privacyModels` block.
    let privacy_rules = privacy_rules_manifest(magpie.get("privacyRules"));
    let has_privacy_rules = privacy_rules.is_some();
    let privacy_models = if has_privacy_rules {
        None
    } else {
        privacy_models_launcher(magpie.get("privacyModels"))
    };
    let has_privacy_models = privacy_models.is_some();
    let privacy_models_declared = privacy_models_is_declared(magpie.get("privacyModels"));
    let privacy_rules_declared = privacy_rules_is_declared(magpie.get("privacyRules"));

    // `hooks`, `panels`, `actions`, a legal `privacyModels` launcher and a
    // legal `privacyRules` pack are consumed by this build. Only capabilities
    // still not wired into the host, or a privacy declaration that did not
    // parse into a usable launcher, stay in this list in a fixed order the
    // frontend can render without sorting.
    let mut unsupported_features = Vec::new();
    if has_replaces {
        unsupported_features.push("replaces".to_string());
    }
    if privacy_models_declared && !has_privacy_models && !has_privacy_rules {
        unsupported_features.push("privacyModels".to_string());
    }
    if privacy_rules_declared && !has_privacy_rules {
        unsupported_features.push("privacyRules".to_string());
    }

    (
        PluginContributions {
            has_hooks,
            hooks_entry,
            has_panels,
            has_actions,
            has_replaces,
            has_agent,
            has_readers,
            has_tabs,
            has_gateway_widgets,
            has_tray,
            has_tasks,
            has_privacy_models,
            privacy_models,
            has_privacy_rules,
            unsupported_features,
        },
        privacy_rules,
    )
}

/// A rule pack declared in `magpie.privacyRules`. The command must be a
/// relative file path inside the plugin folder without shell metacharacters;
/// categories need unique ids and placeholder-kind labels.
fn privacy_rules_manifest(value: Option<&Value>) -> Option<PluginPrivacyRulesManifest> {
    let value = value?;
    if !value.is_object() {
        return None;
    }
    let mut manifest: PluginPrivacyRulesManifest = serde_json::from_value(value.clone()).ok()?;
    let command = manifest.command.trim();
    if !is_safe_rule_pack_command(command) {
        return None;
    }
    manifest.command = command.to_string();
    if manifest.categories.is_empty() {
        return None;
    }
    let mut seen_ids = HashSet::new();
    let mut seen_labels = HashSet::new();
    let mut categories = Vec::with_capacity(manifest.categories.len());
    for raw in manifest.categories {
        let id = raw.id.trim();
        if !is_valid_privacy_category_id(id) || !seen_ids.insert(id.to_string()) {
            return None;
        }
        let label = raw.label.trim();
        if !is_valid_privacy_rule_label(label) || !seen_labels.insert(label.to_string()) {
            return None;
        }
        let name = if raw.name.pick("en").is_empty() {
            PluginLocalizedText::from_text(label)
        } else {
            raw.name
        };
        categories.push(PluginPrivacyRuleCategory {
            id: id.to_string(),
            name,
            summary: raw.summary,
            label: label.to_string(),
            on: raw.on,
        });
    }
    manifest.categories = categories;
    Some(manifest)
}

fn privacy_rules_is_declared(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(object)) => !object.is_empty(),
        _ => false,
    }
}

fn is_valid_privacy_category_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-'
    })
}

fn is_valid_privacy_rule_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    if bytes.is_empty() || bytes.len() > 24 || !bytes[0].is_ascii_uppercase() {
        return false;
    }
    bytes
        .iter()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
}

/// Rule-pack commands are spawned without a shell and must stay inside the
/// plugin folder: relative path only, no `..`, no drive/UNC root, no shell
/// metacharacters or whitespace.
fn is_safe_rule_pack_command(command: &str) -> bool {
    if command.is_empty() || command.len() > 512 {
        return false;
    }
    if command.starts_with('/') || command.starts_with('\\') || is_drive_path(command) {
        return false;
    }
    if command.contains(':') {
        return false;
    }
    if command.chars().any(|character| {
        character.is_control()
            || character.is_whitespace()
            || matches!(
                character,
                ';' | '&' | '|' | '$' | '`' | '>' | '<' | '(' | ')' | '{' | '}' | '[' | ']'
                    | '*' | '?' | '!' | '\'' | '"' | '~' | '^' | '%' | '#'
            )
    }) {
        return false;
    }
    !command
        .split(['/', '\\'])
        .any(|part| part.is_empty() || part == "..")
}

fn keyword_present(keywords: &Value, wanted: &str) -> bool {
    keywords.as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item.as_str()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case(wanted))
        })
    })
}

/// A declaration as opposed to a usable launcher: non-empty arrays are the
/// legacy shape and non-empty objects are the current shape. A declaration
/// that does not parse into a launcher keeps the `privacyModels` unsupported
/// hint so the package is not silently ignored.
fn privacy_models_is_declared(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(object)) => !object.is_empty(),
        _ => false,
    }
}

/// Only `{ "command": <non-empty string>, "args"?: [<string>...] }` is a
/// launcher. Any other shape is ignored without rejecting the whole package.
fn privacy_models_launcher(value: Option<&Value>) -> Option<PluginPrivacyModelsLauncher> {
    let Value::Object(object) = value? else {
        return None;
    };
    let command = object.get("command")?.as_str()?.trim();
    if command.is_empty() {
        return None;
    }
    let args = match object.get("args") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?,
        Some(_) => return None,
    };
    Some(PluginPrivacyModelsLauncher {
        command: command.to_string(),
        args,
    })
}

fn non_empty_array(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

/// `magpie.page.replaces` (or any `magpie.pages[].replaces`) names a built-in
/// page this package replaces.
fn page_replaces_declared(magpie: &Value) -> bool {
    fn declared(page: &Value) -> bool {
        page.get("replaces")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|replaces| !replaces.is_empty())
    }
    magpie
        .get("page")
        .filter(|page| page.is_object())
        .is_some_and(declared)
        || magpie
            .get("pages")
            .and_then(Value::as_array)
            .is_some_and(|pages| pages.iter().any(declared))
}

/// `magpie.agent` is a string, an object or `true` when the package declares
/// an agent. Empty values are not a declaration.
fn agent_declared(agent: Option<&Value>) -> bool {
    match agent {
        Some(Value::String(name)) => !name.trim().is_empty(),
        Some(Value::Object(fields)) => !fields.is_empty(),
        Some(Value::Bool(declared)) => *declared,
        _ => false,
    }
}

fn magpie_string(magpie: &Value, key: &str) -> Option<String> {
    magpie
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn magpie_string_array(magpie: &Value, key: &str) -> Vec<String> {
    magpie
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

fn dedupe_strings(values: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|value| seen.insert(value.clone()))
        .collect()
}

/// `magpie.providers`, in either of the two shapes Magpie accepts: a plain
/// string array of provider ids, or an object keyed by provider id whose
/// values may also declare `risk` and `localFolder`.
#[derive(Default)]
struct DeclaredProviders {
    providers: Vec<String>,
    risks: BTreeMap<String, ProviderRiskManifest>,
    local_folders: Vec<String>,
}

fn parse_declared_providers(magpie: &Value) -> DeclaredProviders {
    match magpie.get("providers") {
        Some(Value::Array(entries)) => DeclaredProviders {
            providers: entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect(),
            ..DeclaredProviders::default()
        },
        Some(Value::Object(entries)) => {
            let mut providers = Vec::new();
            let mut risks = BTreeMap::new();
            let mut local_folders = Vec::new();
            for (raw_id, raw_manifest) in entries {
                let id = raw_id.trim();
                if id.is_empty() {
                    continue;
                }
                providers.push(id.to_string());
                if let Some(risk) = raw_manifest
                    .get("risk")
                    .and_then(provider_risk_manifest)
                {
                    risks.insert(id.to_string(), risk);
                }
                if raw_manifest.get("localFolder") == Some(&Value::Bool(true))
                    && !local_folders.iter().any(|existing| existing == id)
                {
                    local_folders.push(id.to_string());
                }
            }
            DeclaredProviders {
                providers: dedupe_strings(providers),
                risks,
                local_folders,
            }
        }
        _ => DeclaredProviders::default(),
    }
}

/// Longest note a `magpie.providers.<id>.risk` string may carry, matching
/// Magpie's `RiskNoteMax`.
const PROVIDER_RISK_NOTE_MAX: usize = 300;

/// `magpie.providers.<id>.risk`, as Magpie's `risk.go` reads it: `true` says
/// the vendor may suspend or ban accounts in the tool's own words
/// (`note: None`); a non-empty string is the author's one-line note, its
/// whitespace runs collapsed and its characters capped at 300 with an
/// ellipsis. A note with control or format characters (a bidi override would
/// make it read as other text) still warns, without the note. `false`, empty
/// strings and other types declare nothing.
fn provider_risk_manifest(risk: &Value) -> Option<ProviderRiskManifest> {
    match risk {
        Value::Bool(true) => Some(ProviderRiskManifest { note: None }),
        Value::String(text) => {
            let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if collapsed.is_empty() {
                return None;
            }
            if collapsed
                .chars()
                .any(|character| character.is_control() || is_unicode_format_char(character))
            {
                return Some(ProviderRiskManifest { note: None });
            }
            let chars: Vec<char> = collapsed.chars().collect();
            let note = if chars.len() > PROVIDER_RISK_NOTE_MAX {
                let cut: String = chars[..PROVIDER_RISK_NOTE_MAX - 1].iter().collect();
                format!("{}…", cut.trim_end())
            } else {
                collapsed
            };
            Some(ProviderRiskManifest { note: Some(note) })
        }
        _ => None,
    }
}

/// Unicode general category `Cf` (format characters), matching Magpie's
/// `unicode.Is(unicode.Cf, r)` check.
fn is_unicode_format_char(character: char) -> bool {
    matches!(
        character as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x13455
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

fn magpie_summary(magpie: &Value) -> BTreeMap<String, String> {
    magpie
        .get("summary")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(language, value)| {
            value
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| (language.clone(), value.to_string()))
        })
        .collect()
}

/// `magpie.summary`, falling back to the package description under `en`.
///
/// Standard OpenCode / Magpie provider packages (for example the
/// `@magpie-community/*` set) ship no `magpie` block at all. Without this
/// fallback their installed card has no second line to render.
fn package_summary(magpie: &Value, description: &str) -> BTreeMap<String, String> {
    let summary = magpie_summary(magpie);
    if summary.is_empty() && !description.is_empty() {
        return BTreeMap::from([("en".to_string(), description.to_string())]);
    }
    summary
}

/// Every page a package declares.
///
/// `magpie.pages` wins over `magpie.page` when both are present, matching
/// Magpie. A declaration that names an unsafe or missing entry is an error:
/// a package must never make the page server serve files it does not own.
fn parse_pages(
    root: &Path,
    magpie: &Value,
    has_provider_entry: bool,
) -> Result<Vec<PluginPageManifest>, String> {
    let mut pages = Vec::new();
    let mut used_ids = HashSet::new();

    if let Some(Value::Array(entries)) = magpie.get("pages") {
        if !entries.is_empty() {
            for (index, entry) in entries.iter().enumerate() {
                let Some(mut page) = parse_page(root, entry, index, has_provider_entry)? else {
                    continue;
                };
                if page.id.trim().is_empty() {
                    page.id = slug_for_page(&page.title, &page.entry_file);
                }
                page.id = unique_page_id(&page.id, &mut used_ids);
                pages.push(page);
            }
            return Ok(pages);
        }
    }

    if let Some(page @ Value::Object(_)) = magpie.get("page") {
        let Some(mut page) = parse_page(root, page, 0, has_provider_entry)? else {
            return Ok(pages);
        };
        if page.id.trim().is_empty() {
            page.id = "default".to_string();
        }
        page.id = unique_page_id(&page.id, &mut used_ids);
        pages.push(page);
    }

    Ok(pages)
}

/// One `magpie.page` object or one entry of `magpie.pages`.
fn parse_page(
    root: &Path,
    raw: &Value,
    index: usize,
    has_provider_entry: bool,
) -> Result<Option<PluginPageManifest>, String> {
    let Some(object) = raw.as_object() else {
        // A non-object among `magpie.pages` is not a page, not a broken package.
        return Ok(None);
    };

    let entry_file = object
        .get("file")
        .or_else(|| object.get("entry"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("plugin page #{} does not name its HTML file", index + 1))?;
    let entry_file = normalize_relative_path(entry_file);
    resolve_page_entry(root, &entry_file)
        .map_err(|error| format!("plugin page '{}': {error}", entry_file))?;

    // A missing or otherwise unresolvable page icon must never block the whole
    // page (or the package installation): Magpie serves the page without an
    // icon in that case. Traversal attempts are refused just as strictly, but
    // also simply leave the icon unset.
    let icon_file = object
        .get("icon")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(normalize_relative_path)
        .and_then(
            |icon| match resolve_page_icon_file(root, &entry_file, &icon) {
                Ok(icon) => Some(icon),
                Err(error) => {
                    log::warn!(
                        "Skipping the icon '{icon}' of plugin page '{}' in '{}': {error}",
                        entry_file,
                        root.display()
                    );
                    None
                }
            },
        );

    let title = object
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    // An entry of `magpie.pages` without an id gets a slug of its title; the
    // caller turns an empty id into `default` for a single `magpie.page`.
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(sanitize_page_id)
        .unwrap_or_default();

    let (service_port, service_option) = if has_provider_entry {
        parse_page_service(object.get("service"))
    } else {
        (None, None)
    };

    Ok(Some(PluginPageManifest {
        id,
        title,
        titles: page_titles(object.get("titles")),
        entry_file,
        icon_file,
        keep_alive: object
            .get("keepAlive")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        service_port,
        service_option,
    }))
}

/// Every action a package declares (`magpie.actions`).
///
/// Actions open the plugin's page, so a package without a page has none.
/// An invalid or repeated id, or an unknown menu, is skipped exactly as
/// Magpie's `Window` skips it; at most [`MAX_ACTIONS`] entries survive.
fn parse_actions(magpie: &Value, has_page: bool) -> Vec<PluginActionManifest> {
    if !has_page {
        return Vec::new();
    }
    let Some(entries) = magpie.get("actions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut actions = Vec::new();
    let mut used_ids = HashSet::new();
    for entry in entries {
        if actions.len() >= MAX_ACTIONS {
            break;
        }
        let Some(object) = entry.as_object() else {
            continue;
        };
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !is_valid_action_id(id) || !used_ids.insert(id.to_string()) {
            continue;
        }
        let menu = object
            .get("menu")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !ACTION_MENUS.contains(&menu) {
            continue;
        }
        actions.push(PluginActionManifest {
            id: id.to_string(),
            menu: menu.to_string(),
            title: trimmed_string(object.get("title")),
            titles: page_titles(object.get("titles")),
        });
    }
    actions
}

/// An action id: lower-case letters, digits and dashes, starting with a
/// letter or digit, at most 40 characters (Magpie's `actionID`).
fn is_valid_action_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 40 {
        return false;
    }
    bytes
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && bytes[0].is_ascii_alphanumeric()
}

/// Every panel a package declares (`magpie.panels`).
///
/// A panel in a slot the host does not have, or whose file is not an
/// existing HTML file inside the package, is left out (Magpie's `Window`
/// does the same). At most [`MAX_PANELS`] entries survive; each gets an id,
/// either the declared one (sanitized) or `<slot>-<position>`.
fn parse_panels(root: &Path, magpie: &Value) -> Vec<PluginPanelManifest> {
    let Some(entries) = magpie.get("panels").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut panels = Vec::new();
    let mut used_ids = HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        if panels.len() >= MAX_PANELS {
            break;
        }
        let Some(object) = entry.as_object() else {
            continue;
        };
        let slot = object
            .get("slot")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !PANEL_SLOTS.contains(&slot) {
            continue;
        }
        let Some(file) = object
            .get("file")
            .or_else(|| object.get("entry"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let entry_file = normalize_relative_path(file);
        // Defence in depth: a panel must never make the page server read
        // outside the plugin folder or serve a non-HTML file.
        if resolve_page_entry(root, &entry_file).is_err() {
            continue;
        }
        let explicit_id = object
            .get("id")
            .and_then(Value::as_str)
            .map(sanitize_page_id)
            .unwrap_or_default();
        let base = if explicit_id.is_empty() {
            format!("{slot}-{}", index + 1)
        } else {
            explicit_id
        };
        let id = unique_page_id(&base, &mut used_ids);
        panels.push(PluginPanelManifest {
            id,
            slot: slot.to_string(),
            title: trimmed_string(object.get("title")),
            titles: page_titles(object.get("titles")),
            entry_file,
        });
    }
    panels
}

/// Every read-only source reader a package declares (`aiToolbox.readers`).
///
/// A malformed entry is skipped and the reason is collected; the caller turns
/// those reasons into a named install error when the package has no other
/// capability left. At most [`MAX_READERS`] entries are considered.
fn parse_readers(
    root: &Path,
    ai_toolbox: Option<&Value>,
) -> (Vec<PluginReaderManifest>, Vec<String>) {
    let Some(readers) = ai_toolbox.and_then(|value| value.get("readers")) else {
        return (Vec::new(), Vec::new());
    };
    let Some(entries) = readers.as_array() else {
        return (
            Vec::new(),
            vec!["aiToolbox.readers must be an array".to_string()],
        );
    };

    let mut parsed = Vec::new();
    let mut errors = Vec::new();
    let mut used_ids = HashSet::new();
    for (index, entry) in entries.iter().take(MAX_READERS).enumerate() {
        match parse_reader(root, entry) {
            Ok(reader) => {
                if !used_ids.insert(reader.id.clone()) {
                    errors.push(format!(
                        "aiToolbox.readers[{}]: duplicate reader id '{}'",
                        index, reader.id
                    ));
                    continue;
                }
                parsed.push(reader);
            }
            Err(error) => errors.push(format!("aiToolbox.readers[{index}]: {error}")),
        }
    }
    (parsed, errors)
}

fn parse_reader(root: &Path, raw: &Value) -> Result<PluginReaderManifest, String> {
    let object = raw
        .as_object()
        .ok_or_else(|| "the entry must be an object".to_string())?;

    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !is_valid_reader_id(id) {
        return Err(format!(
            "invalid reader id '{id}' (expected ^[a-z0-9][a-z0-9-]{{0,39}}$)"
        ));
    }

    let protocol_version = object
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    if protocol_version != u64::from(super::reader::PROTOCOL_VERSION) {
        return Err(format!(
            "reader '{id}' declares protocolVersion {protocol_version}; only {} is supported",
            super::reader::PROTOCOL_VERSION
        ));
    }
    let protocol_version = protocol_version as u32;

    let runtime = object
        .get("runtime")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !READER_RUNTIMES.contains(&runtime) {
        return Err(format!(
            "reader '{id}' declares unsupported runtime '{runtime}' (expected one of {})",
            READER_RUNTIMES.join(", ")
        ));
    }

    let entry = object
        .get("entry")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("reader '{id}' does not name its entry file"))?;
    let entry = normalize_reader_entry(entry);
    resolve_reader_entry(root, &entry)
        .map_err(|error| format!("reader '{id}' entry '{entry}': {error}"))?;

    let mut capabilities = Vec::new();
    for capability in object
        .get("capabilities")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("reader '{id}' must declare a capabilities array"))?
    {
        let capability = capability
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("reader '{id}' declares a non-string capability"))?;
        if !READER_CAPABILITIES.contains(&capability) {
            return Err(format!(
                "reader '{id}' declares unsupported capability '{capability}'"
            ));
        }
        if !capabilities.iter().any(|existing| existing == capability) {
            capabilities.push(capability.to_string());
        }
    }
    if capabilities.is_empty() {
        return Err(format!(
            "reader '{id}' must declare at least one capability"
        ));
    }

    let mut supports = Vec::new();
    for support in object
        .get("supports")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("reader '{id}' must declare a supports array"))?
    {
        let support = support
            .as_object()
            .ok_or_else(|| format!("reader '{id}' has a non-object supports entry"))?;
        let source_kind = support
            .get("sourceKind")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !is_valid_reader_source_kind(source_kind) {
            return Err(format!(
                "reader '{id}' declares invalid sourceKind '{source_kind}' (expected ^[a-z0-9][a-z0-9_-]{{0,39}}$)"
            ));
        }
        let mut tools = Vec::new();
        match support.get("tools") {
            None => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let tool = item
                        .as_str()
                        .ok_or_else(|| format!("reader '{id}' has a non-string tools entry"))?
                        .trim()
                        .to_ascii_lowercase();
                    if tool.is_empty() {
                        continue;
                    }
                    if !tools.iter().any(|existing| existing == &tool) {
                        tools.push(tool);
                    }
                }
            }
            Some(_) => {
                return Err(format!(
                    "reader '{id}' tools for sourceKind '{source_kind}' must be an array"
                ))
            }
        }
        supports.push(PluginReaderSupport {
            source_kind: source_kind.to_string(),
            tools,
        });
    }
    if supports.is_empty() {
        return Err(format!(
            "reader '{id}' must declare at least one source kind"
        ));
    }

    Ok(PluginReaderManifest {
        id: id.to_string(),
        protocol_version,
        runtime: runtime.to_string(),
        entry,
        capabilities,
        supports,
    })
}

fn is_valid_reader_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 40
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && bytes[0].is_ascii_alphanumeric()
}

fn is_valid_reader_source_kind(kind: &str) -> bool {
    let bytes = kind.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 40
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(*byte, b'_' | b'-')
        })
        && bytes[0].is_ascii_alphanumeric()
}

fn normalize_reader_entry(value: &str) -> String {
    let mut trimmed = value.trim();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    trimmed.to_string()
}

/// Every custom top-bar tab a package declares (`aiToolbox.tabs`).
///
/// A malformed entry is skipped and the reason is collected; like readers, the
/// caller turns those reasons into a named install error when the package has
/// no other capability left.
fn parse_tabs(root: &Path, ai_toolbox: Option<&Value>) -> (Vec<PluginTabManifest>, Vec<String>) {
    let Some(tabs) = ai_toolbox.and_then(|value| value.get("tabs")) else {
        return (Vec::new(), Vec::new());
    };
    let Some(entries) = tabs.as_array() else {
        return (
            Vec::new(),
            vec!["aiToolbox.tabs must be an array".to_string()],
        );
    };

    let mut parsed = Vec::new();
    let mut errors = Vec::new();
    let mut used_ids = HashSet::new();
    for (index, entry) in entries.iter().take(MAX_TABS).enumerate() {
        match parse_tab(root, entry) {
            Ok(tab) => {
                if !used_ids.insert(tab.id.clone()) {
                    errors.push(format!(
                        "aiToolbox.tabs[{}]: duplicate tab id '{}'",
                        index, tab.id
                    ));
                    continue;
                }
                parsed.push(tab);
            }
            Err(error) => errors.push(format!("aiToolbox.tabs[{index}]: {error}")),
        }
    }
    (parsed, errors)
}

fn parse_tab(root: &Path, raw: &Value) -> Result<PluginTabManifest, String> {
    let object = raw
        .as_object()
        .ok_or_else(|| "the entry must be an object".to_string())?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !is_valid_tab_id(id) {
        return Err(format!(
            "invalid tab id '{id}' (expected ^[a-z0-9][a-z0-9-]{{0,39}}$)"
        ));
    }

    let entry = object
        .get("entry")
        .or_else(|| object.get("entryFile"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("tab '{id}' does not name its entry file"))?;
    let entry_file = normalize_relative_path(entry);
    resolve_page_entry(root, &entry_file)
        .map_err(|error| format!("tab '{id}' entry '{entry_file}': {error}"))?;

    let icon_file = object
        .get("icon")
        .or_else(|| object.get("iconFile"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(normalize_relative_path)
        .map(|icon| {
            resolve_page_icon(root, &icon)
                .map_err(|error| format!("tab '{id}' icon '{icon}': {error}"))?;
            Ok::<String, String>(icon)
        })
        .transpose()?;

    Ok(PluginTabManifest {
        id: id.to_string(),
        title: trimmed_string(object.get("title")),
        titles: page_titles(object.get("titles")),
        entry_file,
        icon_file,
        keep_alive: object
            .get("keepAlive")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    })
}

/// A tab id: lower-case letters, digits and dashes, starting with a letter or
/// digit, at most 40 characters (the same rule as Magpie action ids).
fn is_valid_tab_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 40 {
        return false;
    }
    bytes
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && bytes[0].is_ascii_alphanumeric()
}

/// Every gateway dashboard widget a package declares (`aiToolbox.gatewayWidgets`).
///
/// Like readers and tabs, a malformed entry is skipped and the reason is
/// collected; the caller turns those reasons into a named install error when
/// the package has no other capability left.
fn parse_gateway_widgets(
    root: &Path,
    ai_toolbox: Option<&Value>,
) -> (Vec<PluginGatewayWidgetManifest>, Vec<String>) {
    let Some(widgets) = ai_toolbox.and_then(|value| value.get("gatewayWidgets")) else {
        return (Vec::new(), Vec::new());
    };
    let Some(entries) = widgets.as_array() else {
        return (
            Vec::new(),
            vec!["aiToolbox.gatewayWidgets must be an array".to_string()],
        );
    };

    let mut parsed = Vec::new();
    let mut errors = Vec::new();
    let mut used_ids = HashSet::new();
    if entries.len() > MAX_GATEWAY_WIDGETS {
        errors.push(format!(
            "aiToolbox.gatewayWidgets supports at most {MAX_GATEWAY_WIDGETS} widgets"
        ));
    }
    for (index, entry) in entries.iter().take(MAX_GATEWAY_WIDGETS).enumerate() {
        match parse_gateway_widget(root, entry) {
            Ok(widget) => {
                if !used_ids.insert(widget.id.clone()) {
                    errors.push(format!(
                        "aiToolbox.gatewayWidgets[{}]: duplicate widget id '{}'",
                        index, widget.id
                    ));
                    continue;
                }
                parsed.push(widget);
            }
            Err(error) => errors.push(format!("aiToolbox.gatewayWidgets[{index}]: {error}")),
        }
    }
    (parsed, errors)
}

fn parse_gateway_widget(root: &Path, raw: &Value) -> Result<PluginGatewayWidgetManifest, String> {
    let object = raw
        .as_object()
        .ok_or_else(|| "the entry must be an object".to_string())?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !is_valid_tab_id(id) {
        return Err(format!(
            "invalid gateway widget id '{id}' (expected ^[a-z0-9][a-z0-9-]{{0,39}}$)"
        ));
    }

    let entry = object
        .get("entry")
        .or_else(|| object.get("entryFile"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("gateway widget '{id}' does not name its entry file"))?;
    let entry_file = normalize_relative_path(entry);
    resolve_page_entry(root, &entry_file)
        .map_err(|error| format!("gateway widget '{id}' entry '{entry_file}': {error}"))?;

    let replaces = match object.get("replaces") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut slots = Vec::new();
            for item in items {
                let raw_slot = item.as_str().ok_or_else(|| {
                    format!("gateway widget '{id}': replaces entries must be strings")
                })?;
                let slot = raw_slot.trim();
                if !GATEWAY_WIDGET_REPLACES_SLOTS.contains(&slot) {
                    return Err(format!(
                        "gateway widget '{id}': invalid replaces slot '{slot}'"
                    ));
                }
                if !slots.iter().any(|existing| existing == slot) {
                    slots.push(slot.to_string());
                }
            }
            slots
        }
        Some(_) => {
            return Err(format!("gateway widget '{id}': replaces must be an array"));
        }
    };

    let default_span = match object.get("defaultSpan") {
        None | Some(Value::Null) => DEFAULT_GATEWAY_WIDGET_SPAN.to_string(),
        Some(Value::String(raw_span)) if matches!(raw_span.trim(), "full" | "half") => {
            raw_span.trim().to_string()
        }
        Some(_) => {
            return Err(format!(
                "gateway widget '{id}': defaultSpan must be 'full' or 'half'"
            ));
        }
    };

    let default_height = match object.get("defaultHeight") {
        None | Some(Value::Null) => DEFAULT_GATEWAY_WIDGET_HEIGHT,
        Some(Value::Number(number)) => number
            .as_f64()
            .filter(|value| value.is_finite())
            .map(|value| value.round() as i64)
            .unwrap_or(DEFAULT_GATEWAY_WIDGET_HEIGHT as i64)
            .clamp(80, 960) as u32,
        Some(_) => DEFAULT_GATEWAY_WIDGET_HEIGHT,
    };

    Ok(PluginGatewayWidgetManifest {
        id: id.to_string(),
        title: trimmed_string(object.get("title")),
        titles: page_titles(object.get("titles")).into_iter().collect(),
        entry_file,
        replaces,
        default_span,
        default_height,
    })
}

/// Every scheduled task a package declares (`aiToolbox.tasks`).
///
/// A malformed entry is skipped and the reason collected; the caller turns
/// those reasons into a named install error when the package has no other
/// capability left. At most [`MAX_TASKS`] entries are read.
fn parse_tasks(root: &Path, ai_toolbox: Option<&Value>) -> (Vec<PluginTaskManifest>, Vec<String>) {
    let Some(tasks) = ai_toolbox.and_then(|value| value.get("tasks")) else {
        return (Vec::new(), Vec::new());
    };
    let Some(entries) = tasks.as_array() else {
        return (
            Vec::new(),
            vec!["aiToolbox.tasks must be an array".to_string()],
        );
    };

    let mut parsed = Vec::new();
    let mut errors = Vec::new();
    let mut used_ids = HashSet::new();
    for (index, entry) in entries.iter().take(MAX_TASKS).enumerate() {
        match parse_task(root, entry) {
            Ok(task) => {
                if !used_ids.insert(task.id.clone()) {
                    errors.push(format!(
                        "aiToolbox.tasks[{}]: duplicate task id '{}'",
                        index, task.id
                    ));
                    continue;
                }
                parsed.push(task);
            }
            Err(error) => errors.push(format!("aiToolbox.tasks[{index}]: {error}")),
        }
    }
    (parsed, errors)
}

/// A task id: lower-case letters, digits, dashes and underscores, starting
/// with a letter or digit, at most 40 characters.
fn is_valid_task_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 40 {
        return false;
    }
    (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

fn parse_task(root: &Path, raw: &Value) -> Result<PluginTaskManifest, String> {
    let mut task: PluginTaskManifest = serde_json::from_value(raw.clone())
        .map_err(|error| format!("invalid task declaration: {error}"))?;
    task.id = task.id.trim().to_string();
    if !is_valid_task_id(&task.id) {
        return Err(format!(
            "invalid task id '{}' (expected ^[a-z0-9][a-z0-9_-]{{0,39}}$)",
            task.id
        ));
    }
    task.title = task.title.trim().chars().take(100).collect();
    if task.title.is_empty() {
        task.title = task.id.clone();
    }
    task.description = task.description.trim().chars().take(2000).collect();
    task.entry = normalize_relative_path(task.entry.trim());
    task.tab_id = task
        .tab_id
        .take()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    task.default_schedule = super::tasks::cron::normalize_schedule(&task.default_schedule)
        .map_err(|error| format!("task '{}' defaultSchedule: {error}", task.id))?;
    if task.timeout_secs == 0 {
        task.timeout_secs = DEFAULT_TIMEOUT_SECS;
    }
    task.timeout_secs = task.timeout_secs.clamp(1, 300);

    match task.runner {
        TaskRunner::Sandbox => {
            if task.entry.is_empty() {
                return Err(format!(
                    "sandbox task '{}' does not name its entry script",
                    task.id
                ));
            }
            resolve_task_entry(root, &task.entry)
                .map_err(|error| format!("task '{}' entry '{}': {error}", task.id, task.entry))?;
        }
        // An event task without `tabId` broadcasts to any open page of the
        // plugin; the bridge command still enforces plugin ownership.
        TaskRunner::Event | TaskRunner::Host => {}
    }

    if task.fields.len() > MAX_TASK_FIELDS {
        return Err(format!(
            "task '{}' declares more than {MAX_TASK_FIELDS} form fields",
            task.id
        ));
    }
    if task.actions.len() > MAX_TASK_ACTIONS {
        return Err(format!(
            "task '{}' declares more than {MAX_TASK_ACTIONS} actions",
            task.id
        ));
    }
    if task.status_fields.len() > MAX_TASK_STATUS_FIELDS {
        return Err(format!(
            "task '{}' declares more than {MAX_TASK_STATUS_FIELDS} status fields",
            task.id
        ));
    }
    if task.domains.len() > MAX_TASK_DOMAINS {
        return Err(format!(
            "task '{}' declares more than {MAX_TASK_DOMAINS} network domains",
            task.id
        ));
    }
    let mut task_domains = Vec::new();
    for raw in &task.domains {
        let domain = super::tasks::types::normalize_domain(raw)
            .map_err(|error| format!("task '{}' domains: {error}", task.id))?;
        if !task_domains.contains(&domain) {
            task_domains.push(domain);
        }
    }
    task.domains = task_domains;
    if let Some(browser_capture) = &mut task.browser_capture {
        browser_capture
            .validate_and_normalize()
            .map_err(|error| format!("task '{}' browserCapture: {error}", task.id))?;
    }
    let mut field_keys = HashSet::new();
    task.fields.retain_mut(|field| {
        field.key = field.key.trim().to_string();
        field.label = field.label.trim().chars().take(80).collect();
        if field.label.is_empty() {
            field.label = field.key.clone();
        }
        // Match `.task.js` normalization: password fields are always secret
        // and secret fields never keep a default value.
        if field.field_type == "password" {
            field.secret = true;
        }
        if field.secret {
            field.default_value = None;
        }
        !field.key.is_empty() && field_keys.insert(field.key.clone())
    });
    let mut action_ids = HashSet::new();
    task.actions.retain_mut(|action| {
        action.id = action.id.trim().to_string();
        action.label = action.label.trim().chars().take(60).collect();
        if action.label.is_empty() {
            action.label = action.id.clone();
        }
        !action.id.is_empty() && action_ids.insert(action.id.clone())
    });
    let mut status_keys = HashSet::new();
    task.status_fields.retain_mut(|status| {
        status.key = status.key.trim().to_string();
        status.label = status.label.trim().chars().take(40).collect();
        if status.label.is_empty() {
            status.label = status.key.clone();
        }
        !status.key.is_empty() && status_keys.insert(status.key.clone())
    });
    Ok(task)
}

/// Resolve a sandbox task entry to a canonical `.js` / `.mjs` file inside the
/// package. Absolute paths, `..`, backslashes and links that leave the package
/// are refused, and the file is capped at 256 KiB.
fn resolve_task_entry(root: &Path, entry: &str) -> Result<PathBuf, String> {
    let lower = entry.to_ascii_lowercase();
    if !(lower.ends_with(".js") || lower.ends_with(".mjs")) {
        return Err("its entry must be a .js or .mjs file".to_string());
    }
    let resolved = resolve_inside_plugin(root, entry)?;
    let metadata = fs::metadata(&resolved)
        .map_err(|error| format!("Failed to read '{}': {error}", resolved.display()))?;
    if !metadata.is_file() {
        return Err(format!("'{}' is not a file", resolved.display()));
    }
    if metadata.len() > MAX_SCRIPT_BYTES as u64 {
        return Err("its entry exceeds the 256 KiB task script limit".to_string());
    }
    Ok(resolved)
}

/// The system-tray shortcut menu a package declares (`aiToolbox.tray`).
///
/// A malformed menu is collected like a reader or tab error: a package with
/// no other capability turns it into a named install error, while a mixed
/// package keeps working without its tray menu.
fn parse_tray(ai_toolbox: Option<&Value>) -> (Option<PluginTrayManifest>, Vec<String>) {
    let Some(raw) = ai_toolbox.and_then(|value| value.get("tray")) else {
        return (None, Vec::new());
    };
    let mut tray = match serde_json::from_value::<PluginTrayManifest>(raw.clone()) {
        Ok(tray) => tray,
        Err(error) => return (None, vec![format!("aiToolbox.tray is invalid: {error}")]),
    };
    normalise_tray_items(&mut tray.items);
    if let Err(error) = validate_tray_items(&tray.items) {
        return (None, vec![format!("aiToolbox.tray: {error}")]);
    }
    (Some(tray), Vec::new())
}

/// Trim the user-facing strings of a tray menu in place. Both the manifest
/// and the runtime `setItems` path use this before the shared validation.
pub(crate) fn normalise_tray_items(items: &mut [PluginTrayMenuItem]) {
    for item in items {
        item.kind = item.kind.trim().to_string();
        item.id = item.id.trim().to_string();
        item.title = item.title.trim().to_string();
        item.action = item.action.trim().to_string();
        item.tab_id = item
            .tab_id
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        item.url = item
            .url
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        item.profile = item
            .profile
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        normalise_tray_items(&mut item.children);
    }
}

/// Validate one tray menu. Shared by manifest parsing and the runtime
/// `setItems` command so both paths enforce the same shape.
///
/// Rules: at most [`MAX_TRAY_ITEMS`] items including nested ones, at most one
/// `submenu` level below the top level, non-empty titles up to
/// [`MAX_TRAY_TITLE_CHARS`] characters, unique ids on `item` / `check`
/// entries, and an `openWindow` action whose URL is a valid `http`/`https`
/// address.
pub(crate) fn validate_tray_items(items: &[PluginTrayMenuItem]) -> Result<(), String> {
    let mut total = 0usize;
    let mut used_ids = HashSet::new();
    validate_tray_level(items, 1, None, &mut total, &mut used_ids)
}

fn validate_tray_level(
    items: &[PluginTrayMenuItem],
    depth: usize,
    parent: Option<&str>,
    total: &mut usize,
    used_ids: &mut HashSet<String>,
) -> Result<(), String> {
    for (index, item) in items.iter().enumerate() {
        let path = match parent {
            Some(parent) => format!("{parent}.children[{index}]"),
            None => format!("items[{index}]"),
        };
        *total += 1;
        if *total > MAX_TRAY_ITEMS {
            return Err(format!(
                "a tray menu may declare at most {MAX_TRAY_ITEMS} items"
            ));
        }
        if !TRAY_ITEM_KINDS.contains(&item.kind.as_str()) {
            return Err(format!(
                "{path}: unknown kind '{}' (expected item, check, separator or submenu)",
                item.kind
            ));
        }
        if item.kind == "separator" {
            if !item.children.is_empty() {
                return Err(format!("{path}: a separator cannot have children"));
            }
            continue;
        }
        if item.title.is_empty() {
            return Err(format!("{path}: a {} item needs a title", item.kind));
        }
        if item.title.chars().count() > MAX_TRAY_TITLE_CHARS {
            return Err(format!(
                "{path}: the title exceeds {MAX_TRAY_TITLE_CHARS} characters"
            ));
        }
        if item.kind == "submenu" {
            if depth >= 2 {
                return Err(format!("{path}: submenus nest at most two levels"));
            }
            validate_tray_level(&item.children, depth + 1, Some(&path), total, used_ids)?;
            continue;
        }
        if !item.children.is_empty() {
            return Err(format!("{path}: only a submenu item may have children"));
        }
        if !is_valid_fs_root_id(&item.id) {
            return Err(format!(
                "{path}: invalid item id '{}' (expected ^[a-z0-9][a-z0-9_-]{{0,39}}$)",
                item.id
            ));
        }
        if !used_ids.insert(item.id.clone()) {
            return Err(format!("{path}: duplicate item id '{}'", item.id));
        }
        if !TRAY_ACTIONS.contains(&item.action.as_str()) {
            return Err(format!(
                "{path}: unknown action '{}' (expected openTab, openWindow or event)",
                item.action
            ));
        }
        if item.action == "openWindow" {
            let url = item
                .url
                .as_deref()
                .ok_or_else(|| format!("{path}: an openWindow item needs a url"))?;
            crate::coding::url_utils::normalise_browser_url(url)
                .map_err(|error| format!("{path}: {error}"))?;
        }
    }
    Ok(())
}

/// Every directory/file a package asks the user to grant (`aiToolbox.fsRoots`).
fn parse_fs_roots(ai_toolbox: Option<&Value>) -> (Vec<PluginDeclaredFsRoot>, Vec<String>) {
    let Some(roots) = ai_toolbox.and_then(|value| value.get("fsRoots")) else {
        return (Vec::new(), Vec::new());
    };
    let Some(entries) = roots.as_array() else {
        return (
            Vec::new(),
            vec!["aiToolbox.fsRoots must be an array".to_string()],
        );
    };

    let mut parsed = Vec::new();
    let mut errors = Vec::new();
    let mut used_ids = HashSet::new();
    for (index, entry) in entries.iter().take(MAX_FS_ROOTS).enumerate() {
        match parse_fs_root(entry) {
            Ok(root) => {
                if !used_ids.insert(root.id.clone()) {
                    errors.push(format!(
                        "aiToolbox.fsRoots[{}]: duplicate root id '{}'",
                        index, root.id
                    ));
                    continue;
                }
                parsed.push(root);
            }
            Err(error) => errors.push(format!("aiToolbox.fsRoots[{index}]: {error}")),
        }
    }
    (parsed, errors)
}

fn parse_fs_root(raw: &Value) -> Result<PluginDeclaredFsRoot, String> {
    let object = raw
        .as_object()
        .ok_or_else(|| "the entry must be an object".to_string())?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !is_valid_fs_root_id(id) {
        return Err(format!(
            "invalid root id '{id}' (expected ^[a-z0-9][a-z0-9_-]{{0,39}}$)"
        ));
    }

    let path = object
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if path.is_empty() {
        return Err(format!("root '{id}' does not name a path"));
    }
    if path.len() > 4096 {
        return Err(format!("root '{id}' path exceeds 4096 bytes"));
    }
    if path.contains('\0') || path.chars().any(char::is_control) {
        return Err(format!("root '{id}' path contains control characters"));
    }

    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("dir");
    if kind != "dir" && kind != "file" {
        return Err(format!(
            "root '{id}' declares invalid kind '{kind}' (expected dir or file)"
        ));
    }

    let mode = object
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("read");
    if mode != "read" && mode != "readwrite" {
        return Err(format!(
            "root '{id}' declares invalid mode '{mode}' (expected read or readwrite)"
        ));
    }

    Ok(PluginDeclaredFsRoot {
        id: id.to_string(),
        path: path.to_string(),
        kind: kind.to_string(),
        mode: mode.to_string(),
        label: trimmed_string(object.get("label")),
        labels: page_titles(object.get("labels")),
        reason: trimmed_string(object.get("reason")),
    })
}

fn is_valid_fs_root_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 40
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(*byte, b'_' | b'-')
        })
        && bytes[0].is_ascii_alphanumeric()
}

/// Hosts a package may reach through the host's network proxy
/// (`aiToolbox.net.allowHosts`).
fn parse_net_allow_hosts(ai_toolbox: Option<&Value>) -> Vec<String> {
    let Some(entries) = ai_toolbox
        .and_then(|value| value.get("net"))
        .and_then(|value| value.get("allowHosts"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut hosts: Vec<String> = Vec::new();
    for (index, entry) in entries.iter().take(MAX_NET_ALLOW_HOSTS).enumerate() {
        let Some(raw) = entry.as_str() else {
            log::warn!("Skipping aiToolbox.net.allowHosts[{index}]: not a string");
            continue;
        };
        match normalize_allow_host(raw) {
            Some(host) => {
                if !hosts.contains(&host) {
                    hosts.push(host);
                }
            }
            None => log::warn!("Skipping aiToolbox.net.allowHosts[{index}]: invalid host '{raw}'"),
        }
    }
    hosts.truncate(MAX_NET_ALLOW_HOSTS);
    hosts
}

/// External page CSP sources declared by `aiToolbox.pageCsp`.
fn parse_page_csp(ai_toolbox: Option<&Value>) -> PluginPageCspManifest {
    let Some(page_csp) = ai_toolbox.and_then(|value| value.get("pageCsp")) else {
        return PluginPageCspManifest::default();
    };
    let Some(object) = page_csp.as_object() else {
        log::warn!("Skipping aiToolbox.pageCsp: not a JSON object");
        return PluginPageCspManifest::default();
    };
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "scriptSrc" | "connectSrc" | "imgSrc" | "frameSrc"
        ) {
            log::warn!("Skipping unknown aiToolbox.pageCsp field '{key}'");
        }
    }
    let parse_directive = |field: &str| -> Vec<String> {
        let Some(value) = object.get(field) else {
            return Vec::new();
        };
        let Some(entries) = value.as_array() else {
            log::warn!("Skipping aiToolbox.pageCsp.{field}: not an array");
            return Vec::new();
        };
        let mut sources = Vec::new();
        for (index, entry) in entries
            .iter()
            .take(MAX_PAGE_CSP_SOURCES_PER_DIRECTIVE)
            .enumerate()
        {
            let Some(raw) = entry.as_str() else {
                log::warn!("Skipping aiToolbox.pageCsp.{field}[{index}]: not a string");
                continue;
            };
            match normalize_page_csp_source(raw) {
                Some(source) => {
                    if !sources.contains(&source) {
                        sources.push(source);
                    }
                }
                None => log::warn!(
                    "Skipping aiToolbox.pageCsp.{field}[{index}]: invalid source '{raw}'"
                ),
            }
        }
        sources
    };
    PluginPageCspManifest {
        script_src: parse_directive("scriptSrc"),
        connect_src: parse_directive("connectSrc"),
        img_src: parse_directive("imgSrc"),
        frame_src: parse_directive("frameSrc"),
    }
}

/// Normalize one allow-list entry: lower-case, trimmed, a bare hostname, a
/// `*.domain` wildcard, or an IP literal. Empty strings, bare `*`, scheme
/// prefixes and paths are refused.
pub(crate) fn normalize_allow_host(raw: &str) -> Option<String> {
    let host = raw.trim().to_ascii_lowercase();
    if host.is_empty()
        || host == "*"
        || host.contains("://")
        || host.contains('/')
        || host.contains('?')
        || host.contains('#')
        || host.contains('@')
    {
        return None;
    }
    if let Some(domain) = host.strip_prefix("*.") {
        return is_valid_hostname(domain).then_some(host);
    }
    if is_valid_hostname(&host) || host.parse::<std::net::IpAddr>().is_ok() {
        Some(host)
    } else {
        None
    }
}

/// A DNS hostname: dot-separated labels of letters, digits and inner dashes.
pub(crate) fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

/// Resolve a reader entry to a canonical regular file inside `plugin_root`.
///
/// Unlike page entries, the declared path must already use forward slashes;
/// backslashes, absolute paths, drive/ADS colons, `..`, empty segments and
/// paths that resolve outside the package are all refused.
pub(crate) fn resolve_reader_entry(plugin_root: &Path, entry: &str) -> Result<PathBuf, String> {
    let entry = normalize_reader_entry(entry);
    if entry.is_empty() {
        return Err("its entry path is empty".to_string());
    }
    if entry.len() > 1024 {
        return Err("its entry path exceeds 1024 bytes".to_string());
    }
    if entry.starts_with('/') || entry.starts_with('\\') || is_drive_path(&entry) {
        return Err("absolute paths are not allowed".to_string());
    }
    if entry.contains('\\') || entry.contains('\0') {
        return Err("backslashes and NUL bytes are not allowed".to_string());
    }
    if entry.contains(':') {
        return Err("drive letters and alternate data streams are not allowed".to_string());
    }
    if entry.chars().any(char::is_control) {
        return Err("control characters are not allowed".to_string());
    }
    if entry
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err("the path must be package-relative without '.' or '..' segments".to_string());
    }
    let relative = Path::new(&entry);
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("the path must stay inside the plugin folder".to_string());
    }

    let canonical_root = fs::canonicalize(plugin_root).map_err(|error| {
        format!(
            "Failed to resolve plugin folder '{}': {error}",
            plugin_root.display()
        )
    })?;
    let candidate = canonical_root.join(relative);
    let resolved = fs::canonicalize(&candidate)
        .map_err(|error| format!("Failed to resolve '{}': {error}", candidate.display()))?;
    if !resolved.starts_with(&canonical_root) {
        return Err("the path resolves outside the plugin folder".to_string());
    }
    let metadata = fs::metadata(&resolved)
        .map_err(|error| format!("Failed to read '{}': {error}", resolved.display()))?;
    if !metadata.is_file() {
        return Err(format!("'{}' is not a file", resolved.display()));
    }
    Ok(resolved)
}

fn trimmed_string(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

fn page_titles(raw: Option<&Value>) -> BTreeMap<String, String> {
    let mut titles = BTreeMap::new();
    let Some(object) = raw.and_then(Value::as_object) else {
        return titles;
    };
    for (language, value) in object {
        let language = language.trim();
        let value = value.as_str().map(str::trim).unwrap_or_default();
        if language.is_empty() || value.is_empty() || language.chars().count() > 16 {
            continue;
        }
        if titles.len() == 16 {
            break;
        }
        titles.insert(language.to_string(), value.to_string());
    }
    titles
}

/// `magpie.page.service` is `{port, option}`. A service without a valid port
/// is no service, matching Magpie.
fn parse_page_service(raw: Option<&Value>) -> (Option<u16>, Option<String>) {
    let Some(object) = raw.and_then(Value::as_object) else {
        return (None, None);
    };
    let Some(port) = object.get("port").and_then(parse_tcp_port) else {
        return (None, None);
    };
    let option = object
        .get("option")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.chars().count() <= 64)
        .map(str::to_string);
    (Some(port), option)
}

fn parse_tcp_port(value: &Value) -> Option<u16> {
    let port = match value {
        Value::Number(number) => number.as_u64()?,
        Value::String(text) => text.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    u16::try_from(port).ok().filter(|port| *port > 0)
}

fn normalize_relative_path(value: &str) -> String {
    let trimmed = value.trim().replace('\\', "/");
    let mut normalized = trimmed.as_str();
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest;
    }
    normalized.to_string()
}

/// Resolve a page entry to a canonical file inside `plugin_root`, rejecting
/// absolute paths, `..`, backslashes and links that leave the package.
pub fn resolve_page_entry(plugin_root: &Path, entry_file: &str) -> Result<PathBuf, String> {
    let entry_file = normalize_relative_path(entry_file);
    let lower = entry_file.to_ascii_lowercase();
    if !(lower.ends_with(".html") || lower.ends_with(".htm")) {
        return Err("its entry must be an .html or .htm file".to_string());
    }
    let resolved = resolve_inside_plugin(plugin_root, &entry_file)?;
    let metadata = fs::metadata(&resolved)
        .map_err(|error| format!("Failed to read '{}': {error}", resolved.display()))?;
    if !metadata.is_file() {
        return Err(format!("'{}' is not a file", resolved.display()));
    }
    Ok(resolved)
}

/// Resolve `magpie.hooks` to a canonical file inside `plugin_root`.
///
/// Unlike a page entry, a hook file may be JavaScript or TypeScript, but it
/// still has to stay inside the package: absolute paths, `..`, backslashes
/// and links that leave the folder are refused.
pub fn resolve_hooks_entry(plugin_root: &Path, hooks_entry: &str) -> Result<PathBuf, String> {
    let resolved = resolve_inside_plugin(plugin_root, hooks_entry)
        .map_err(|error| format!("plugin hooks '{hooks_entry}': {error}"))?;
    let metadata = fs::metadata(&resolved)
        .map_err(|error| format!("Failed to read '{}': {error}", resolved.display()))?;
    if !metadata.is_file() {
        return Err(format!("'{}' is not a file", resolved.display()));
    }
    Ok(resolved)
}

fn resolve_page_icon(plugin_root: &Path, icon_file: &str) -> Result<(), String> {
    let resolved = resolve_inside_plugin(plugin_root, icon_file)?;
    let metadata = fs::metadata(&resolved)
        .map_err(|error| format!("Failed to read '{}': {error}", resolved.display()))?;
    if !metadata.is_file() {
        return Err(format!("'{}' is not a file", resolved.display()));
    }
    Ok(())
}

/// Resolve a page icon to a package-relative path, or explain why it cannot be
/// used.
///
/// The declared icon is first resolved relative to the plugin root. If it is a
/// bare file name (no directory part) and does not exist at the root, the
/// page's own directory is tried next, matching pages that keep `icon.svg`
/// beside their `index.html` while declaring `"icon": "icon.svg"`. The
/// fallback is a second lookup inside the same guarded resolver, so it can
/// never widen the plugin-root boundary: any `..`, absolute path or symlink
/// escaping the package is refused outright.
fn resolve_page_icon_file(
    plugin_root: &Path,
    entry_file: &str,
    icon: &str,
) -> Result<String, String> {
    let icon = normalize_relative_path(icon);
    let root_error = match resolve_page_icon(plugin_root, &icon) {
        Ok(()) => return Ok(icon),
        Err(error) => error,
    };
    let is_bare_file_name = !icon.is_empty() && !icon.contains('/') && icon != "." && icon != "..";
    if is_bare_file_name {
        if let Some(parent) = Path::new(entry_file)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            let candidate = normalize_relative_path(&format!(
                "{}/{}",
                parent.to_string_lossy().replace('\\', "/"),
                icon
            ));
            if resolve_page_icon(plugin_root, &candidate).is_ok() {
                return Ok(candidate);
            }
        }
    }
    Err(root_error)
}

/// `rel` joined to `root`, only when the canonical result stays inside the
/// canonical root. Both sides are canonicalized so a symlink cannot escape.
fn resolve_inside_plugin(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = normalize_relative_path(rel);
    if rel.is_empty() {
        return Err("its path is empty".to_string());
    }
    if rel.starts_with('/') || is_drive_path(&rel) {
        return Err("absolute paths are not allowed".to_string());
    }
    if rel.contains('\\') || rel.contains('\0') {
        return Err("backslashes and NUL bytes are not allowed".to_string());
    }
    let relative = Path::new(&rel);
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("the path must stay inside the plugin folder".to_string());
    }

    let canonical_root = fs::canonicalize(root)
        .map_err(|error| format!("Failed to resolve '{}': {error}", root.display()))?;
    let candidate = canonical_root.join(relative);
    let resolved = fs::canonicalize(&candidate)
        .map_err(|error| format!("Failed to resolve '{}': {error}", candidate.display()))?;
    if !resolved.starts_with(&canonical_root) {
        return Err("the path resolves outside the plugin folder".to_string());
    }
    Ok(resolved)
}

fn sanitize_page_id(value: &str) -> String {
    let mut id = String::new();
    for character in value.trim().chars() {
        let character = character.to_ascii_lowercase();
        if character.is_ascii_alphanumeric() || character == '-' {
            id.push(character);
        } else if !id.ends_with('-') {
            id.push('-');
        }
    }
    id.trim_matches('-').chars().take(64).collect()
}

fn slug_for_page(title: &str, entry_file: &str) -> String {
    let from_title = sanitize_page_id(title);
    if !from_title.is_empty() {
        return from_title;
    }
    let stem = Path::new(entry_file)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("page");
    let slug = sanitize_page_id(stem);
    if slug.is_empty() {
        "page".to_string()
    } else {
        slug
    }
}

fn unique_page_id(base: &str, used: &mut HashSet<String>) -> String {
    let base = if base.trim().is_empty() {
        "default"
    } else {
        base
    };
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    for suffix in 2.. {
        let candidate = format!("{base}-{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

/// Cut whatever follows the `package.json` object off.
///
/// Bun on Windows can write a shorter `package.json` over a longer one without
/// truncating it, leaving old bytes after the closing brace; every following
/// `bun add` then fails to parse the file. The object is kept as written and the
/// original file is preserved as `package.json.broken`. Returns whether a
/// repair happened.
pub fn mend_package_json(packages_dir: &Path) -> Result<bool, String> {
    let package_json_path = packages_dir.join("package.json");
    let bytes = match fs::read(&package_json_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "Failed to read '{}': {error}",
                package_json_path.display()
            ))
        }
    };
    if serde_json::from_slice::<Value>(&bytes).is_ok() {
        return Ok(false);
    }

    let mut stream = serde_json::Deserializer::from_slice(&bytes).into_iter::<Value>();
    let Some(Ok(value)) = stream.next() else {
        return Ok(false);
    };
    if !value.is_object() {
        return Ok(false);
    }

    let mut end = stream.byte_offset();
    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    let mut head = bytes[..end].to_vec();
    head.push(b'\n');
    if serde_json::from_slice::<Value>(&head).is_err() {
        return Ok(false);
    }

    fs::write(packages_dir.join("package.json.broken"), &bytes)
        .map_err(|error| format!("Failed to back up the broken package.json: {error}"))?;
    write_atomic(&package_json_path, &head)?;
    Ok(true)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)
        .map_err(|error| format!("Failed to write '{}': {error}", temporary.display()))?;
    fs::rename(&temporary, path)
        .map_err(|error| format!("Failed to replace '{}': {error}", path.display()))
}

/// Create the Bun workspace's `package.json` if it does not exist yet.
pub fn ensure_packages_dir(paths: &PluginPaths) -> Result<(), String> {
    let packages_dir = paths.packages_dir();
    fs::create_dir_all(&packages_dir)
        .map_err(|error| format!("Failed to create '{}': {error}", packages_dir.display()))?;
    let package_json = packages_dir.join("package.json");
    if !package_json.exists() {
        write_atomic(
            &package_json,
            b"{\n  \"name\": \"ai-toolbox-plugins\",\n  \"private\": true\n}\n",
        )?;
    }
    Ok(())
}

/// The Bun workspace's `package.json` and `bun.lock` bytes before one package
/// mutation, so a failed `bun add` can be rolled back exactly.
///
/// Bun writes the dependency into `package.json` before it knows the install
/// failed, and leaves it behind; the next command then tries to install that
/// package again. Restoring the snapshot puts both files back, and deletes
/// `bun.lock` when it did not exist before the mutation.
pub struct WorkspaceDepsSnapshot {
    packages_dir: PathBuf,
    package_json: Option<Vec<u8>>,
    bun_lock: Option<Vec<u8>>,
}

impl WorkspaceDepsSnapshot {
    pub fn capture(packages_dir: &Path) -> Self {
        Self {
            packages_dir: packages_dir.to_path_buf(),
            package_json: fs::read(packages_dir.join("package.json")).ok(),
            bun_lock: fs::read(packages_dir.join("bun.lock")).ok(),
        }
    }

    pub fn restore(&self) -> Result<(), String> {
        restore_snapshot_file(
            &self.packages_dir.join("package.json"),
            self.package_json.as_deref(),
        )?;
        restore_snapshot_file(
            &self.packages_dir.join("bun.lock"),
            self.bun_lock.as_deref(),
        )
    }
}

fn restore_snapshot_file(path: &Path, bytes: Option<&[u8]>) -> Result<(), String> {
    match bytes {
        Some(bytes) => write_atomic(path, bytes),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Failed to remove '{}': {error}", path.display())),
        },
    }
}

fn rollback_workspace(snapshot: &WorkspaceDepsSnapshot) {
    if let Err(error) = snapshot.restore() {
        log::warn!("Failed to roll back plugins/packages after a failed install: {error}");
    }
}

fn cleanup_retry_delay(attempt: u32) -> Duration {
    Duration::from_millis(CLEANUP_RETRY_BASE_DELAY_MS * (1u64 << attempt.min(16)))
}

/// Remove a directory, retrying briefly while Windows still has a handle open
/// on a file inside it (a just-exited host, antivirus or the file indexer).
fn remove_directory_with_retry(path: &Path) -> Result<(), String> {
    let mut last_error = None;
    for attempt in 0..CLEANUP_REMOVE_ATTEMPTS {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < CLEANUP_REMOVE_ATTEMPTS {
                    std::thread::sleep(cleanup_retry_delay(attempt));
                }
            }
        }
    }
    Err(format!(
        "Failed to remove '{}' after {CLEANUP_REMOVE_ATTEMPTS} attempts: {}",
        path.display(),
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

/// Remove a single file with the same shared-conflict retry as
/// [`remove_directory_with_retry`]; a missing file is already clean.
fn remove_file_with_retry(path: &Path) -> Result<(), String> {
    let mut last_error = None;
    for attempt in 0..CLEANUP_REMOVE_ATTEMPTS {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < CLEANUP_REMOVE_ATTEMPTS {
                    std::thread::sleep(cleanup_retry_delay(attempt));
                }
            }
        }
    }
    Err(format!(
        "Failed to remove '{}' after {CLEANUP_REMOVE_ATTEMPTS} attempts: {}",
        path.display(),
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

/// Run one `bun` command that mutates the plugin workspace.
///
/// Every such command shares the same environment: the workspace as cwd, no
/// `BUN_OPTIONS` / `NODE_OPTIONS` inherited from the host process, no
/// telemetry, no console window, a timeout, and the Windows `package.json`
/// dirty-tail repair around it. The runtime is downloaded on first use, so a
/// fresh installation does not need Bun on PATH.
async fn run_bun_in_workspace(
    runtime: &BunRuntime,
    paths: &PluginPaths,
    args: &[&str],
    summary: &str,
    timeout: Duration,
) -> Result<(), String> {
    let bun = runtime.ensure().await?;
    ensure_packages_dir(paths)?;
    let packages_dir = paths.packages_dir();
    run_bun_command_in_workspace(&packages_dir, &bun.path, args, summary, timeout).await
}

/// Run one `bun` executable in an existing plugin workspace, with the same
/// environment, timeout and `package.json` repair as
/// [`run_bun_in_workspace`]. Callers that already hold a probed Bun pass its
/// path here so no download is triggered.
async fn run_bun_command_in_workspace(
    packages_dir: &Path,
    bun_path: &str,
    args: &[&str],
    summary: &str,
    timeout: Duration,
) -> Result<(), String> {
    mend_package_json(packages_dir)?;

    let mut command = tokio::process::Command::new(bun_path);
    command
        .current_dir(packages_dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("BUN_OPTIONS")
        .env_remove("NODE_OPTIONS")
        .env("DO_NOT_TRACK", "1");
    apply_create_no_window_tokio(&mut command);

    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => return Err(format!("Failed to run '{summary}': {error}")),
        Err(_) => {
            return Err(format!(
                "{summary} timed out after {} seconds",
                timeout.as_secs()
            ))
        }
    };
    mend_package_json(packages_dir)?;
    if !output.status.success() {
        return Err(format!(
            "{summary} failed: {}",
            summarize_command_output(&output.stdout, &output.stderr)
        ));
    }
    Ok(())
}

/// Install the production dependencies of one materialised Git plugin
/// subdirectory with Bun, reusing the safe Bun execution wrapper above
/// (`--ignore-scripts`, no inherited `BUN_OPTIONS` / `NODE_OPTIONS`). Callers
/// only reach this when the package actually declares dependencies.
pub(super) async fn install_plugin_dependencies_in_dir(
    runtime: &BunRuntime,
    directory: &Path,
) -> Result<(), String> {
    let bun = runtime.ensure().await?;
    run_bun_command_in_workspace(
        directory,
        &bun.path,
        &["install", "--ignore-scripts", "--production"],
        "bun install --ignore-scripts --production",
        BUN_ADD_TIMEOUT,
    )
    .await
}

/// Run `bun add --ignore-scripts <spec>` in the plugin workspace.
async fn run_bun_add(runtime: &BunRuntime, paths: &PluginPaths, spec: &str) -> Result<(), String> {
    let summary = format!("bun add {spec}");
    run_bun_in_workspace(
        runtime,
        paths,
        &["add", "--ignore-scripts", spec],
        &summary,
        BUN_ADD_TIMEOUT,
    )
    .await
}

/// Run `bun remove <package>` in the plugin workspace.
async fn run_bun_remove(
    runtime: &BunRuntime,
    paths: &PluginPaths,
    package: &str,
) -> Result<(), String> {
    let summary = format!("bun remove {package}");
    run_bun_in_workspace(
        runtime,
        paths,
        &["remove", package],
        &summary,
        BUN_REMOVE_TIMEOUT,
    )
    .await
}

/// Send a `bun.lock` that fell behind `package.json` back to it.
///
/// Bun installs from the lock, so a lock entry still naming an old dist
/// tarball keeps reverting the plugin until `bun update` resolves the package
/// from `package.json` again. A failure is only logged: the command that
/// follows reports what it could not install.
async fn mend_dist_lock(runtime: &BunRuntime, paths: &PluginPaths) {
    let stale = dist::stale_locked_dist_packages(&paths.packages_dir());
    if stale.is_empty() {
        return;
    }
    let mut args: Vec<&str> = vec!["update", "--ignore-scripts"];
    args.extend(stale.iter().map(String::as_str));
    if let Err(error) = run_bun_in_workspace(
        runtime,
        paths,
        &args,
        "bun update (dist lock mend)",
        BUN_UPDATE_TIMEOUT,
    )
    .await
    {
        log::warn!(
            "Failed to send bun.lock back to package.json for {}: {error}",
            stale.join(", ")
        );
    }
}

/// Install an npm or GitHub package into the plugin workspace.
///
/// When `bun add` fails for a `@magpie-community/*` package and a client is
/// supplied, retry with the official dist tarball. Both failures are reported:
/// losing the npm reason would hide why the primary path did not work.
///
/// Either way a failed attempt rolls `package.json` / `bun.lock` back to their
/// pre-install bytes: Bun writes the dependency before it knows the install
/// failed, and a leftover entry is installed again at every later command.
pub async fn install_package_with_bun(
    runtime: &BunRuntime,
    paths: &PluginPaths,
    client: Option<&reqwest::Client>,
    spec: &str,
) -> Result<(), String> {
    install_package_with_bun_with_mirror(runtime, paths, client, spec, None).await
}

/// Same as [`install_package_with_bun`], with a GitHub mirror for the dist
/// fallback.
pub async fn install_package_with_bun_with_mirror(
    runtime: &BunRuntime,
    paths: &PluginPaths,
    client: Option<&reqwest::Client>,
    spec: &str,
    mirror: Option<&str>,
) -> Result<(), String> {
    ensure_packages_dir(paths)?;
    let packages_dir = paths.packages_dir();
    mend_package_json(&packages_dir)?;
    mend_dist_lock(runtime, paths).await;
    let snapshot = WorkspaceDepsSnapshot::capture(&packages_dir);

    let npm_error = match run_bun_add(runtime, paths, spec).await {
        Ok(()) => {
            dist::prune_unused_tarballs(paths);
            return Ok(());
        }
        Err(error) => error,
    };

    let Some(client) = client else {
        rollback_workspace(&snapshot);
        return Err(npm_error);
    };
    let (package, requested) = split_npm_spec(spec.trim());
    if !dist::is_dist_package(package) {
        rollback_workspace(&snapshot);
        return Err(npm_error);
    }

    // Clear whatever the failed npm add wrote before installing from dist.
    // A dependency left pointing at the same package is what Bun 1.3.x turns
    // into a `DependencyLoop` and 1.4.0 into duplicate dependency keys.
    rollback_workspace(&snapshot);
    match install_package_from_dist(client, runtime, paths, package, requested, mirror).await {
        Ok(()) => {
            dist::prune_unused_tarballs(paths);
            Ok(())
        }
        Err(dist_error) => {
            rollback_workspace(&snapshot);
            Err(format!(
                "{npm_error}\nThe official Magpie dist fallback also failed: {dist_error}"
            ))
        }
    }
}

/// Install (or update) one package from the official dist branch without the
/// npm attempt: the updater already knows the package is not on npm.
pub async fn install_package_from_dist_direct(
    client: &reqwest::Client,
    runtime: &BunRuntime,
    paths: &PluginPaths,
    package: &str,
    requested: Option<&str>,
) -> Result<(), String> {
    install_package_from_dist_direct_with_mirror(client, runtime, paths, package, requested, None)
        .await
}

/// Same as [`install_package_from_dist_direct`], with a GitHub mirror to fall
/// back to for the index and tarball downloads.
pub async fn install_package_from_dist_direct_with_mirror(
    client: &reqwest::Client,
    runtime: &BunRuntime,
    paths: &PluginPaths,
    package: &str,
    requested: Option<&str>,
    mirror: Option<&str>,
) -> Result<(), String> {
    ensure_packages_dir(paths)?;
    let packages_dir = paths.packages_dir();
    mend_package_json(&packages_dir)?;
    mend_dist_lock(runtime, paths).await;
    let snapshot = WorkspaceDepsSnapshot::capture(&packages_dir);
    match install_package_from_dist(client, runtime, paths, package, requested, mirror).await {
        Ok(()) => {
            dist::prune_unused_tarballs(paths);
            Ok(())
        }
        Err(error) => {
            rollback_workspace(&snapshot);
            Err(error)
        }
    }
}

/// Download one tarball from the official dist branch and install it. The
/// caller owns the workspace snapshot and pruning.
async fn install_package_from_dist(
    client: &reqwest::Client,
    runtime: &BunRuntime,
    paths: &PluginPaths,
    package: &str,
    requested: Option<&str>,
    mirror: Option<&str>,
) -> Result<(), String> {
    let loaded = dist::load_index_with_mirror(client, paths, mirror).await?;
    let (version, entry) = dist::resolve_version(&loaded.index, package, requested)?;
    let tarball =
        dist::ensure_tarball_with_mirror(client, paths, package, &version, &entry, mirror).await?;
    let tarball_bytes = fs::read(&tarball)
        .map_err(|error| format!("Failed to read '{}': {error}", tarball.display()))?;
    let spec = dist_install_spec(paths, &tarball)?;

    // `bun add ./tarball` over a dependency that still points at another
    // local tarball is what Bun 1.3.x answers with `DependencyLoop` and what
    // 1.4.0 turns into duplicate dependency keys. Removing the old dependency
    // first takes the replacement out of that shape. A failed remove is only
    // logged: the surrounding snapshot still rolls everything back if the
    // add that follows fails.
    if package_has_different_local_tarball_dep(&paths.packages_dir(), package, &spec) {
        if let Err(error) = run_bun_remove(runtime, paths, package).await {
            log::warn!(
                "Failed to remove the previous local tarball dependency of {package}: {error}"
            );
        }
    }

    add_dist_tarball_with_verify(runtime, paths, package, &spec, &tarball_bytes).await
}

/// Add a dist tarball and check the copy Bun made against the tarball.
///
/// Bun's exit status is not trusted: it reports success over a copy missing a
/// file and exits 1 over a copy it could not make. A copy that differs is
/// dropped and the add retried once; a second failure unpacks the verified
/// tarball directly (dependency-free packages only) and lets Bun register
/// that. A complete copy is the success criterion, but Bun's own error is
/// still returned when there is one, so an unrelated failure is not hidden.
async fn add_dist_tarball_with_verify(
    runtime: &BunRuntime,
    paths: &PluginPaths,
    package: &str,
    spec: &str,
    tarball_bytes: &[u8],
) -> Result<(), String> {
    let packages_dir = paths.packages_dir();
    let installed_copy = packages_dir.join("node_modules").join(package);

    let add_result = run_bun_add(runtime, paths, spec).await;
    let first_copy_error =
        match dist::verify_installed_dist_copy(&packages_dir, package, tarball_bytes) {
            Ok(()) => return add_result,
            Err(error) => error,
        };

    dist::remove_tree_force(&installed_copy);
    tokio::time::sleep(DIST_ADD_RETRY_DELAY).await;
    let retry_result = run_bun_add(runtime, paths, spec).await;
    let retry_copy_error =
        match dist::verify_installed_dist_copy(&packages_dir, package, tarball_bytes) {
            Ok(()) => return retry_result,
            Err(error) => error,
        };

    match dist::unpack_verified_dist_tarball(&packages_dir, package, tarball_bytes) {
        Ok(()) => {
            let final_result = run_bun_add(runtime, paths, spec).await;
            if dist::verify_installed_dist_copy(&packages_dir, package, tarball_bytes).is_ok() {
                log::info!(
                    "Installed {package} from the verified dist tarball after Bun failed to copy it"
                );
                return final_result;
            }
            Err(format!(
                "bun add {spec} left an incomplete copy of {package} at '{}': the first copy differed ({first_copy_error}), the retry differed ({retry_copy_error}), and even a direct unpack did not verify. bun said: {}",
                installed_copy.display(),
                describe_bun_add_errors(&[&add_result, &retry_result, &final_result])
            ))
        }
        Err(unpack_error) => Err(format!(
            "bun add {spec} left an incomplete copy of {package} at '{}': the first copy differed ({first_copy_error}), the retry differed ({retry_copy_error}); unpacking the verified tarball directly also failed: {unpack_error}. bun said: {}",
            installed_copy.display(),
            describe_bun_add_errors(&[&add_result, &retry_result])
        )),
    }
}

/// Every distinct error Bun printed, in the order the attempts produced them.
fn describe_bun_add_errors(results: &[&Result<(), String>]) -> String {
    let mut messages: Vec<&str> = Vec::new();
    for result in results {
        if let Err(message) = result {
            if !messages.contains(&message.as_str()) {
                messages.push(message);
            }
        }
    }
    if messages.is_empty() {
        "bun reported no error".to_string()
    } else {
        messages.join("; ")
    }
}

/// The tarball spec recorded by `bun add`: relative to the workspace with
/// forward slashes and an explicit `./`, so the dependency entry is portable.
fn dist_install_spec(paths: &PluginPaths, tarball: &Path) -> Result<String, String> {
    let relative = tarball.strip_prefix(paths.packages_dir()).map_err(|_| {
        format!(
            "Dist tarball '{}' is outside the plugin packages directory",
            tarball.display()
        )
    })?;
    let relative = relative.to_string_lossy().replace('\\', "/");
    Ok(format!("./{relative}"))
}

/// Whether `packages/package.json` already points `package` at a local
/// tarball other than the one about to be installed.
fn package_has_different_local_tarball_dep(
    packages_dir: &Path,
    package: &str,
    expected_spec: &str,
) -> bool {
    let Ok(bytes) = fs::read(packages_dir.join("package.json")) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(current) = value
        .get("dependencies")
        .and_then(|dependencies| dependencies.get(package))
        .and_then(Value::as_str)
    else {
        return false;
    };
    is_local_tarball_spec(current)
        && normalize_local_tarball_spec(current) != normalize_local_tarball_spec(expected_spec)
}

/// A locally installed `.tgz` (relative path, `file:` form or absolute path),
/// as opposed to a semver range or a remote URL.
fn is_local_tarball_spec(spec: &str) -> bool {
    let lower = spec.trim().replace('\\', "/").to_ascii_lowercase();
    let path = lower.strip_prefix("file:").unwrap_or(&lower);
    path.ends_with(".tgz")
        && !path.contains("://")
        && (path.starts_with("./")
            || path.starts_with("../")
            || path.starts_with('/')
            || is_drive_path(path)
            || path.starts_with(".dist-tarballs/"))
}

/// The same local tarball spec regardless of `file:`, `./` and slash
/// spelling, so Bun rewriting the recorded path does not look like a change.
fn normalize_local_tarball_spec(spec: &str) -> String {
    let mut normalized = spec.trim().replace('\\', "/").to_ascii_lowercase();
    if let Some(rest) = normalized.strip_prefix("file:") {
        normalized = rest.to_string();
    }
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    normalized
}

fn summarize_command_output(stdout: &[u8], stderr: &[u8]) -> String {
    let mut combined = String::from_utf8_lossy(stdout).trim().to_string();
    let errors = String::from_utf8_lossy(stderr).trim().to_string();
    if !errors.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&errors);
    }
    let mut summary: String = combined
        .chars()
        .rev()
        .take(2000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if summary.is_empty() {
        summary = "bun exited without output".to_string();
    }
    summary
}

fn installed_package_name_for_spec(packages_dir: &Path, spec: &str) -> Result<String, String> {
    let package_json_path = packages_dir.join("package.json");
    let bytes = fs::read(&package_json_path).map_err(|error| {
        format!(
            "Failed to read '{}' after bun add: {error}",
            package_json_path.display()
        )
    })?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid package.json at '{}' after bun add: {error}",
            package_json_path.display()
        )
    })?;
    if let Some(dependencies) = value.get("dependencies").and_then(Value::as_object) {
        for (name, dependency_spec) in dependencies {
            if dependency_spec.as_str() == Some(spec) {
                return Ok(name.clone());
            }
        }
    }
    Err(format!(
        "bun installed {spec} but plugins/packages/package.json does not list it"
    ))
}

/// Where an installed record's package lives on disk: the user's own path for
/// a local plugin, the materialised directory under `builtin-plugins` for an
/// official plugin, the Bun workspace for npm/GitHub packages.
pub fn plugin_target_path(paths: &PluginPaths, record: &InstalledPluginRecord) -> PathBuf {
    if record.source_type == "builtin" {
        super::builtin_plugins::builtin_plugin_dir_for_record(paths, record)
    } else if record.source_type == "local" {
        PathBuf::from(&record.local_path)
    } else if record.source_type == "git" {
        paths.git_plugin_dir(&record.package_name)
    } else {
        paths
            .packages_dir()
            .join("node_modules")
            .join(&record.package_name)
    }
}

fn target_path(paths: &PluginPaths, record: &InstalledPluginRecord) -> PathBuf {
    plugin_target_path(paths, record)
}

fn record_from_inspection(
    id: String,
    spec: String,
    source_type: &str,
    market_id: Option<String>,
    local_path: String,
    inspection: PackageInspection,
) -> InstalledPluginRecord {
    InstalledPluginRecord {
        id,
        spec,
        package_name: inspection.package_name,
        display_name: inspection.display_name,
        version: inspection.version,
        kind: inspection.kind,
        enabled: true,
        source_type: source_type.to_string(),
        market_id,
        local_path,
        middleware_entry: inspection.middleware_entry,
        has_provider_entry: inspection.has_provider_entry,
        providers: inspection.providers,
        provider_risks: inspection.provider_risks,
        local_folder_providers: inspection.local_folder_providers,
        pages: inspection.pages,
        actions: inspection.actions,
        panels: inspection.panels,
        readers: inspection.readers,
        tabs: inspection.tabs,
        gateway_widgets: inspection.gateway_widgets,
        tray: inspection.tray,
        tasks: inspection.tasks,
        fs_roots: inspection.fs_roots,
        net_allow_hosts: inspection.net_allow_hosts,
        permissions: inspection.permissions,
        page_csp: inspection.page_csp,
        contributions: inspection.contributions,
        privacy_rules: inspection.privacy_rules,
        options: inspection.options,
        summary: inspection.summary,
        icon: inspection.icon,
        ..InstalledPluginRecord::default()
    }
}

/// Why an installed package cannot be used, naming the capabilities it does
/// declare instead of the generic "not a plugin" message.
pub(super) fn unknown_plugin_error(label: &str, inspection: &PackageInspection) -> String {
    let unsupported = &inspection.contributions.unsupported_features;
    if unsupported.is_empty() {
        format!(
            "{label} is not a plugin: its package.json names no main/exports and it has no middleware file"
        )
    } else {
        format!(
            "{label} only declares plugin capabilities this version does not support yet: {}",
            unsupported.join(", ")
        )
    }
}

/// Where an installed npm/GitHub package lives in the Bun workspace, refusing
/// names that could escape `node_modules`.
fn workspace_package_dir(paths: &PluginPaths, package_name: &str) -> Result<PathBuf, String> {
    if !market::is_valid_package_name(package_name) {
        return Err(format!("Invalid installed package name '{package_name}'"));
    }
    Ok(paths.packages_dir().join("node_modules").join(package_name))
}

fn platform_unsupported_package_error(package_name: &str, target: &Path, state: &str) -> String {
    format!(
        "Package '{package_name}' is not supported on this platform: bun add reported success but '{}' is {state}. The package may declare an \"os\" or \"cpu\" restriction that excludes this system",
        target.display()
    )
}

/// Check that `bun add` actually left a usable plugin package in
/// `node_modules/<package_name>`.
///
/// Bun exits successfully when it skips a package because its `os`/`cpu`
/// field excludes the current platform, leaving no directory behind; that case
/// gets a clear platform message instead of a raw "failed to read" error.
fn validate_installed_plugin_package(
    paths: &PluginPaths,
    package_name: &str,
) -> Result<PackageInspection, String> {
    let target = workspace_package_dir(paths, package_name)?;
    let mut entries = match fs::read_dir(&target) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(platform_unsupported_package_error(
                package_name,
                &target,
                "missing",
            ));
        }
        Err(error) => {
            return Err(format!(
                "Failed to read the installed package directory '{}': {error}",
                target.display()
            ));
        }
    };
    if entries.next().is_none() {
        return Err(platform_unsupported_package_error(
            package_name,
            &target,
            "empty",
        ));
    }
    let inspection = inspect_installed_package(&target)?;
    if inspection.kind == PluginKind::Unknown {
        return Err(unknown_plugin_error(package_name, &inspection));
    }
    Ok(inspection)
}

/// Undo a `bun add` whose installed package failed post-install validation:
/// restore the workspace files and remove the residual package directory.
fn rollback_failed_workspace_install(
    snapshot: &WorkspaceDepsSnapshot,
    paths: &PluginPaths,
    package_name: Option<&str>,
) {
    rollback_workspace(snapshot);
    let Some(package_name) = package_name else {
        return;
    };
    let Ok(target) = workspace_package_dir(paths, package_name) else {
        return;
    };
    if target.is_dir() {
        if let Err(error) = remove_directory_with_retry(&target) {
            log::warn!(
                "Failed to remove the residual package directory '{}' after rolling back a failed install: {error}",
                target.display()
            );
        }
    }
}

/// Validate a package installed into the Bun workspace, rolling the workspace
/// back when validation fails for any reason (missing/empty directory on an
/// unsupported platform, unreadable or unsupported plugin, or a package name
/// that could not be resolved).
fn finalize_workspace_package_install(
    paths: &PluginPaths,
    snapshot: &WorkspaceDepsSnapshot,
    package_name: Result<String, String>,
) -> Result<(String, PackageInspection), String> {
    let cleanup_name = match &package_name {
        Ok(name) => Some(name.clone()),
        Err(_) => None,
    };
    let result = package_name.and_then(|package_name| {
        let inspection = validate_installed_plugin_package(paths, &package_name)?;
        Ok((package_name, inspection))
    });
    if result.is_err() {
        rollback_failed_workspace_install(snapshot, paths, cleanup_name.as_deref());
    }
    result
}

/// Check that an install really moved the plugin to the version the update
/// targeted.
///
/// An install can report success while leaving the old copy in place (a lock
/// that kept the previous dist tarball, an incomplete Bun copy). Writing the
/// new record anyway would show a version the files do not have, so the
/// caller restores the original record when this fails. A version that parses
/// as equal or newer passes; an unparseable non-empty version is accepted,
/// because refusing it would block sources whose versions are not semver.
pub(super) fn verify_updated_version(
    installed_version: &str,
    expected_version: &str,
) -> Result<(), String> {
    if installed_version.trim().is_empty() {
        return Err(format!(
            "The installed plugin reports no version; expected at least {expected_version}"
        ));
    }
    if is_newer_version(installed_version, expected_version) {
        return Err(format!(
            "The plugin is still at {installed_version}; {expected_version} was expected"
        ));
    }
    Ok(())
}

/// The dependency specifier `packages/package.json` records for `package_name`.
fn workspace_dependency_spec(packages_dir: &Path, package_name: &str) -> Option<String> {
    let bytes = fs::read(packages_dir.join("package.json")).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("dependencies")
        .and_then(Value::as_object)
        .and_then(|dependencies| dependencies.get(package_name))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Whether `packages/package.json` already depends on `package_name` with
/// exactly `spec` — the shape `bun update <package>` refreshes in place.
fn workspace_has_matching_dependency(packages_dir: &Path, package_name: &str, spec: &str) -> bool {
    let package_name = package_name.trim();
    !package_name.is_empty()
        && workspace_dependency_spec(packages_dir, package_name).as_deref() == Some(spec.trim())
}

/// Validate a Git plugin updated in place and verify it reached the targeted
/// version before anything is written to the database.
///
/// `finalize_workspace_package_install` already rolls the workspace back when
/// the installed copy is unusable; a stale copy that still reports an older
/// version gets the same rollback here so `package.json` / `bun.lock` keep
/// describing the old version alongside the untouched database record.
fn finalize_git_update(
    paths: &PluginPaths,
    snapshot: &WorkspaceDepsSnapshot,
    package_name: Result<String, String>,
    expected_version: Option<&str>,
) -> Result<(String, PackageInspection), String> {
    let (package_name, inspection) =
        finalize_workspace_package_install(paths, snapshot, package_name)?;
    if let Some(expected) = expected_version {
        if let Err(error) = verify_updated_version(&inspection.version, expected) {
            rollback_workspace(snapshot);
            return Err(error);
        }
    }
    Ok((package_name, inspection))
}

/// Install one plugin and persist its record. Reinstalling the same package
/// replaces the record in place, preserving `enabled` and user options.
/// Resolve a community short or display name (`WorkBuddy`, `Qoder`) from the
/// cached market listings. Only a value that is not a local path and did not
/// parse as a real spec reaches this helper, so ordinary npm package names are
/// never rewritten.
fn resolve_community_short_name(
    db: &SqliteDbState,
    paths: &PluginPaths,
    spec: &str,
) -> Result<Option<PluginSource>, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || looks_like_local_path(trimmed) {
        return Ok(None);
    }
    if parse_source(trimmed).is_ok() {
        return Ok(None);
    }
    let listings = cached_market_listings_for_resolution(db, paths);
    let Some(resolved) = market::resolve_community_listing_spec(&listings, trimmed)? else {
        return Ok(None);
    };
    parse_source(&resolved).map(Some)
}

fn cached_market_listings_for_resolution(
    db: &SqliteDbState,
    paths: &PluginPaths,
) -> Vec<market::MarketListing> {
    let sources = store::list_market_sources(db).unwrap_or_default();
    let builtin_enabled = sources
        .iter()
        .any(|source| source.id == market::BUILTIN_MARKET_ID && source.enabled);
    let mut listings = Vec::new();
    let mut seen_packages = HashSet::new();
    for source in sources.iter().filter(|source| source.enabled) {
        let Some(cached) = market::read_market_cache(paths, &source.id) else {
            continue;
        };
        for listing in cached {
            if seen_packages.insert(listing.package.clone()) {
                listings.push(listing);
            }
        }
    }
    if builtin_enabled {
        for listing in market::fallback_market_listings() {
            if seen_packages.insert(listing.package.clone()) {
                listings.push(listing);
            }
        }
    }
    listings
}

pub async fn install_plugin(
    db: &SqliteDbState,
    paths: &PluginPaths,
    runtime: &BunRuntime,
    client: Option<&reqwest::Client>,
    spec: &str,
    market_id: Option<String>,
) -> Result<InstalledPluginRecord, String> {
    install_plugin_with_options(db, paths, runtime, client, spec, market_id, None, None).await
}

/// Same as [`install_plugin`], with an optional hook to release Windows file
/// handles right before an existing Git plugin directory is replaced, and an
/// optional application proxy URL for Git commands.
#[allow(clippy::too_many_arguments)]
pub async fn install_plugin_with_options(
    db: &SqliteDbState,
    paths: &PluginPaths,
    runtime: &BunRuntime,
    client: Option<&reqwest::Client>,
    spec: &str,
    market_id: Option<String>,
    before_replace: Option<BeforeReplaceHook>,
    proxy_url: Option<&str>,
) -> Result<InstalledPluginRecord, String> {
    let source = match parse_source(spec) {
        Ok(source) => source,
        Err(parse_error) => match resolve_community_short_name(db, paths, spec)? {
            Some(source) => source,
            None => return Err(parse_error),
        },
    };
    let market_id = market_id.filter(|value| !value.trim().is_empty());
    let mirror = dist::configured_github_mirror(db);

    if let PluginSource::GitSubdir {
        clone_url,
        reference,
        subdir,
        ..
    } = &source
    {
        return install_git_subdir_plugin(
            db,
            paths,
            runtime,
            &source,
            clone_url.as_str(),
            reference.as_deref(),
            subdir.as_str(),
            market_id,
            before_replace,
            proxy_url,
        )
        .await;
    }

    let (id, inspection, source_type, local_path) = match &source {
        PluginSource::Local { path, .. } => {
            let inspection = inspect_installed_package(path)?;
            if inspection.kind == PluginKind::Unknown {
                let label = path.display().to_string();
                return Err(unknown_plugin_error(&label, &inspection));
            }
            (
                path.to_string_lossy().to_string(),
                inspection,
                "local",
                path.to_string_lossy().to_string(),
            )
        }
        PluginSource::Builtin { id, spec } => {
            let def = super::builtin_plugins::find_builtin_plugin(id)
                .ok_or_else(|| format!("Unknown built-in plugin '{spec}'"))?;
            let dir = super::builtin_plugins::materialize_builtin_plugin(paths, def)?;
            let inspection = inspect_installed_package(&dir)?;
            if inspection.kind == PluginKind::Unknown {
                return Err(unknown_plugin_error(spec, &inspection));
            }
            (
                def.spec.to_string(),
                inspection,
                "builtin",
                String::new(),
            )
        }
        PluginSource::Npm { .. } | PluginSource::Github { .. } | PluginSource::Git { .. } => {
            // Hold the pre-install workspace bytes until the package has
            // passed inspection: `bun add` can report success while leaving
            // nothing (platform mismatch) or a package this version rejects,
            // and either way its dependency/lock residue must be rolled back.
            let bun_spec = source.spec();
            let snapshot = WorkspaceDepsSnapshot::capture(&paths.packages_dir());
            install_package_with_bun_with_mirror(
                runtime,
                paths,
                client,
                bun_spec,
                mirror.as_deref(),
            )
            .await?;
            let package_name = match &source {
                PluginSource::Npm { package_name, .. } => Ok(package_name.clone()),
                _ => installed_package_name_for_spec(&paths.packages_dir(), bun_spec),
            };
            let (package_name, inspection) =
                finalize_workspace_package_install(paths, &snapshot, package_name)?;
            (
                package_name,
                inspection,
                source.source_type(),
                String::new(),
            )
        }
        PluginSource::GitSubdir { .. } => unreachable!("Git subdirectory sources are handled above"),
    };

    let previous = store::get_installed_plugin(db, &id)?;
    let record = finalize_installed_plugin(
        db,
        paths,
        id,
        source.spec().to_string(),
        source_type,
        market_id,
        local_path,
        inspection,
    )?;
    if let Some(previous) = previous {
        if previous.source_type != record.source_type {
            if previous.source_type == "git" {
                if let Some(hook) = before_replace.as_ref() {
                    hook(Some(previous.id.clone())).await;
                }
            }
            if let Err(error) =
                cleanup_previous_source_after_switch(paths, runtime, &previous, &record.source_type)
                    .await
            {
                log::warn!(
                    "Failed to clean up the previous source of plugin '{}': {error}",
                    record.id
                );
            }
        }
    }
    Ok(record)
}

#[allow(clippy::too_many_arguments)]
async fn install_git_subdir_plugin(
    db: &SqliteDbState,
    paths: &PluginPaths,
    runtime: &BunRuntime,
    source: &PluginSource,
    clone_url: &str,
    reference: Option<&str>,
    subdir: &str,
    market_id: Option<String>,
    before_replace: Option<BeforeReplaceHook>,
    proxy_url: Option<&str>,
) -> Result<InstalledPluginRecord, String> {
    let options = git_plugin::GitCloneOptions {
        clone_url,
        reference,
        subdir,
        spec: source.spec(),
        proxy_url,
    };
    let staged = git_plugin::stage_git_plugin(paths, runtime, &options).await?;
    let package_name = staged.inspection.package_name.trim().to_string();
    if package_name.is_empty() {
        let _ = fs::remove_dir_all(&staged.staging_dir);
        return Err("The Git plugin package.json has no package name".to_string());
    }
    let previous = match store::get_installed_plugin(db, &package_name) {
        Ok(previous) => previous,
        Err(error) => {
            let _ = fs::remove_dir_all(&staged.staging_dir);
            return Err(error);
        }
    };
    let target_dir = paths.git_plugin_dir(&package_name);
    let commit_result = if previous.is_some() && !target_dir.exists() {
        // Switching from another source type to Git: the stale workspace or
        // local files still need their handles released even though there is
        // no Git target directory to rename aside yet.
        if let Some(hook) = before_replace.as_ref() {
            hook(Some(package_name.clone())).await;
        }
        git_plugin::commit_staged_git_plugin_dir(
            paths,
            &package_name,
            &staged.staging_dir,
            || async {},
        )
        .await
    } else {
        let hook = before_replace.clone();
        let hook_package_name = package_name.clone();
        git_plugin::commit_staged_git_plugin_dir(
            paths,
            &package_name,
            &staged.staging_dir,
            move || async move {
                if let Some(hook) = hook {
                    hook(Some(hook_package_name)).await;
                }
            },
        )
        .await
    };
    if let Err(error) = commit_result {
        let _ = fs::remove_dir_all(&staged.staging_dir);
        return Err(error);
    }
    let record = finalize_installed_plugin(
        db,
        paths,
        package_name,
        source.spec().to_string(),
        source.source_type(),
        market_id,
        String::new(),
        staged.inspection,
    )?;
    if let Some(previous) = previous {
        if previous.source_type != record.source_type {
            if let Err(error) =
                cleanup_previous_source_after_switch(paths, runtime, &previous, &record.source_type)
                    .await
            {
                log::warn!(
                    "Failed to clean up the previous source of plugin '{}': {error}",
                    record.id
                );
            }
        }
    }
    Ok(record)
}

/// Remove the previous source's files after one plugin moved between source
/// types: a former Bun workspace package is dropped from `packages/`, and a
/// former Git subdirectory plugin's materialised directory is deleted.
async fn cleanup_previous_source_after_switch(
    paths: &PluginPaths,
    runtime: &BunRuntime,
    previous: &InstalledPluginRecord,
    new_source_type: &str,
) -> Result<(), String> {
    if previous.source_type == new_source_type {
        return Ok(());
    }
    if previous.source_type == "git" {
        let directory = paths.git_plugin_dir(&previous.package_name);
        let root = paths.git_plugins_dir();
        if directory != root && directory.starts_with(&root) && directory.is_dir() {
            remove_directory_with_retry(&directory)?;
        }
        return Ok(());
    }
    // npm and GitHub plugins share the Bun workspace package. Switching between
    // them already replaced that package in place, so running the workspace
    // uninstall cleanup here would delete the newly installed plugin.
    if matches!(new_source_type, "npm" | "github") {
        return Ok(());
    }
    if matches!(previous.source_type.as_str(), "npm" | "github")
        && !previous.package_name.trim().is_empty()
    {
        let probe = runtime.probe().await;
        cleanup_uninstalled_plugin_package(paths, previous, probe.as_ref()).await?;
    }
    Ok(())
}

/// Install a package whose version is known to come from the official dist
/// branch, skipping the npm attempt the caller already knows would 404.
pub(super) async fn install_plugin_from_dist(
    db: &SqliteDbState,
    paths: &PluginPaths,
    runtime: &BunRuntime,
    client: &reqwest::Client,
    package: &str,
    version: &str,
    market_id: Option<String>,
) -> Result<InstalledPluginRecord, String> {
    let market_id = market_id.filter(|value| !value.trim().is_empty());
    let mirror = dist::configured_github_mirror(db);
    let snapshot = WorkspaceDepsSnapshot::capture(&paths.packages_dir());
    install_package_from_dist_direct_with_mirror(
        client,
        runtime,
        paths,
        package,
        Some(version),
        mirror.as_deref(),
    )
    .await?;
    let (package_name, inspection) =
        finalize_workspace_package_install(paths, &snapshot, Ok(package.to_string()))?;
    finalize_installed_plugin(
        db,
        paths,
        package_name,
        package.to_string(),
        "npm",
        market_id,
        String::new(),
        inspection,
    )
}

/// Refresh an installed Git/GitHub plugin from its saved spec.
///
/// `bun add` keeps the commit recorded in `bun.lock` when
/// `packages/package.json` already names the same spec, so an in-place upgrade
/// uses `bun update --ignore-scripts --no-cache <package>` instead. When the
/// dependency is missing or names a different specifier, the package is
/// removed and installed again through the normal spec path. Failures roll the
/// workspace dependency files back, and a version mismatch with
/// `expected_version` is rejected before the database record is written.
pub(super) async fn update_git_plugin(
    db: &SqliteDbState,
    paths: &PluginPaths,
    runtime: &BunRuntime,
    original: &InstalledPluginRecord,
    expected_version: Option<&str>,
) -> Result<InstalledPluginRecord, String> {
    ensure_packages_dir(paths)?;
    let packages_dir = paths.packages_dir();
    mend_package_json(&packages_dir)?;
    mend_dist_lock(runtime, paths).await;
    let snapshot = WorkspaceDepsSnapshot::capture(&packages_dir);

    let package_name = original.package_name.trim().to_string();
    let update_result =
        if workspace_has_matching_dependency(&packages_dir, &package_name, &original.spec) {
            run_bun_in_workspace(
                runtime,
                paths,
                &["update", "--ignore-scripts", "--no-cache", &package_name],
                &format!("bun update {package_name}"),
                BUN_UPDATE_TIMEOUT,
            )
            .await
        } else {
            if !package_name.is_empty()
                && workspace_dependency_spec(&packages_dir, &package_name).is_some()
            {
                if let Err(error) = run_bun_remove(runtime, paths, &package_name).await {
                    log::warn!("Failed to remove the previous dependency of {package_name}: {error}");
                }
            }
            let mirror = dist::configured_github_mirror(db);
            install_package_with_bun_with_mirror(
                runtime,
                paths,
                None,
                &original.spec,
                mirror.as_deref(),
            )
            .await
        };
    if let Err(error) = update_result {
        rollback_workspace(&snapshot);
        return Err(error);
    }

    let resolved_name = if package_name.is_empty() {
        installed_package_name_for_spec(&packages_dir, &original.spec)
    } else {
        Ok(package_name)
    };
    let (_, inspection) =
        finalize_git_update(paths, &snapshot, resolved_name, expected_version)?;
    finalize_installed_plugin(
        db,
        paths,
        original.id.clone(),
        original.spec.clone(),
        &original.source_type,
        original.market_id.clone(),
        String::new(),
        inspection,
    )
}

/// Build the installed record from an inspection and persist it, keeping the
/// user-owned fields of an existing record for the same package.
fn finalize_installed_plugin(
    db: &SqliteDbState,
    paths: &PluginPaths,
    id: String,
    spec: String,
    source_type: &str,
    market_id: Option<String>,
    local_path: String,
    inspection: PackageInspection,
) -> Result<InstalledPluginRecord, String> {
    let mut record =
        record_from_inspection(id, spec, source_type, market_id, local_path, inspection);

    // Keep user state across reinstalls.
    let existing = store::get_installed_plugin(db, &record.id)?;
    if let Some(existing) = &existing {
        record.enabled = existing.enabled;
        if record.options == empty_json_object() {
            record.options = existing.options.clone();
        }
        record.installed_at = existing.installed_at.clone();
        record.page_policy = existing.page_policy.clone();
        if PluginPageCspManifest::has_unapproved_additions(&existing.page_csp, &record.page_csp) {
            record.page_policy.allow_external_csp = false;
        }
    }
    let market_index = if missing_market_metadata(&record) {
        market::local_market_metadata_shared(paths)
    } else {
        Arc::new(HashMap::new())
    };
    let market_key = record.package_name.clone();
    fill_missing_metadata(
        &mut record,
        existing.as_ref(),
        market_index.get(&market_key),
    );

    store::upsert_installed_plugin(db, &record)
}

/// Whether a record still lacks metadata the package itself does not declare.
///
/// Providers only exist on provider-capable packages; page, extension,
/// middleware and agent packages have no provider list, so asking the local
/// market cache for them would re-read the multi-megabyte catalog on every
/// refresh for nothing.
fn missing_market_metadata(record: &InstalledPluginRecord) -> bool {
    let expects_providers = record.has_provider_entry
        || matches!(record.kind, PluginKind::Provider | PluginKind::Both);
    (expects_providers && record.providers.is_empty())
        || record.summary.is_empty()
        || record.icon.is_empty()
}

/// Fill metadata a package.json does not declare.
///
/// A plain OpenCode provider package has no `magpie` block, so its inspection
/// reports no providers, summary or icon. Overwriting the stored record with
/// that emptiness erased what an earlier inspection or the local market cache
/// had already established, which is why the installed card lost its channel
/// list. The previous record wins first (it may hold user-visible facts learned
/// from an older package revision), then locally cached market metadata.
fn fill_missing_metadata(
    record: &mut InstalledPluginRecord,
    previous: Option<&InstalledPluginRecord>,
    market_listing: Option<&market::MarketListing>,
) {
    if let Some(previous) = previous.filter(|previous| previous.package_name == record.package_name)
    {
        if record.providers.is_empty() {
            record.providers = previous.providers.clone();
        }
        if record.summary.is_empty() {
            record.summary = previous.summary.clone();
        }
        if record.icon.is_empty() {
            record.icon = previous.icon.clone();
        }
    }

    let Some(listing) = market_listing else {
        return;
    };
    if record.providers.is_empty() {
        record.providers = listing.providers.clone();
    }
    if record.summary.is_empty() {
        record.summary = listing.summary.clone();
    }
    if record.icon.is_empty() {
        record.icon = listing.icon.clone();
    }
}

/// Cheap stat fingerprint of one installed package plus the market cache
/// files it could consult. Matching this stamp lets the cached refresh return
/// the stored record without re-materialising or re-inspecting the package.
#[derive(Clone, Debug, PartialEq, Eq)]
struct InstalledPackageRefreshStamp {
    record_id: String,
    record_updated_at: String,
    source_type: String,
    target_is_dir: bool,
    target_len: u64,
    target_mtime: Option<SystemTime>,
    package_json_len: Option<u64>,
    package_json_mtime: Option<SystemTime>,
    market_fingerprint: Option<market::MarketCacheDirFingerprint>,
}

static INSTALLED_REFRESH_STAMPS: OnceLock<
    Mutex<HashMap<PathBuf, InstalledPackageRefreshStamp>>,
> = OnceLock::new();

fn installed_refresh_stamps() -> &'static Mutex<HashMap<PathBuf, InstalledPackageRefreshStamp>> {
    INSTALLED_REFRESH_STAMPS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop every cached installed-package refresh stamp. Called after a backup
/// restore replaces the database and files out from under the process.
pub fn clear_installed_refresh_cache() {
    if let Some(stamps) = INSTALLED_REFRESH_STAMPS.get() {
        stamps
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

fn installed_refresh_cache_key(target: &Path) -> PathBuf {
    fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf())
}

#[cfg(test)]
pub(crate) fn installed_refresh_cache_contains(target: &Path) -> bool {
    installed_refresh_stamps()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&installed_refresh_cache_key(target))
}

fn installed_refresh_stamp(
    record: &InstalledPluginRecord,
    target: &Path,
    paths: &PluginPaths,
) -> Option<InstalledPackageRefreshStamp> {
    let target_metadata = fs::metadata(target).ok()?;
    let target_is_dir = target_metadata.is_dir();
    let (package_json_len, package_json_mtime) = if target_is_dir {
        match fs::metadata(target.join("package.json")) {
            Ok(metadata) => (Some(metadata.len()), metadata.modified().ok()),
            Err(_) => (None, None),
        }
    } else {
        (None, None)
    };
    let market_fingerprint = if missing_market_metadata(record) {
        Some(market::local_market_metadata_fingerprint(paths))
    } else {
        None
    };
    Some(InstalledPackageRefreshStamp {
        record_id: record.id.clone(),
        record_updated_at: record.updated_at.clone(),
        source_type: record.source_type.clone(),
        target_is_dir,
        target_len: target_metadata.len(),
        target_mtime: target_metadata.modified().ok(),
        package_json_len,
        package_json_mtime,
        market_fingerprint,
    })
}

fn installed_refresh_stamp_matches(
    cache_key: &Path,
    stamp: &InstalledPackageRefreshStamp,
) -> bool {
    let stamps = installed_refresh_stamps()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    stamps
        .get(cache_key)
        .is_some_and(|cached| cached == stamp)
}

fn store_installed_refresh_stamp(
    cache_key: &Path,
    record: &InstalledPluginRecord,
    target: &Path,
    paths: &PluginPaths,
) {
    // Compute stat + market fingerprint before taking the global cache lock so
    // filesystem IO never blocks concurrent `plugins_list_installed` readers.
    let stamp = installed_refresh_stamp(record, target, paths);
    let mut stamps = installed_refresh_stamps()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(stamp) = stamp {
        if stamps.len() >= 256 && !stamps.contains_key(cache_key) {
            stamps.clear();
        }
        stamps.insert(cache_key.to_path_buf(), stamp);
    } else {
        stamps.remove(cache_key);
    }
}

fn remove_installed_refresh_stamp(cache_key: &Path) {
    installed_refresh_stamps()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(cache_key);
}

fn refresh_installed_plugins_inner(
    db: &SqliteDbState,
    paths: &PluginPaths,
    use_cache: bool,
) -> Result<Vec<InstalledPluginRecord>, String> {
    let records = store::list_installed_plugins(db)?;
    // Only touch the local market caches when some record actually needs them.
    let market_index = if records.iter().any(missing_market_metadata) {
        market::local_market_metadata_shared(paths)
    } else {
        Arc::new(HashMap::new())
    };
    let mut refreshed = Vec::with_capacity(records.len());
    for record in records {
        let target = target_path(paths, &record);
        let cache_key = installed_refresh_cache_key(&target);
        if use_cache && record.last_error.is_none() {
            if let Some(stamp) = installed_refresh_stamp(&record, &target, paths) {
                if installed_refresh_stamp_matches(&cache_key, &stamp) {
                    refreshed.push(record);
                    continue;
                }
            }
        }
        if record.source_type == "builtin" {
            if let Some(def) = super::builtin_plugins::find_builtin_plugin(&record.spec)
                .or_else(|| super::builtin_plugins::find_builtin_plugin(&record.id))
            {
                if let Err(error) = super::builtin_plugins::materialize_builtin_plugin(paths, def) {
                    log::warn!("Failed to restore built-in plugin '{}': {error}", record.spec);
                }
            }
        }
        let updated = match inspect_installed_package(&target) {
            Ok(inspection) => {
                let mut updated = InstalledPluginRecord {
                    package_name: inspection.package_name,
                    display_name: inspection.display_name,
                    version: inspection.version,
                    kind: inspection.kind,
                    middleware_entry: inspection.middleware_entry,
                    has_provider_entry: inspection.has_provider_entry,
                    providers: inspection.providers,
                    provider_risks: inspection.provider_risks,
                    local_folder_providers: inspection.local_folder_providers,
                    pages: inspection.pages,
                    actions: inspection.actions,
                    panels: inspection.panels,
                    readers: inspection.readers,
                    tabs: inspection.tabs,
                    gateway_widgets: inspection.gateway_widgets,
                    tray: inspection.tray,
                    tasks: inspection.tasks,
                    fs_roots: inspection.fs_roots,
                    net_allow_hosts: inspection.net_allow_hosts,
                    permissions: inspection.permissions,
                    contributions: inspection.contributions,
                    privacy_rules: inspection.privacy_rules,
                    summary: inspection.summary,
                    icon: inspection.icon,
                    last_error: None,
                    ..record.clone()
                };
                updated.page_csp = inspection.page_csp;
                updated.page_policy = record.page_policy.clone();
                if PluginPageCspManifest::has_unapproved_additions(
                    &record.page_csp,
                    &updated.page_csp,
                ) {
                    updated.page_policy.allow_external_csp = false;
                }
                let market_key = updated.package_name.clone();
                fill_missing_metadata(&mut updated, Some(&record), market_index.get(&market_key));
                updated
            }
            Err(error) => InstalledPluginRecord {
                last_error: Some(error),
                ..record.clone()
            },
        };
        let saved = if updated == record {
            record
        } else {
            store::upsert_installed_plugin(db, &updated)?
        };
        if saved.last_error.is_none() {
            store_installed_refresh_stamp(&cache_key, &saved, &target, paths);
        } else {
            remove_installed_refresh_stamp(&cache_key);
        }
        refreshed.push(saved);
    }
    Ok(refreshed)
}

/// Re-read every installed package and persist metadata changes. A package that
/// is missing or broken keeps its last-known fields and gains `lastError`.
///
/// Always re-inspects every package; list polling uses
/// [`refresh_installed_plugins_cached`] instead.
pub fn refresh_installed_plugins(
    db: &SqliteDbState,
    paths: &PluginPaths,
) -> Result<Vec<InstalledPluginRecord>, String> {
    refresh_installed_plugins_inner(db, paths, false)
}

/// Like [`refresh_installed_plugins`], but an installed package whose target
/// directory, `package.json` (and, while metadata is still missing, the market
/// cache files) is unchanged since the last successful refresh is returned from
/// the database without re-materialising or re-inspecting it.
pub fn refresh_installed_plugins_cached(
    db: &SqliteDbState,
    paths: &PluginPaths,
) -> Result<Vec<InstalledPluginRecord>, String> {
    refresh_installed_plugins_inner(db, paths, true)
}

/// The record of a plugin whose database row has already been deleted, so the
/// runtime can be stopped and the files removed without a reloaded host ever
/// seeing the departing plugin again.
pub struct PluginUninstall {
    record: InstalledPluginRecord,
}

/// Delete the installed record first and return what the file cleanup needs.
///
/// Removing the record before stopping the host and touching `node_modules`
/// means any Bun host that starts or reloads during the teardown already sees
/// a plugin list without this plugin.
pub fn prepare_plugin_uninstall(db: &SqliteDbState, id: &str) -> Result<PluginUninstall, String> {
    let Some(record) = store::get_installed_plugin(db, id)? else {
        return Err(format!("Plugin '{id}' is not installed"));
    };
    store::delete_installed_plugin(db, id)?;
    Ok(PluginUninstall { record })
}

fn workspace_has_dependencies(packages_dir: &Path) -> Result<bool, String> {
    let package_json = packages_dir.join("package.json");
    let bytes = match fs::read(&package_json) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "Failed to read '{}': {error}",
                package_json.display()
            ))
        }
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid package.json at '{}': {error}",
            package_json.display()
        )
    })?;
    Ok(value
        .get("dependencies")
        .and_then(Value::as_object)
        .is_some_and(|dependencies| !dependencies.is_empty()))
}

/// Edit `packages/package.json` to drop one dependency without Bun, used when
/// no Bun executable is available or `bun remove` failed. Mirrors the
/// fallback edit in Magpie's `leftover.go`.
fn drop_workspace_dependency(packages_dir: &Path, package_name: &str) -> Result<bool, String> {
    let package_json = packages_dir.join("package.json");
    let bytes = match fs::read(&package_json) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "Failed to read '{}': {error}",
                package_json.display()
            ))
        }
    };
    let mut value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid package.json at '{}': {error}",
            package_json.display()
        )
    })?;
    let Some(dependencies) = value.get_mut("dependencies").and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    if dependencies.remove(package_name).is_none() {
        return Ok(false);
    }
    let mut serialized = serde_json::to_vec_pretty(&value)
        .map_err(|error| format!("Failed to serialize '{}': {error}", package_json.display()))?;
    serialized.push(b'\n');
    write_atomic(&package_json, &serialized)?;
    Ok(true)
}

fn prune_empty_scope_directories(node_modules: &Path) {
    let Ok(entries) = fs::read_dir(node_modules) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with('@') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            // `remove_dir` only deletes an empty directory, so a scope folder
            // that still holds another plugin's package is left untouched.
            let _ = fs::remove_dir(&path);
        }
    }
}

/// Magpie `leftover.go` `dropDeps`: after one package was removed from the
/// workspace, either wipe `node_modules` and the lockfile when no dependency
/// remains, or re-run `bun install --ignore-scripts` to prune orphaned
/// entries while keeping the dependencies other plugins still need.
async fn drop_workspace_dependencies(
    paths: &PluginPaths,
    probe: Option<&BunProbe>,
) -> Result<(), String> {
    let packages_dir = paths.packages_dir();
    if !packages_dir.is_dir() {
        return Ok(());
    }
    if !workspace_has_dependencies(&packages_dir)? {
        let node_modules = packages_dir.join("node_modules");
        if node_modules.exists() {
            remove_directory_with_retry(&node_modules)?;
        }
        for lock_name in ["bun.lock", "bun.lockb"] {
            remove_file_with_retry(&packages_dir.join(lock_name))?;
        }
        return Ok(());
    }
    prune_empty_scope_directories(&packages_dir.join("node_modules"));
    let Some(bun) = probe else {
        log::info!(
            "Bun is unavailable; leaving the remaining plugin workspace dependencies in place after removing the package"
        );
        return Ok(());
    };
    match run_bun_command_in_workspace(
        &packages_dir,
        &bun.path,
        &["install", "--ignore-scripts"],
        "bun install --ignore-scripts",
        BUN_UPDATE_TIMEOUT,
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(error) => {
            // The removed package directory is already gone; a failed prune
            // only leaves unreferenced entries behind, so report it without
            // deleting dependencies other plugins still need.
            log::warn!(
                "Failed to prune the plugin workspace with bun install --ignore-scripts after uninstall: {error}"
            );
            Ok(())
        }
    }
}

/// Remove a plugin's files after its record has been deleted.
///
/// Local records are referenced in place and only unlinked; built-in plugins
/// and Git subdirectory plugins only drop their owned materialised directory;
/// npm/GitHub packages are removed from the Bun workspace. Uninstalling never
/// downloads Bun: only an already-probed runtime is used.
pub async fn uninstall_plugin(
    paths: &PluginPaths,
    runtime: &BunRuntime,
    uninstall: PluginUninstall,
) -> Result<(), String> {
    let record = uninstall.record;
    if record.source_type == "builtin" {
        let dir = super::builtin_plugins::builtin_plugin_dir_for_record(paths, &record);
        let root = paths.builtin_plugins_dir();
        if dir != root && dir.starts_with(&root) && dir.is_dir() {
            remove_directory_with_retry(&dir)?;
        }
        return Ok(());
    }
    if record.source_type == "git" {
        let directory = paths.git_plugin_dir(&record.package_name);
        let root = paths.git_plugins_dir();
        if directory != root && directory.starts_with(&root) && directory.is_dir() {
            remove_directory_with_retry(&directory)?;
        }
        return Ok(());
    }
    if record.source_type == "local" || record.package_name.is_empty() {
        return Ok(());
    }
    let probe = runtime.probe().await;
    cleanup_uninstalled_plugin_package(paths, &record, probe.as_ref()).await
}

async fn cleanup_uninstalled_plugin_package(
    paths: &PluginPaths,
    record: &InstalledPluginRecord,
    probe: Option<&BunProbe>,
) -> Result<(), String> {
    let packages_dir = paths.packages_dir();
    let mut cleanup_errors: Vec<String> = Vec::new();

    let removed_with_bun = match probe {
        Some(bun) if packages_dir.is_dir() => {
            let summary = format!("bun remove {}", record.package_name);
            match run_bun_command_in_workspace(
                &packages_dir,
                &bun.path,
                &["remove", &record.package_name],
                &summary,
                BUN_REMOVE_TIMEOUT,
            )
            .await
            {
                Ok(()) => true,
                Err(error) => {
                    log::warn!(
                        "bun remove {} failed during uninstall; dropping the dependency directly: {error}",
                        record.package_name
                    );
                    false
                }
            }
        }
        _ => false,
    };
    if !removed_with_bun && packages_dir.is_dir() {
        if let Err(error) = drop_workspace_dependency(&packages_dir, &record.package_name) {
            let message = format!(
                "Failed to drop {} from the plugin workspace package.json: {error}",
                record.package_name
            );
            log::warn!("{message}");
            cleanup_errors.push(message);
        }
    }

    let target = match workspace_package_dir(paths, &record.package_name) {
        Ok(target) => Some(target),
        Err(error) => {
            log::warn!("{error}");
            cleanup_errors.push(error);
            None
        }
    };
    if let Some(target) = target {
        if target.is_dir() {
            if let Err(error) = remove_directory_with_retry(&target) {
                let message = format!(
                    "Failed to remove plugin package directory '{}': {error}",
                    target.display()
                );
                log::warn!("{message}");
                cleanup_errors.push(message);
            }
        }
    }

    if let Err(error) = drop_workspace_dependencies(paths, probe).await {
        let message = format!("Failed to clean up the plugin workspace after uninstall: {error}");
        log::warn!("{message}");
        cleanup_errors.push(message);
    }
    // The removed dependency may have been the last reference to a dist
    // tarball; a later install must not leave it behind.
    dist::prune_unused_tarballs(paths);

    if cleanup_errors.is_empty() {
        Ok(())
    } else {
        Err(cleanup_errors.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::git_plugin::test_support::GitRepoFixture;
    use crate::plugins::types::PluginPagePolicy;

    fn write_package(dir: &Path, package_json: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("package.json"), package_json).unwrap();
    }

    #[test]
    fn recognizes_provider_middleware_and_both_packages() {
        let root = tempfile::tempdir().unwrap();

        let provider = root.path().join("provider");
        write_package(
            &provider,
            r#"{"name":"provider-demo","version":"1.2.3","description":"A provider","main":"index.js","magpie":{"icon":"demo","providers":["demo"]}}"#,
        );
        let inspection = inspect_installed_package(&provider).unwrap();
        assert_eq!(inspection.kind, PluginKind::Provider);
        assert_eq!(inspection.package_name, "provider-demo");
        assert_eq!(inspection.version, "1.2.3");
        assert!(inspection.has_provider_entry);
        assert_eq!(inspection.providers, vec!["demo"]);

        let middleware = root.path().join("middleware");
        write_package(
            &middleware,
            r#"{"name":"middleware-demo","version":"1.0.0","magpie":{"middleware":"entry.middleware.js","options":{"mode":"on"}}}"#,
        );
        fs::write(middleware.join("entry.middleware.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&middleware).unwrap();
        assert_eq!(inspection.kind, PluginKind::Middleware);
        assert_eq!(inspection.middleware_entry, "entry.middleware.js");
        assert_eq!(inspection.options["mode"], "on");

        let both = root.path().join("both");
        write_package(
            &both,
            r#"{"name":"both-demo","main":"index.js","magpie":{"gateway":true}}"#,
        );
        fs::write(both.join("both.middleware.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&both).unwrap();
        assert_eq!(inspection.kind, PluginKind::Both);
        assert_eq!(inspection.middleware_entry, "both.middleware.js");

        let unknown = root.path().join("unknown");
        write_package(&unknown, r#"{"name":"utility","bin":{"tool":"cli.js"}}"#);
        assert_eq!(
            inspect_installed_package(&unknown).unwrap().kind,
            PluginKind::Unknown
        );
    }

    #[test]
    fn package_icon_embeds_an_image_inside_the_package() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("icon-file");
        write_package(
            &dir,
            r#"{
                "name": "icon-file",
                "aiToolbox": {
                    "icon": "assets/logo.png",
                    "tabs": [{ "id": "board", "title": "Board", "entry": "tab/index.html" }]
                }
            }"#,
        );
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("assets/logo.png"), b"\x89PNG fake bytes").unwrap();
        fs::create_dir_all(dir.join("tab")).unwrap();
        fs::write(dir.join("tab/index.html"), "<html></html>").unwrap();

        let inspection = inspect_installed_package(&dir).unwrap();
        assert!(
            inspection.icon.starts_with("data:image/png;base64,"),
            "{}",
            inspection.icon
        );

        // A brand name is not a path: it stays exactly as declared.
        let brand = root.path().join("icon-brand");
        write_package(
            &brand,
            r#"{
                "name": "icon-brand",
                "aiToolbox": {
                    "icon": "deepseek",
                    "tabs": [{ "id": "brand", "entry": "tab/index.html" }]
                }
            }"#,
        );
        fs::create_dir_all(brand.join("tab")).unwrap();
        fs::write(brand.join("tab/index.html"), "<html></html>").unwrap();
        assert_eq!(inspect_installed_package(&brand).unwrap().icon, "deepseek");
    }

    #[test]
    fn package_icon_falls_back_to_the_first_tab_icon() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("icon-by-tab");
        write_package(
            &dir,
            r#"{
                "name": "icon-by-tab",
                "aiToolbox": {
                    "tabs": [{
                        "id": "board",
                        "title": "Board",
                        "entry": "tab/index.html",
                        "icon": "tab/icon.svg"
                    }]
                }
            }"#,
        );
        fs::create_dir_all(dir.join("tab")).unwrap();
        fs::write(dir.join("tab/index.html"), "<html></html>").unwrap();
        fs::write(dir.join("tab/icon.svg"), "<svg></svg>").unwrap();

        let inspection = inspect_installed_package(&dir).unwrap();
        assert!(
            inspection.icon.starts_with("data:image/svg+xml;base64,"),
            "{}",
            inspection.icon
        );
    }

    #[test]
    fn package_icon_never_reads_outside_the_package() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("icon-escape");
        write_package(
            &dir,
            r#"{
                "name": "icon-escape",
                "aiToolbox": {
                    "icon": "../secret.png",
                    "tabs": [{ "id": "board", "entry": "tab/index.html" }]
                }
            }"#,
        );
        fs::create_dir_all(dir.join("tab")).unwrap();
        fs::write(dir.join("tab/index.html"), "<html></html>").unwrap();
        fs::write(root.path().join("secret.png"), b"\x89PNG secret").unwrap();

        let inspection = inspect_installed_package(&dir).unwrap();
        // The escape is refused and the declaration is echoed unchanged: no
        // `data:` URL and no fallback that could leak another file.
        assert_eq!(inspection.icon, "../secret.png");
        assert!(!inspection.icon.starts_with("data:"));
    }

    #[test]
    fn tasks_only_packages_are_extensions_and_parse_their_tasks() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("task-demo");
        write_package(
            &dir,
            r#"{
                "name": "task-demo",
                "aiToolbox": {
                    "net": { "allowHosts": ["api.example.com", "*.example.org"] },
                    "permissions": ["tasks:notify"],
                    "tasks": [
                        {
                            "id": "daily-checkin",
                            "title": "Daily check-in",
                            "description": "Runs the check-in",
                            "runner": "sandbox",
                            "entry": "tasks/checkin.js",
                            "defaultSchedule": { "kind": "cron", "expr": "0 9 * * *" },
                            "timeoutSecs": 90,
                            "fields": [{ "key": "account", "label": "Account", "type": "text" }],
                            "actions": [{ "id": "refresh", "label": "Refresh" }],
                            "statusFields": [{ "key": "balance", "label": "Balance" }]
                        },
                        {
                            "id": "board-refresh",
                            "title": "Board refresh",
                            "runner": "event",
                            "tabId": "board",
                            "defaultEnabled": false
                        }
                    ]
                }
            }"#,
        );
        fs::create_dir_all(dir.join("tasks")).unwrap();
        fs::write(
            dir.join("tasks/checkin.js"),
            "export function onSchedule() {}",
        )
        .unwrap();

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(inspection.contributions.has_tasks);
        assert!(inspection.is_page_only(), "pure tasks must never start Bun");
        assert_eq!(inspection.tasks.len(), 2);

        let task = &inspection.tasks[0];
        assert_eq!(task.id, "daily-checkin");
        assert_eq!(task.title, "Daily check-in");
        assert_eq!(task.runner, TaskRunner::Sandbox);
        assert_eq!(task.entry, "tasks/checkin.js");
        assert_eq!(task.timeout_secs, 90);
        assert_eq!(
            task.default_schedule,
            crate::plugins::tasks::types::TaskSchedule::Cron {
                expr: "0 9 * * *".to_string(),
                timezone: None,
            }
        );
        assert_eq!(task.fields.len(), 1);
        assert_eq!(task.actions.len(), 1);
        assert_eq!(task.status_fields.len(), 1);
        assert!(task.default_enabled);

        let event = &inspection.tasks[1];
        assert_eq!(event.runner, TaskRunner::Event);
        assert_eq!(event.tab_id.as_deref(), Some("board"));
        assert!(!event.default_enabled);
        assert_eq!(event.timeout_secs, DEFAULT_TIMEOUT_SECS);
    }

    #[test]
    fn invalid_task_declarations_are_skipped_or_named() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("task-bad");
        write_package(
            &dir,
            r#"{
                "name": "task-bad",
                "aiToolbox": {
                    "tasks": [
                        { "id": "Bad ID", "title": "x", "runner": "sandbox", "entry": "a.js" },
                        { "id": "no-entry", "runner": "sandbox" },
                        { "id": "escapes", "runner": "sandbox", "entry": "../evil.js" },
                        { "id": "wrong-suffix", "runner": "sandbox", "entry": "a.txt" },
                        { "id": "any-tab", "runner": "event" },
                        { "id": "dup", "runner": "host" },
                        { "id": "dup", "runner": "host" },
                        { "id": "fine", "runner": "host", "entry": "x.js", "defaultSchedule": { "kind": "interval", "minutes": 5 } }
                    ]
                }
            }"#,
        );
        fs::write(dir.join("a.js"), "1").unwrap();
        fs::write(dir.join("a.txt"), "1").unwrap();

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert_eq!(
            inspection
                .tasks
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            vec!["any-tab", "dup", "fine"]
        );
        assert_eq!(
            inspection.tasks[2].default_schedule,
            crate::plugins::tasks::types::TaskSchedule::Interval { minutes: 5 }
        );

        // A package whose only declaration is a bad task gets a named error.
        let invalid = root.path().join("only-bad-task");
        write_package(
            &invalid,
            r#"{"name":"only-bad-task","aiToolbox":{"tasks":[{"id":"no-entry","runner":"sandbox"}]}}"#,
        );
        let error = inspect_installed_package(&invalid).unwrap_err();
        assert!(error.contains("Invalid aiToolbox.tasks"), "{error}");
    }

    #[test]
    fn task_domains_allow_wildcard_and_normalize_entries() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("task-domains");
        write_package(
            &dir,
            r#"{
                "name": "task-domains",
                "aiToolbox": {
                    "tasks": [
                        { "id": "wildcard", "title": "Wildcard", "runner": "host", "domains": ["*"] },
                        {
                            "id": "scoped",
                            "title": "Scoped",
                            "runner": "host",
                            "domains": ["API.Example.com", "*.example.org", "api.example.com"]
                        }
                    ]
                }
            }"#,
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.tasks.len(), 2);
        assert_eq!(inspection.tasks[0].domains, vec!["*".to_string()]);
        assert_eq!(
            inspection.tasks[1].domains,
            vec!["api.example.com".to_string(), "*.example.org".to_string()]
        );

        let invalid = root.path().join("task-bad-domains");
        write_package(
            &invalid,
            r#"{"name":"task-bad-domains","aiToolbox":{"tasks":[
                {"id":"bad-domains","title":"Bad","runner":"host","domains":["not a domain"]}
            ]}}"#,
        );
        let error = inspect_installed_package(&invalid).unwrap_err();
        assert!(error.contains("task 'bad-domains' domains:"), "{error}");

        let too_many = root.path().join("task-many-domains");
        let domains: Vec<String> = (0..=MAX_TASK_DOMAINS)
            .map(|index| format!("\"host-{index}.example.com\""))
            .collect();
        write_package(
            &too_many,
            &format!(
                r#"{{"name":"task-many-domains","aiToolbox":{{"tasks":[
                    {{"id":"many-domains","title":"Many","runner":"host","domains":[{}]}}
                ]}}}}"#,
                domains.join(",")
            ),
        );
        let error = inspect_installed_package(&too_many).unwrap_err();
        assert!(
            error.contains("declares more than 64 network domains"),
            "{error}"
        );
    }

    #[test]
    fn task_password_fields_are_always_secret_without_default_values() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("task-password-fields");
        write_package(
            &dir,
            r#"{
                "name": "task-password-fields",
                "aiToolbox": {
                    "tasks": [
                        {
                            "id": "login",
                            "title": "Login",
                            "runner": "host",
                            "fields": [
                                {
                                    "key": "password",
                                    "label": "Password",
                                    "type": "password",
                                    "defaultValue": "must-be-dropped"
                                },
                                {
                                    "key": "token",
                                    "label": "Token",
                                    "type": "text",
                                    "secret": true,
                                    "defaultValue": "also-dropped"
                                },
                                {
                                    "key": "account",
                                    "label": "Account",
                                    "type": "text",
                                    "defaultValue": "alice"
                                }
                            ]
                        }
                    ]
                }
            }"#,
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        let fields = &inspection.tasks[0].fields;
        assert_eq!(fields.len(), 3);
        assert!(fields[0].secret, "password fields are always secret");
        assert!(fields[0].default_value.is_none());
        assert!(fields[1].secret);
        assert!(fields[1].default_value.is_none());
        assert!(!fields[2].secret);
        assert_eq!(fields[2].default_value, Some(serde_json::json!("alice")));
    }

    #[test]
    fn inspects_a_single_middleware_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("word-guard.middleware.js");
        fs::write(&path, "export default {}").unwrap();

        let inspection = inspect_installed_package(&path).unwrap();
        assert_eq!(inspection.kind, PluginKind::Middleware);
        assert_eq!(inspection.package_name, "word-guard");
        assert_eq!(inspection.display_name, "word-guard");
        assert_eq!(inspection.middleware_entry, "word-guard.middleware.js");
        assert!(!inspection.has_provider_entry);
    }

    #[test]
    fn rejects_single_files_that_are_not_middleware() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("plugin.js");
        fs::write(&path, "export default {}").unwrap();
        assert!(inspect_installed_package(&path).is_err());
    }

    #[test]
    fn detects_every_declared_capability_in_a_stable_order() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("kitchen-sink");
        fs::create_dir_all(dir.join("page")).unwrap();
        fs::write(dir.join("index.js"), "export default {}").unwrap();
        fs::write(dir.join("page").join("index.html"), "<html></html>").unwrap();
        write_package(
            &dir,
            r##"{
                "name": "kitchen-sink",
                "main": "index.js",
                "magpie": {
                    "hooks": "index.hooks.ts",
                    "panels": [{ "id": "panel" }],
                    "actions": [{ "id": "action" }],
                    "page": { "file": "page/index.html", "replaces": "settings" },
                    "agent": { "name": "demo" },
                    "privacyModels": { "command": "node", "args": ["serve"] }
                }
            }"##,
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        // A package that declares an agent is an Agent even when it also has
        // `main`, hooks and a page; the host entry stays flagged so Bun still
        // loads the module the agent needs.
        assert_eq!(inspection.kind, PluginKind::Agent);
        assert!(inspection.has_provider_entry);
        let contributions = &inspection.contributions;
        assert!(contributions.has_hooks);
        assert_eq!(contributions.hooks_entry, "index.hooks.ts");
        assert!(contributions.has_panels);
        assert!(contributions.has_actions);
        assert!(contributions.has_replaces);
        assert!(contributions.has_agent);
        assert!(contributions.has_privacy_models);
        assert_eq!(
            contributions.privacy_models,
            Some(PluginPrivacyModelsLauncher {
                command: "node".to_string(),
                args: vec!["serve".to_string()],
            })
        );
        // Hooks, panels, actions and a legal privacyModels launcher are wired.
        assert_eq!(contributions.unsupported_features, vec!["replaces"]);
    }

    #[test]
    fn privacy_models_accepts_only_a_command_object() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("privacy-models");
        write_package(
            &dir,
            r#"{
                "name": "privacy-models",
                "main": "index.js",
                "magpie": {
                    "privacyModels": {
                        "command": " node ",
                        "args": ["serve", "--stdio"],
                        "unknownLauncherField": true
                    }
                }
            }"#,
        );
        fs::write(dir.join("index.js"), "export default {}").unwrap();

        let contributions = inspect_installed_package(&dir).unwrap().contributions;
        assert!(contributions.has_privacy_models);
        assert_eq!(
            contributions.privacy_models,
            Some(PluginPrivacyModelsLauncher {
                command: "node".to_string(),
                args: vec!["serve".to_string(), "--stdio".to_string()],
            })
        );
        assert!(contributions.unsupported_features.is_empty());
    }

    #[test]
    fn privacy_models_launcher_args_default_to_empty() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("privacy-no-args");
        write_package(
            &dir,
            r#"{
                "name": "privacy-no-args",
                "main": "index.js",
                "magpie": { "privacyModels": { "command": "node" } }
            }"#,
        );
        fs::write(dir.join("index.js"), "export default {}").unwrap();

        let contributions = inspect_installed_package(&dir).unwrap().contributions;
        assert!(contributions.has_privacy_models);
        assert_eq!(
            contributions.privacy_models,
            Some(PluginPrivacyModelsLauncher {
                command: "node".to_string(),
                args: Vec::new(),
            })
        );
    }

    #[test]
    fn privacy_models_only_packages_are_extensions_and_never_need_bun() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("magpie-privacy-cn");
        write_package(
            &dir,
            r#"{
                "name": "magpie-privacy-cn",
                "version": "1.0.0",
                "magpie": {
                    "privacyModels": { "command": "bin/detect", "args": ["--quiet"] }
                }
            }"#,
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(inspection.is_page_only());
        assert!(inspection.contributions.has_privacy_models);
        assert_eq!(
            inspection.contributions.privacy_models,
            Some(PluginPrivacyModelsLauncher {
                command: "bin/detect".to_string(),
                args: vec!["--quiet".to_string()],
            })
        );
        assert!(inspection.contributions.unsupported_features.is_empty());

        let record = record_from_inspection(
            "magpie-privacy-cn".to_string(),
            "magpie-privacy-cn".to_string(),
            "local",
            None,
            dir.to_string_lossy().to_string(),
            inspection,
        );
        assert_eq!(record.kind, PluginKind::Extension);
        assert!(record.is_page_only());
    }

    #[test]
    fn invalid_privacy_models_only_packages_stay_unknown() {
        let root = tempfile::tempdir().unwrap();

        // Per the existing contract an empty object is not a declaration.
        let empty = root.path().join("privacy-empty");
        write_package(
            &empty,
            r#"{"name":"privacy-empty","magpie":{"privacyModels":{}}}"#,
        );
        let inspection = inspect_installed_package(&empty).unwrap();
        assert_eq!(inspection.kind, PluginKind::Unknown);
        assert!(inspection.contributions.unsupported_features.is_empty());

        // Non-empty but unparseable declarations keep the named hint.
        for (name, privacy_models) in [
            ("privacy-array", r#"["x"]"#),
            ("privacy-missing-command", r#"{"args":["--quiet"]}"#),
        ] {
            let dir = root.path().join(name);
            write_package(
                &dir,
                &format!(r#"{{"name":"{name}","magpie":{{"privacyModels":{privacy_models}}}}}"#),
            );
            let inspection = inspect_installed_package(&dir).unwrap();
            assert_eq!(inspection.kind, PluginKind::Unknown, "{name}");
            assert_eq!(
                inspection.contributions.unsupported_features,
                vec!["privacyModels"],
                "{name}"
            );
            let error = unknown_plugin_error(name, &inspection);
            assert!(error.contains("privacyModels"), "{name}: {error}");
        }
    }

    #[test]
    fn invalid_privacy_models_shapes_are_declared_but_never_launchers() {
        let root = tempfile::tempdir().unwrap();
        for (name, privacy_models) in [
            ("privacy-array", r#"["private-model"]"#),
            ("privacy-empty-object", "{}"),
            ("privacy-missing-command", r#"{"args":["serve"]}"#),
            ("privacy-empty-command", r#"{"command":"   "}"#),
            ("privacy-non-string-command", r#"{"command":7}"#),
            (
                "privacy-non-string-args",
                r#"{"command":"node","args":["ok",7]}"#,
            ),
            ("privacy-null-args", r#"{"command":"node","args":null}"#),
        ] {
            let dir = root.path().join(name);
            write_package(
                &dir,
                &format!(
                    r#"{{
                        "name": "{name}",
                        "main": "index.js",
                        "magpie": {{ "privacyModels": {privacy_models} }}
                    }}"#
                ),
            );
            fs::write(dir.join("index.js"), "export default {}").unwrap();

            let contributions = inspect_installed_package(&dir).unwrap().contributions;
            assert!(
                !contributions.has_privacy_models,
                "{name} must not count as a launcher"
            );
            assert!(
                contributions.privacy_models.is_none(),
                "{name} must not store a launcher"
            );
            if privacy_models == "{}" {
                assert!(
                    contributions.unsupported_features.is_empty(),
                    "{name} is an empty object, not a declaration"
                );
            } else {
                assert_eq!(
                    contributions.unsupported_features,
                    vec!["privacyModels"],
                    "{name} must keep the unsupported hint"
                );
            }
        }
    }

    #[test]
    fn hooks_only_packages_and_files_install_as_middleware_kind() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("hooks-only");
        write_package(&dir, r#"{"name":"hooks-only","version":"1.0.0"}"#);
        fs::write(
            dir.join("index.hooks.mjs"),
            "export function onRequest() {}",
        )
        .unwrap();

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Middleware);
        assert!(inspection.contributions.has_hooks);
        assert_eq!(inspection.contributions.hooks_entry, "index.hooks.mjs");
        // The rquickjs engine must never load a Bun hook file.
        assert!(inspection.middleware_entry.is_empty());
        assert!(inspection.contributions.unsupported_features.is_empty());
        assert!(!inspection.is_page_only());

        // A single hooks file is a complete plugin of its own.
        let file = root.path().join("solo.hooks.ts");
        fs::write(&file, "export function onRequest() {}").unwrap();
        let inspection = inspect_installed_package(&file).unwrap();
        assert_eq!(inspection.kind, PluginKind::Middleware);
        assert_eq!(inspection.package_name, "solo");
        assert_eq!(inspection.contributions.hooks_entry, "solo.hooks.ts");
        assert!(inspection.middleware_entry.is_empty());
        assert!(inspection.contributions.unsupported_features.is_empty());
    }

    #[test]
    fn a_package_with_magpie_hooks_and_no_provider_entry_is_hooks_only() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("declared-hooks");
        write_package(
            &dir,
            r#"{"name":"declared-hooks","version":"1.0.0","magpie":{"hooks":"src/gateway.ts"}}"#,
        );
        write_page(&dir, "src/gateway.ts", "export function onRequest() {}");

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Middleware);
        assert!(inspection.contributions.has_hooks);
        assert_eq!(inspection.contributions.hooks_entry, "src/gateway.ts");
        assert!(inspection.middleware_entry.is_empty());
        // The Bun host can resolve the declared file.
        let resolved = resolve_hooks_entry(&dir, &inspection.contributions.hooks_entry).unwrap();
        assert_eq!(
            fs::canonicalize(dir.join("src/gateway.ts")).unwrap(),
            resolved
        );
    }

    #[test]
    fn provider_packages_without_hooks_stay_provider_kind() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("plain");
        write_package(&dir, r#"{"name":"plain","main":"index.js"}"#);

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Provider);
        assert!(!inspection.contributions.has_hooks);
    }

    #[test]
    fn unrelated_capability_objects_do_not_count_as_declarations() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("empty-declarations");
        write_package(
            &dir,
            r#"{
                "name": "empty-declarations",
                "main": "index.js",
                "magpie": {
                    "hooks": false,
                    "panels": [],
                    "actions": [],
                    "agent": "",
                    "privacyModels": {},
                    "privacyRules": {},
                    "page": { "file": "page/index.html" }
                }
            }"#,
        );
        fs::create_dir_all(dir.join("page")).unwrap();
        fs::write(dir.join("page").join("index.html"), "<html></html>").unwrap();
        fs::write(dir.join("index.js"), "export default {}").unwrap();

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.contributions, PluginContributions::default());
    }

    #[test]
    fn mend_package_json_cuts_trailing_dirty_bytes_and_keeps_a_backup() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path();
        let dirty =
            b"{\n  \"name\": \"ai-toolbox-plugins\",\n  \"private\": true\n}\n  old-tail-garbage";
        fs::write(packages.join("package.json"), dirty).unwrap();

        assert!(mend_package_json(packages).unwrap());
        let repaired = fs::read_to_string(packages.join("package.json")).unwrap();
        serde_json::from_str::<Value>(&repaired).expect("repaired package.json must parse");
        assert!(repaired.ends_with('\n'));

        let backup = fs::read(packages.join("package.json.broken")).unwrap();
        assert_eq!(backup, dirty);

        // Valid files are untouched and already-clean files are a no-op.
        assert!(!mend_package_json(packages).unwrap());
    }

    #[test]
    fn mend_package_json_leaves_non_object_content_alone() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("package.json"), b"not json at all").unwrap();
        assert!(!mend_package_json(root.path()).unwrap());
        assert_eq!(
            fs::read_to_string(root.path().join("package.json")).unwrap(),
            "not json at all"
        );
        assert!(!root.path().join("package.json.broken").exists());
    }

    #[test]
    fn parses_npm_github_and_local_sources() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("demo.middleware.js");
        fs::write(&file, "export default {}").unwrap();

        assert_eq!(
            parse_source("@scope/demo@1.2.3").unwrap(),
            PluginSource::Npm {
                spec: "@scope/demo@1.2.3".to_string(),
                package_name: "@scope/demo".to_string(),
            }
        );
        assert_eq!(
            parse_source("plain-package").unwrap(),
            PluginSource::Npm {
                spec: "plain-package".to_string(),
                package_name: "plain-package".to_string(),
            }
        );
        assert_eq!(
            parse_source("github:owner/repo#main").unwrap(),
            PluginSource::Github {
                spec: "github:owner/repo#main".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
            }
        );
        let local = parse_source(file.to_str().unwrap()).unwrap();
        assert_eq!(local.source_type(), "local");
        assert_eq!(local.spec(), file.to_str().unwrap());

        // A hooks file is a local plugin too, never an npm name.
        let hooks = root.path().join("solo.hooks.ts");
        fs::write(&hooks, "export function onRequest() {}").unwrap();
        let local = parse_source(hooks.to_str().unwrap()).unwrap();
        assert_eq!(local.source_type(), "local");

        assert!(parse_source("").is_err());
        assert!(parse_source("Not A Package").is_err());
        assert!(parse_source("github:only-owner").is_err());
    }


    #[test]
    fn agent_packages_win_over_a_host_entry_and_keep_bun_loading_it() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("agent-with-main");
        write_package(
            &dir,
            r#"{
                "name": "agent-with-main",
                "main": "index.js",
                "magpie": { "agent": { "name": "demo" }, "providers": ["demo"] }
            }"#,
        );
        fs::write(dir.join("index.js"), "export default {}").unwrap();

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Agent);
        assert!(inspection.has_provider_entry);
        assert!(inspection.contributions.has_agent);
        assert!(!inspection.is_page_only());
        assert_eq!(inspection.providers, vec!["demo"]);
    }

    #[test]
    fn magpie_page_keyword_marks_a_host_package_as_a_page() {
        let root = tempfile::tempdir().unwrap();

        let keyword_page = root.path().join("keyword-page");
        write_package(
            &keyword_page,
            r#"{
                "name": "keyword-page",
                "main": "index.js",
                "keywords": ["usage", " Magpie-Page "],
                "magpie": { "page": { "file": "page/index.html" } }
            }"#,
        );
        write_page(&keyword_page, "page/index.html", "<html></html>");
        fs::write(keyword_page.join("index.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&keyword_page).unwrap();
        assert_eq!(inspection.kind, PluginKind::Page);
        assert!(inspection.has_provider_entry);
        assert_eq!(inspection.pages.len(), 1);
        assert!(!inspection.is_page_only());

        // A provider with a settings page and no keyword stays a provider.
        let provider_page = root.path().join("provider-page");
        write_package(
            &provider_page,
            r#"{
                "name": "provider-page",
                "main": "index.js",
                "keywords": ["some-other-keyword"],
                "magpie": { "page": { "file": "page/index.html" } }
            }"#,
        );
        write_page(&provider_page, "page/index.html", "<html></html>");
        fs::write(provider_page.join("index.js"), "export default {}").unwrap();
        assert_eq!(
            inspect_installed_package(&provider_page).unwrap().kind,
            PluginKind::Provider
        );

        // A string keywords field is not a keyword list (Magpie keyword()).
        let string_keywords = root.path().join("string-keywords");
        write_package(
            &string_keywords,
            r#"{
                "name": "string-keywords",
                "main": "index.js",
                "keywords": "magpie-page",
                "magpie": { "page": { "file": "page/index.html" } }
            }"#,
        );
        write_page(&string_keywords, "page/index.html", "<html></html>");
        fs::write(string_keywords.join("index.js"), "export default {}").unwrap();
        assert_eq!(
            inspect_installed_package(&string_keywords).unwrap().kind,
            PluginKind::Provider
        );
    }

    fn write_privacy_rules_package(dir: &Path, rules: &str) {
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(
            dir.join("package.json"),
            format!(r#"{{"name":"privacy-rules-demo","version":"1.0.0","magpie":{{"privacyRules":{rules}}}}}"#),
        )
        .unwrap();
    }

    #[test]
    fn privacy_rules_only_packages_are_extensions_and_preserve_categories() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("privacy-rules-demo");
        write_privacy_rules_package(
            &dir,
            r#"{
                "command": " bin/detect ",
                "args": ["--quiet", "--rules"],
                "name": "Silencer",
                "summary": { "en": "CN PII", "zh": "中国个人信息" },
                "categories": [
                    {
                        "id": "uscc",
                        "name": { "en": "Social credit code", "zh": "统一社会信用代码" },
                        "summary": "USCC numbers",
                        "label": "USCC"
                    },
                    {
                        "id": "idcard",
                        "name": { "zh": "身份证" },
                        "label": "ID_CARD"
                    },
                    {
                        "id": "plate",
                        "label": "PLATE",
                        "on": true
                    }
                ]
            }"#,
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(inspection.is_page_only());
        let contributions = &inspection.contributions;
        assert!(contributions.has_privacy_rules);
        assert!(!contributions.has_privacy_models);
        assert!(contributions.privacy_models.is_none());
        assert!(contributions.unsupported_features.is_empty());

        let manifest = inspection.privacy_rules.clone().expect("rule pack manifest");
        assert_eq!(manifest.command, "bin/detect");
        assert_eq!(manifest.args, vec!["--quiet", "--rules"]);
        assert_eq!(manifest.name.pick("en"), "Silencer");
        assert_eq!(manifest.summary.pick("zh"), "中国个人信息");
        assert_eq!(manifest.categories.len(), 3);
        assert_eq!(manifest.categories[0].id, "uscc");
        assert_eq!(manifest.categories[0].label, "USCC");
        assert_eq!(manifest.categories[0].name.pick("zh"), "统一社会信用代码");
        assert_eq!(manifest.categories[0].summary.pick("en"), "USCC numbers");
        assert!(!manifest.categories[0].on);
        // A name in another language is kept (Magpie Pick falls back to it).
        assert_eq!(manifest.categories[1].name.pick("zh"), "身份证");
        assert!(!manifest.categories[1].on);
        // A missing name falls back to the label like Magpie; missing `on` is false.
        assert_eq!(manifest.categories[2].name.pick("en"), "PLATE");
        assert!(manifest.categories[2].on);

        let record = record_from_inspection(
            "privacy-rules-demo".to_string(),
            dir.to_string_lossy().to_string(),
            "local",
            None,
            dir.to_string_lossy().to_string(),
            inspection,
        );
        assert_eq!(record.privacy_rules.as_ref().unwrap().categories.len(), 3);
        assert!(record.is_page_only());
    }

    #[test]
    fn privacy_rules_override_privacy_models_as_a_model_launcher() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("rules-and-models");
        fs::create_dir_all(dir.join("bin")).unwrap();
        write_package(
            &dir,
            r#"{
                "name": "rules-and-models",
                "magpie": {
                    "privacyModels": { "command": "bin/detect", "args": ["--quiet"] },
                    "privacyRules": {
                        "command": "bin/detect",
                        "args": ["--quiet", "--rules"],
                        "categories": [{ "id": "uscc", "label": "USCC" }]
                    }
                }
            }"#,
        );
        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(inspection.contributions.has_privacy_rules);
        assert!(!inspection.contributions.has_privacy_models);
        assert!(inspection.contributions.privacy_models.is_none());
        assert!(inspection.contributions.unsupported_features.is_empty());
    }

    #[test]
    fn invalid_privacy_rules_shapes_are_marked_and_only_declarations_stay_unknown() {
        let root = tempfile::tempdir().unwrap();
        let valid_category = r#"{"id":"uscc","label":"USCC"}"#;
        let cases = [
            (
                "missing-command",
                r#"{"categories":[{"id":"uscc","label":"USCC"}]}"#,
            ),
            ("empty-command", r#"{"command":"  ","categories":[{"id":"uscc","label":"USCC"}]}"#),
            (
                "absolute-command",
                r#"{"command":"/bin/detect","categories":[{"id":"uscc","label":"USCC"}]}"#,
            ),
            (
                "escaping-command",
                r#"{"command":"../detect","categories":[{"id":"uscc","label":"USCC"}]}"#,
            ),
            (
                "embedded-escape",
                r#"{"command":"bin/../detect","categories":[{"id":"uscc","label":"USCC"}]}"#,
            ),
            (
                "drive-command",
                r#"{"command":"C:/detect","categories":[{"id":"uscc","label":"USCC"}]}"#,
            ),
            (
                "shell-command",
                r#"{"command":"bin/detect;rm","categories":[{"id":"uscc","label":"USCC"}]}"#,
            ),
            (
                "no-categories",
                r#"{"command":"bin/detect","categories":[]}"#,
            ),
            (
                "non-string-args",
                r#"{"command":"bin/detect","args":["--quiet",7],"categories":[{"id":"uscc","label":"USCC"}]}"#,
            ),
            (
                "null-args",
                r#"{"command":"bin/detect","args":null,"categories":[{"id":"uscc","label":"USCC"}]}"#,
            ),
            (
                "bad-category-id",
                r#"{"command":"bin/detect","categories":[{"id":"USCC","label":"USCC"}]}"#,
            ),
            (
                "duplicate-category-id",
                r#"{"command":"bin/detect","categories":[{"id":"uscc","label":"USCC"},{"id":"uscc","label":"OTHER"}]}"#,
            ),
            (
                "lowercase-label",
                r#"{"command":"bin/detect","categories":[{"id":"uscc","label":"uscc"}]}"#,
            ),
            (
                "duplicate-label",
                r#"{"command":"bin/detect","categories":[{"id":"one","label":"USCC"},{"id":"two","label":"USCC"}]}"#,
            ),
            ("array-shape", r#"["bin/detect"]"#),
        ];
        for (name, rules) in cases {
            let dir = root.path().join(name);
            write_package(
                &dir,
                &format!(r#"{{"name":"{name}","magpie":{{"privacyRules":{rules}}}}}"#),
            );
            let inspection = inspect_installed_package(&dir).unwrap();
            assert_eq!(inspection.kind, PluginKind::Unknown, "{name}");
            assert!(!inspection.contributions.has_privacy_rules, "{name}");
            assert!(inspection.privacy_rules.is_none(), "{name}");
            assert_eq!(
                inspection.contributions.unsupported_features,
                vec!["privacyRules"],
                "{name}"
            );
            let error = unknown_plugin_error(name, &inspection);
            assert!(error.contains("privacyRules"), "{name}: {error}");
        }

        // A valid category object form with an empty rules object is not a declaration.
        let empty = root.path().join("empty-rules");
        write_package(&empty, r#"{"name":"empty-rules","magpie":{"privacyRules":{}}}"#);
        let inspection = inspect_installed_package(&empty).unwrap();
        assert_eq!(inspection.kind, PluginKind::Unknown);
        assert!(inspection.contributions.unsupported_features.is_empty());

        // Beside a host entry, an invalid rule pack keeps the package a Provider
        // and still names the unsupported declaration.
        let host = root.path().join("host-with-bad-rules");
        write_package(
            &host,
            r#"{
                "name": "host-with-bad-rules",
                "main": "index.js",
                "magpie": { "privacyRules": { "command": "../escape", "categories": [{"id":"uscc","label":"USCC"}] } }
            }"#,
        );
        fs::write(host.join("index.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&host).unwrap();
        assert_eq!(inspection.kind, PluginKind::Provider);
        assert_eq!(
            inspection.contributions.unsupported_features,
            vec!["privacyRules"]
        );
        let _ = valid_category;
    }

    #[test]
    fn parse_source_supports_npm_prefix_git_hosts_and_shorthand() {
        assert_eq!(
            parse_source("npm:@scope/demo@1.2.3").unwrap(),
            PluginSource::Npm {
                spec: "@scope/demo@1.2.3".to_string(),
                package_name: "@scope/demo".to_string(),
            }
        );
        assert_eq!(
            parse_source(" npm:plain-package ").unwrap(),
            PluginSource::Npm {
                spec: "plain-package".to_string(),
                package_name: "plain-package".to_string(),
            }
        );
        assert_eq!(
            parse_source("gitlab:owner/repo#main").unwrap(),
            PluginSource::Git {
                spec: "gitlab:owner/repo#main".to_string(),
            }
        );
        assert_eq!(
            parse_source("bitbucket:owner/repo").unwrap(),
            PluginSource::Git {
                spec: "bitbucket:owner/repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("https://github.com/owner/repo").unwrap(),
            PluginSource::Github {
                spec: "github:owner/repo".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("https://www.github.com/owner/repo.git#main").unwrap(),
            PluginSource::Github {
                spec: "github:owner/repo#main".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("http://github.com/owner/repo/").unwrap(),
            PluginSource::Github {
                spec: "github:owner/repo".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("owner/repo#v1.0.0").unwrap(),
            PluginSource::Github {
                spec: "github:owner/repo#v1.0.0".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("owner/repo").unwrap(),
            PluginSource::Github {
                spec: "github:owner/repo".to_string(),
                owner: "owner".to_string(),
                repo: "repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("https://gitlab.com/group/subgroup/repo.git#dev").unwrap(),
            PluginSource::Git {
                spec: "https://gitlab.com/group/subgroup/repo.git#dev".to_string(),
            }
        );
        assert_eq!(
            parse_source("https://bitbucket.org/owner/repo").unwrap(),
            PluginSource::Git {
                spec: "https://bitbucket.org/owner/repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("git+https://github.com/owner/repo.git#main").unwrap(),
            PluginSource::Git {
                spec: "git+https://github.com/owner/repo.git#main".to_string(),
            }
        );
        assert_eq!(
            parse_source("git+ssh://git@github.com/owner/repo.git").unwrap(),
            PluginSource::Git {
                spec: "git+ssh://git@github.com/owner/repo.git".to_string(),
            }
        );
        assert_eq!(
            parse_source("git://github.com/owner/repo").unwrap(),
            PluginSource::Git {
                spec: "git://github.com/owner/repo".to_string(),
            }
        );
    }

    #[test]
    fn parse_source_rejects_disguised_file_schemes_and_shell_metacharacters() {
        for invalid in [
            "npm:",
            "npm:./plugin",
            "npm:foo;rm",
            "git+file:///etc/passwd",
            "git+ftp://example.com/repo",
            "file:./secret",
            "github:owner/repo#main;rm",
            "gitlab:owner/repo#a b",
            "owner/repo#main;rm",
            "https://github.com/owner/repo?x=1",
            "https://github.com/owner/repo#a b",
            "https://gitlab.com/owner/../../etc",
            "https://evil.com/owner/repo",
            "git+https://github.com/owner/repo;rm",
            "git+ssh://-oProxyCommand=x",
            "@scope/demo@1.2.3;rm",
            "foo/bar/baz",
            "foo/../bar",
            "plain-package&calc",
            "https://user:pass@github.com/owner/repo",
        ] {
            assert!(parse_source(invalid).is_err(), "{invalid} must be refused");
        }
        assert!(parse_source("github:owner/..").is_err());
        assert!(parse_source("https://github.com/owner/../x").is_err());
    }

    #[test]
    fn parse_source_extracts_git_subdirectory_specs() {
        let github_ref = parse_source("github:owner/repo#main:packages/demo").unwrap();
        assert_eq!(
            github_ref,
            PluginSource::GitSubdir {
                spec: "github:owner/repo#main:packages/demo".to_string(),
                clone_url: "https://github.com/owner/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "packages/demo".to_string(),
            }
        );
        assert_eq!(github_ref.source_type(), "git");
        assert_eq!(github_ref.spec(), "github:owner/repo#main:packages/demo");

        assert_eq!(
            parse_source("github:owner/repo#:packages/demo").unwrap(),
            PluginSource::GitSubdir {
                spec: "github:owner/repo#:packages/demo".to_string(),
                clone_url: "https://github.com/owner/repo.git".to_string(),
                reference: None,
                subdir: "packages/demo".to_string(),
            }
        );
        assert_eq!(
            parse_source("gitlab:group/repo#v1.0.0:plugins/a").unwrap(),
            PluginSource::GitSubdir {
                spec: "gitlab:group/repo#v1.0.0:plugins/a".to_string(),
                clone_url: "https://gitlab.com/group/repo.git".to_string(),
                reference: Some("v1.0.0".to_string()),
                subdir: "plugins/a".to_string(),
            }
        );
        assert_eq!(
            parse_source("bitbucket:owner/repo#dev:sub").unwrap(),
            PluginSource::GitSubdir {
                spec: "bitbucket:owner/repo#dev:sub".to_string(),
                clone_url: "https://bitbucket.org/owner/repo.git".to_string(),
                reference: Some("dev".to_string()),
                subdir: "sub".to_string(),
            }
        );
        assert_eq!(
            parse_source("owner/repo#main:packages/demo").unwrap(),
            PluginSource::GitSubdir {
                spec: "github:owner/repo#main:packages/demo".to_string(),
                clone_url: "https://github.com/owner/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "packages/demo".to_string(),
            }
        );
        assert_eq!(
            parse_source("owner/repo#:packages/demo").unwrap(),
            PluginSource::GitSubdir {
                spec: "github:owner/repo#:packages/demo".to_string(),
                clone_url: "https://github.com/owner/repo.git".to_string(),
                reference: None,
                subdir: "packages/demo".to_string(),
            }
        );
        assert_eq!(
            parse_source("https://github.com/owner/repo#main:packages/demo").unwrap(),
            PluginSource::GitSubdir {
                spec: "github:owner/repo#main:packages/demo".to_string(),
                clone_url: "https://github.com/owner/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "packages/demo".to_string(),
            }
        );
        assert_eq!(
            parse_source("https://gitlab.com/group/subgroup/repo.git#dev:plugins/a").unwrap(),
            PluginSource::GitSubdir {
                spec: "https://gitlab.com/group/subgroup/repo.git#dev:plugins/a".to_string(),
                clone_url: "https://gitlab.com/group/subgroup/repo.git".to_string(),
                reference: Some("dev".to_string()),
                subdir: "plugins/a".to_string(),
            }
        );
        assert_eq!(
            parse_source("https://bitbucket.org/owner/repo#:sub").unwrap(),
            PluginSource::GitSubdir {
                spec: "https://bitbucket.org/owner/repo#:sub".to_string(),
                clone_url: "https://bitbucket.org/owner/repo".to_string(),
                reference: None,
                subdir: "sub".to_string(),
            }
        );
        assert_eq!(
            parse_source("git+https://git.example.com/owner/repo.git#main:plugins/a").unwrap(),
            PluginSource::GitSubdir {
                spec: "git+https://git.example.com/owner/repo.git#main:plugins/a".to_string(),
                clone_url: "https://git.example.com/owner/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "plugins/a".to_string(),
            }
        );
        assert_eq!(
            parse_source("git+http://git.example.com:8080/owner/repo.git#:plugins/a").unwrap(),
            PluginSource::GitSubdir {
                spec: "git+http://git.example.com:8080/owner/repo.git#:plugins/a".to_string(),
                clone_url: "http://git.example.com:8080/owner/repo.git".to_string(),
                reference: None,
                subdir: "plugins/a".to_string(),
            }
        );
        assert_eq!(
            parse_source("git+ssh://git@git.example.com/owner/repo.git#main:plugins/a").unwrap(),
            PluginSource::GitSubdir {
                spec: "git+ssh://git@git.example.com/owner/repo.git#main:plugins/a".to_string(),
                clone_url: "ssh://git@git.example.com/owner/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "plugins/a".to_string(),
            }
        );
        assert_eq!(
            parse_source("https://git.example.com/owner/repo.git#main:plugins/a").unwrap(),
            PluginSource::GitSubdir {
                spec: "git+https://git.example.com/owner/repo.git#main:plugins/a".to_string(),
                clone_url: "https://git.example.com/owner/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "plugins/a".to_string(),
            }
        );

        // Specs without a subdirectory keep their original source types.
        assert_eq!(
            parse_source("github:owner/repo#main").unwrap().source_type(),
            "github"
        );
        assert_eq!(
            parse_source("git+http://git.example.com:8080/owner/repo.git")
                .unwrap()
                .source_type(),
            "github"
        );
    }

    #[test]
    fn parse_source_matches_schemes_case_insensitively_and_redacts_failures() {
        assert_eq!(
            parse_source("GITHUB:owner/repo#main:packages/demo").unwrap(),
            PluginSource::GitSubdir {
                spec: "github:owner/repo#main:packages/demo".to_string(),
                clone_url: "https://github.com/owner/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "packages/demo".to_string(),
            }
        );
        assert_eq!(
            parse_source("HTTPS://github.com/owner/repo#main:sub").unwrap(),
            PluginSource::GitSubdir {
                spec: "github:owner/repo#main:sub".to_string(),
                clone_url: "https://github.com/owner/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "sub".to_string(),
            }
        );
        assert_eq!(
            parse_source("GIT+HTTP://10.0.0.10:3101/admin/repo.git#main:sub").unwrap(),
            PluginSource::GitSubdir {
                spec: "git+http://10.0.0.10:3101/admin/repo.git#main:sub".to_string(),
                clone_url: "http://10.0.0.10:3101/admin/repo.git".to_string(),
                reference: Some("main".to_string()),
                subdir: "sub".to_string(),
            }
        );
        assert_eq!(
            parse_source("GIT+SSH://git@github.com/owner/repo.git#:sub").unwrap(),
            PluginSource::GitSubdir {
                spec: "git+ssh://git@github.com/owner/repo.git#:sub".to_string(),
                clone_url: "ssh://git@github.com/owner/repo.git".to_string(),
                reference: None,
                subdir: "sub".to_string(),
            }
        );
        assert_eq!(
            parse_source("GITLAB:owner/repo#dev:sub").unwrap(),
            PluginSource::GitSubdir {
                spec: "gitlab:owner/repo#dev:sub".to_string(),
                clone_url: "https://gitlab.com/owner/repo.git".to_string(),
                reference: Some("dev".to_string()),
                subdir: "sub".to_string(),
            }
        );
        assert_eq!(
            parse_source("BITBUCKET:owner/repo").unwrap(),
            PluginSource::Git {
                spec: "bitbucket:owner/repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("GIT://github.com/owner/repo").unwrap(),
            PluginSource::Git {
                spec: "git://github.com/owner/repo".to_string(),
            }
        );
        assert_eq!(
            parse_source("NPM:plain-package").unwrap(),
            PluginSource::Npm {
                spec: "plain-package".to_string(),
                package_name: "plain-package".to_string(),
            }
        );
        assert_eq!(
            parse_source("BUILTIN:search-x").unwrap(),
            PluginSource::Builtin {
                id: "search-x".to_string(),
                spec: "builtin:search-x".to_string(),
            }
        );

        for invalid in [
            "ftp://alice:secret@host/repo",
            "FTP://alice:secret@host/repo",
            "HTTPS://alice:secret@github.com/owner/repo",
            "GIT+HTTPS://alice:secret@github.com/owner/repo.git#main:sub",
            "NPM:https://alice:secret@host/repo",
        ] {
            let error = parse_source(invalid).unwrap_err();
            for secret in ["alice", "secret"] {
                assert!(
                    !error.contains(secret),
                    "{invalid} leaked {secret}: {error}"
                );
            }
        }
    }

    #[test]
    fn parse_source_rejects_unsafe_git_subdirectories_refs_and_credentials() {
        for invalid in [
            "github:owner/repo#main:",
            "github:owner/repo#main:/absolute",
            "github:owner/repo#main:../escape",
            "github:owner/repo#main:a/../b",
            "github:owner/repo#main:a/./b",
            "github:owner/repo#main:a//b",
            "github:owner/repo#main:.",
            "github:owner/repo#main:..",
            "github:owner/repo#main:a\\b",
            "github:owner/repo#main:a:b",
            "github:owner/repo#main:a#b",
            "github:owner/repo#main:a b",
            "github:owner/repo#main:a;rm",
            "github:owner/repo#main..bad:sub",
            "github:owner/repo#@{:sub",
            "github:owner/repo#main;rm:sub",
            "github:owner/repo#a b:sub",
            "github:owner/repo#-evil:subdir",
            "github:owner/repo#--upload-pack=cmd:subdir",
            "github:owner/repo#/main:subdir",
            "github:owner/repo#main/:subdir",
            "git+https://user@github.com/owner/repo.git#:sub",
            "git+https://user:pass@github.com/owner/repo.git#main:sub",
            "git+http://token@git.example.com/owner/repo.git#:sub",
            "git+http://user:pass@git.example.com:8080/owner/repo.git#:sub",
            "https://user@github.com/owner/repo#:sub",
            "https://@github.com/owner/repo#sub",
            "git+ssh://git:secret@github.com/owner/repo.git#main:sub",
            "git+ssh://:secret@github.com/owner/repo.git#:sub",
            "git://user@github.com/owner/repo#:sub",
            "git+https://git.example.com/owner/repo.git?x=1#:sub",
            "https://github.com/owner/repo?x=1#:sub",
            "https://git.example.com/owner/repo#main:sub",
            "git+file:///etc/passwd#:sub",
            "git+ftp://git.example.com/repo.git#:sub",
        ] {
            assert!(parse_source(invalid).is_err(), "{invalid} must be refused");
        }
        let too_long = format!(
            "github:owner/repo#main:{}",
            std::iter::repeat("a/").take(129).collect::<String>() + "a"
        );
        assert!(parse_source(&too_long).is_err());

        let error = parse_source("https://git.example.com/owner/repo#main:sub").unwrap_err();
        assert!(error.contains(".git"), "{error}");
        assert!(error.contains("git+https://"), "{error}");
        let error = parse_source("git+https://user:pass@github.com/owner/repo.git#:sub")
            .unwrap_err();
        assert!(error.contains("must not embed credentials"), "{error}");
        assert!(!error.contains("pass"), "{error}");

        for hosted_port in [
            "https://github.com:8443/owner/repo#main:sub",
            "HTTPS://gitlab.com:8443/group/repo.git#main:sub",
            "https://bitbucket.org:8443/owner/repo#main:sub",
        ] {
            let error = parse_source(hosted_port).unwrap_err();
            assert!(error.contains("must not include a port"), "{hosted_port}: {error}");
        }
        assert_eq!(
            parse_source("https://git.example.com:8443/owner/repo.git#:sub").unwrap(),
            PluginSource::GitSubdir {
                spec: "git+https://git.example.com:8443/owner/repo.git#:sub".to_string(),
                clone_url: "https://git.example.com:8443/owner/repo.git".to_string(),
                reference: None,
                subdir: "sub".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn git_subdirectory_plugin_installs_without_bun_and_uninstalls_cleanly() {
        let fixture = GitRepoFixture::new();
        fixture.write_file(
            "packages/demo/package.json",
            r#"{"name":"git-demo","version":"2.3.4","main":"index.js","magpie":{"page":{"file":"index.html"}}}"#,
        );
        fixture.write_file("packages/demo/index.js", "export default {};\n");
        fixture.write_file("packages/demo/index.html", "<html>demo</html>");
        fixture.write_file("packages/demo/nested/extra.txt", "extra\n");
        fixture.write_file("README.md", "root readme must not be copied\n");
        let commit_sha = fixture.commit_and_push("initial package");

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path().join("appdata"));
        let runtime = BunRuntime::new(db.clone(), paths.clone());
        let spec = fixture.spec(None, "packages/demo");

        let record = install_plugin(&db, &paths, &runtime, None, &spec, None)
            .await
            .unwrap();
        assert_eq!(record.id, "git-demo");
        assert_eq!(record.package_name, "git-demo");
        assert_eq!(record.source_type, "git");
        assert_eq!(record.spec, spec);
        assert_eq!(record.version, "2.3.4");
        assert_eq!(record.last_error, None);
        assert_eq!(
            store::get_installed_plugin(&db, "git-demo")
                .unwrap()
                .unwrap()
                .spec,
            spec
        );

        let target = plugin_target_path(&paths, &record);
        assert_eq!(target, paths.git_plugin_dir("git-demo"));
        assert!(target.is_dir());
        assert!(target.join("package.json").is_file());
        assert!(target.join("index.html").is_file());
        assert!(target.join("nested").join("extra.txt").is_file());
        assert!(!target.join(".git").exists());
        assert!(!target.join("README.md").exists());
        assert!(
            !paths.packages_dir().exists(),
            "a zero-dependency Git plugin must not invoke Bun"
        );
        let meta = git_plugin::read_git_plugin_meta(&target).unwrap();
        assert_eq!(meta.commit_sha, commit_sha);
        assert_eq!(meta.spec, spec);
        assert_eq!(meta.subdir, "packages/demo");
        let entries: Vec<_> = fs::read_dir(paths.git_plugins_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            entries,
            vec![target.file_name().unwrap().to_os_string()],
            "no staging or backup directories may be left behind"
        );

        // Reinstalling replaces the directory atomically and passes the known
        // installed package name to the before-replace hook.
        let hook_calls =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
        let hook_calls_for_hook = hook_calls.clone();
        let hook: git_plugin::BeforeReplaceHook =
            std::sync::Arc::new(move |plugin_id: Option<String>| {
                let calls = hook_calls_for_hook.clone();
                Box::pin(async move {
                    calls.lock().unwrap().push(plugin_id);
                })
            });
        let reinstalled = install_plugin_with_options(
            &db,
            &paths,
            &runtime,
            None,
            &spec,
            None,
            Some(hook),
            None,
        )
        .await
        .unwrap();
        assert_eq!(reinstalled.id, "git-demo");
        assert_eq!(
            *hook_calls.lock().unwrap(),
            vec![Some("git-demo".to_string())]
        );
        assert_eq!(
            fs::read_dir(paths.git_plugins_dir()).unwrap().count(),
            1,
            "the replaced directory must be removed after a successful swap"
        );

        let uninstall = prepare_plugin_uninstall(&db, "git-demo").unwrap();
        uninstall_plugin(&paths, &runtime, uninstall)
            .await
            .unwrap();
        assert!(!target.exists());
        assert!(paths.git_plugins_dir().is_dir());
        assert!(!paths.packages_dir().exists());
        assert!(store::get_installed_plugin(&db, "git-demo")
            .unwrap()
            .is_none());
    }


    #[test]
    fn community_short_names_resolve_only_after_normal_source_parsing_fails() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path().join("appdata"));
        let listings = vec![
            market::MarketListing {
                package: "@magpie-community/middleware-zeta-tool".to_string(),
                name: "Zeta Tool".to_string(),
                install_spec: Some("github:acme/zeta-tool".to_string()),
                providers: vec!["zeta".to_string()],
                ..market::MarketListing::default()
            },
            market::MarketListing {
                package: "@magpie-community/middleware-quux".to_string(),
                name: "Quux Plugin".to_string(),
                ..market::MarketListing::default()
            },
        ];
        market::write_market_cache(&paths, market::BUILTIN_MARKET_ID, &listings).unwrap();

        // A display name that is not a valid package name resolves through the
        // cached listing's install spec. The compiled fallback snapshot is
        // still consulted when no cache matches.
        let resolved = resolve_community_short_name(&db, &paths, "Zeta Tool")
            .unwrap()
            .expect("display name resolves");
        assert_eq!(resolved.spec(), "github:acme/zeta-tool");
        assert_eq!(resolved.source_type(), "github");

        // A listing with no install spec falls back to its package name.
        let resolved = resolve_community_short_name(&db, &paths, "Quux Plugin")
            .unwrap()
            .expect("shown name resolves");
        assert_eq!(resolved.spec(), "@magpie-community/middleware-quux");

        let resolved = resolve_community_short_name(&db, &paths, "WorkBuddy")
            .unwrap()
            .expect("fallback snapshot resolves");
        assert_eq!(
            resolved.spec(),
            "@magpie-community/opencode-workbuddy-auth"
        );

        // Valid npm names, local paths and unknown names stay untouched.
        assert!(resolve_community_short_name(&db, &paths, "zeta-tool")
            .unwrap()
            .is_none());
        assert!(resolve_community_short_name(&db, &paths, "ordinary-package")
            .unwrap()
            .is_none());
        assert!(resolve_community_short_name(&db, &paths, "./missing.middleware.js")
            .unwrap()
            .is_none());
        assert!(resolve_community_short_name(&db, &paths, "No Such Plugin")
            .unwrap()
            .is_none());

        // Two listings sharing a display name are reported as ambiguous.
        let ambiguous_paths = PluginPaths::new(root.path().join("ambiguous"));
        let ambiguous = vec![
            market::MarketListing {
                package: "alpha-work".to_string(),
                name: "Alpha Work".to_string(),
                ..market::MarketListing::default()
            },
            market::MarketListing {
                package: "beta-work".to_string(),
                name: "Alpha Work".to_string(),
                ..market::MarketListing::default()
            },
        ];
        market::write_market_cache(&ambiguous_paths, market::BUILTIN_MARKET_ID, &ambiguous).unwrap();
        let error = resolve_community_short_name(&db, &ambiguous_paths, "Alpha Work")
            .unwrap_err();
        assert!(error.contains("alpha-work") && error.contains("beta-work"), "{error}");
    }

    fn write_page(dir: &Path, rel: &str, body: &str) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn recognizes_a_single_magpie_page() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("page-demo");
        write_package(
            &plugin,
            r#"{
                "name": "page-demo",
                "version": "2.0.0",
                "main": "index.js",
                "magpie": {
                    "name": "Page Demo",
                    "page": {
                        "title": "Daily",
                        "titles": { "zh": "每日", "ja": "" },
                        "file": "page/index.html",
                        "icon": "page/icon.svg",
                        "keepAlive": true,
                        "service": { "port": "3477", "option": "port" }
                    },
                    "permissions": ["usage:summary", "usage:day", "usage:summary"]
                }
            }"#,
        );
        write_page(&plugin, "page/index.html", "<html></html>");
        write_page(&plugin, "page/icon.svg", "<svg></svg>");

        let inspection = inspect_installed_package(&plugin).unwrap();
        // A provider entry plus a page: the package still runs in the host,
        // so its page service is honoured.
        assert_eq!(inspection.kind, PluginKind::Provider);
        assert!(inspection.has_provider_entry);
        assert_eq!(inspection.pages.len(), 1);
        let page = &inspection.pages[0];
        assert_eq!(page.id, "default");
        assert_eq!(page.title, "Daily");
        assert_eq!(page.titles.get("zh").map(String::as_str), Some("每日"));
        assert!(!page.titles.contains_key("ja"));
        assert_eq!(page.entry_file, "page/index.html");
        assert_eq!(page.icon_file.as_deref(), Some("page/icon.svg"));
        assert!(page.keep_alive);
        assert_eq!(page.service_port, Some(3477));
        assert_eq!(page.service_option.as_deref(), Some("port"));
        assert_eq!(inspection.permissions, vec!["usage:summary", "usage:day"]);
        // A declared service means the package has a host part to run.
        assert!(!inspection.is_page_only());
    }

    #[test]
    fn missing_page_icons_are_skipped_and_bare_names_fall_back_to_the_page_folder() {
        let root = tempfile::tempdir().unwrap();

        // Missing icon at the plugin root: the page still parses without one.
        let missing = root.path().join("missing-icon");
        write_package(
            &missing,
            r#"{"name":"missing-icon","magpie":{"page":{"file":"page/index.html","icon":"assets/missing.svg"}}}"#,
        );
        write_page(&missing, "page/index.html", "<html></html>");
        let inspection = inspect_installed_package(&missing).unwrap();
        assert_eq!(inspection.kind, PluginKind::Page);
        assert_eq!(inspection.pages.len(), 1);
        assert_eq!(inspection.pages[0].icon_file, None);

        // A bare file name not found at the root is also looked up beside the
        // page HTML.
        let sibling = root.path().join("sibling-icon");
        write_package(
            &sibling,
            r#"{"name":"sibling-icon","magpie":{"page":{"file":"page/index.html","icon":"icon.svg"}}}"#,
        );
        write_page(&sibling, "page/index.html", "<html></html>");
        write_page(&sibling, "page/icon.svg", "<svg></svg>");
        let inspection = inspect_installed_package(&sibling).unwrap();
        assert_eq!(
            inspection.pages[0].icon_file.as_deref(),
            Some("page/icon.svg")
        );

        // A path with a directory component never gets the page-folder
        // fallback, and a root icon still wins over a sibling one.
        let nested = root.path().join("nested-icon");
        write_package(
            &nested,
            r#"{"name":"nested-icon","magpie":{"page":{"file":"page/index.html","icon":"img/icon.svg"}}}"#,
        );
        write_page(&nested, "page/index.html", "<html></html>");
        write_page(&nested, "page/img/icon.svg", "<svg></svg>");
        assert_eq!(
            inspect_installed_package(&nested).unwrap().pages[0].icon_file,
            None
        );

        let both = root.path().join("root-and-page-icon");
        write_package(
            &both,
            r#"{"name":"root-and-page-icon","magpie":{"page":{"file":"page/index.html","icon":"icon.svg"}}}"#,
        );
        write_page(&both, "page/index.html", "<html></html>");
        write_page(&both, "icon.svg", "<svg></svg>");
        write_page(&both, "page/icon.svg", "<svg></svg>");
        assert_eq!(
            inspect_installed_package(&both).unwrap().pages[0]
                .icon_file
                .as_deref(),
            Some("icon.svg")
        );
    }

    #[test]
    fn page_only_packages_need_no_bun() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("page-only");
        write_package(
            &plugin,
            r#"{"name":"page-only","version":"1.0.0","magpie":{"page":{"file":"index.html","id":"Hello World"}}}"#,
        );
        write_page(&plugin, "index.html", "<html></html>");

        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.kind, PluginKind::Page);
        assert!(inspection.is_page_only());
        assert_eq!(inspection.pages[0].id, "hello-world");
    }

    #[test]
    fn page_only_packages_drop_a_declared_service() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("page-only-service");
        write_package(
            &plugin,
            r#"{"name":"page-only-service","version":"1.0.0","magpie":{"page":{"file":"index.html","service":{"port":3477,"option":"port"}}}}"#,
        );
        write_page(&plugin, "index.html", "<html></html>");

        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.kind, PluginKind::Page);
        assert!(inspection.is_page_only());
        assert_eq!(inspection.pages[0].service_port, None);
        assert_eq!(inspection.pages[0].service_option, None);
    }

    #[test]
    fn actions_need_a_page_valid_ids_and_a_known_menu() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("actions");
        write_package(
            &plugin,
            r##"{
                "name": "actions",
                "magpie": {
                    "page": { "file": "index.html" },
                    "actions": [
                        { "id": "refresh", "menu": "provider", "title": "Refresh", "titles": { "zh": "刷新" } },
                        { "id": "Refreshed!", "menu": "provider" },
                        { "id": "refresh", "menu": "agent" },
                        { "id": "bad-menu", "menu": "settings" },
                        { "id": "agent-tool", "menu": "agent" },
                        { "id": "1st", "menu": "provider" },
                        { "id": "-nope", "menu": "provider" }
                    ]
                }
            }"##,
        );
        write_page(&plugin, "index.html", "<html></html>");

        let inspection = inspect_installed_package(&plugin).unwrap();
        let ids: Vec<&str> = inspection.actions.iter().map(|a| a.id.as_str()).collect();
        // Invalid ids, an unknown menu and the repeated id are skipped, and a
        // repeated id does not consume one of the cap's slots.
        assert_eq!(ids, vec!["refresh", "agent-tool", "1st"]);
        assert_eq!(inspection.actions[0].menu, "provider");
        assert_eq!(
            inspection.actions[0].titles.get("zh").map(String::as_str),
            Some("刷新")
        );
        assert!(inspection.contributions.has_actions);

        // Without a page an action has nothing to open, so none is kept.
        let no_page = root.path().join("no-page-actions");
        write_package(
            &no_page,
            r#"{"name":"no-page-actions","magpie":{"actions":[{"id":"refresh","menu":"provider"}]}}"#,
        );
        let inspection = inspect_installed_package(&no_page).unwrap();
        assert!(inspection.actions.is_empty());
        assert_eq!(inspection.kind, PluginKind::Unknown);
    }

    #[test]
    fn actions_are_capped_at_the_configured_limit() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("many-actions");
        let actions = (0..MAX_ACTIONS + 4)
            .map(|index| format!(r#"{{"id":"action-{index}","menu":"agent"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        write_package(
            &plugin,
            &format!(
                r#"{{"name":"many-actions","magpie":{{"page":{{"file":"index.html"}},"actions":[{actions}]}}}}"#
            ),
        );
        write_page(&plugin, "index.html", "<html></html>");

        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.actions.len(), MAX_ACTIONS);
        assert_eq!(
            inspection.actions[MAX_ACTIONS - 1].id,
            format!("action-{}", MAX_ACTIONS - 1)
        );
    }

    #[test]
    fn panels_need_a_known_slot_and_an_html_file_inside_the_package() {
        let root = tempfile::tempdir().unwrap();
        write_page(root.path(), "outside.html", "<html></html>");
        let plugin = root.path().join("panels");
        write_package(
            &plugin,
            r#"{
                "name": "panels",
                "magpie": {
                    "panels": [
                        { "slot": "settings", "title": "Settings", "file": "panel/settings.html" },
                        { "slot": "provider", "file": "panel/provider.html", "id": "Provider Panel" },
                        { "slot": "nowhere", "file": "panel/settings.html" },
                        { "slot": "usage", "file": "panel/settings.js" },
                        { "slot": "agents", "file": "../outside.html" },
                        { "slot": "usage", "file": "missing.html" }
                    ]
                }
            }"#,
        );
        write_page(&plugin, "panel/settings.html", "<html></html>");
        write_page(&plugin, "panel/provider.html", "<html></html>");
        write_page(&plugin, "panel/settings.js", "console.log(1)");

        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.kind, PluginKind::Page);
        assert!(inspection.is_page_only());
        let ids: Vec<&str> = inspection.panels.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["settings-1", "provider-panel"]);
        assert_eq!(inspection.panels[0].slot, "settings");
        assert_eq!(inspection.panels[0].entry_file, "panel/settings.html");
        assert_eq!(inspection.panels[1].slot, "provider");
        assert_eq!(inspection.panels[1].id, "provider-panel");
    }

    #[test]
    fn panel_only_packages_are_page_kind_and_never_need_bun() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("panel-only");
        write_package(
            &plugin,
            r#"{
                "name": "panel-only",
                "magpie": { "panels": [{ "slot": "settings", "file": "panel.html" }] }
            }"#,
        );
        write_page(&plugin, "panel.html", "<html></html>");

        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.kind, PluginKind::Page);
        assert!(inspection.is_page_only());
        assert_eq!(inspection.panels.len(), 1);
        assert_eq!(inspection.panels[0].id, "settings-1");
    }

    #[test]
    fn panels_are_capped_at_the_configured_limit() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("many-panels");
        let panels = (0..MAX_PANELS + 4)
            .map(|_| r#"{"slot":"usage","file":"panel.html"}"#)
            .collect::<Vec<_>>()
            .join(",");
        write_package(
            &plugin,
            &format!(r#"{{"name":"many-panels","magpie":{{"panels":[{panels}]}}}}"#),
        );
        write_page(&plugin, "panel.html", "<html></html>");

        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.panels.len(), MAX_PANELS);
        assert_eq!(
            inspection.panels[MAX_PANELS - 1].id,
            format!("usage-{MAX_PANELS}")
        );
    }

    #[test]
    fn hooks_entries_must_stay_inside_the_plugin_folder() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("hook-paths");
        write_page(&plugin, "hooks/index.js", "export function onRequest() {}");
        write_page(
            root.path(),
            "outside.hooks.js",
            "export function onRequest() {}",
        );

        assert!(resolve_hooks_entry(&plugin, "hooks/index.js").is_ok());
        for escape in [
            "../outside.hooks.js",
            "hooks/../../outside.hooks.js",
            "C:/outside.hooks.js",
        ] {
            assert!(
                resolve_hooks_entry(&plugin, escape).is_err(),
                "{escape} must be refused"
            );
        }
        assert!(resolve_hooks_entry(&plugin, "hooks/missing.js").is_err());
    }

    #[test]
    fn single_file_gateway_suffixes_are_recognized() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "guard.gateway.js",
            "guard.gateway.mjs",
            "guard.middleware.mjs",
        ] {
            let path = root.path().join(name);
            fs::write(&path, "export default {}").unwrap();
            let inspection = inspect_installed_package(&path).unwrap();
            assert_eq!(inspection.kind, PluginKind::Middleware, "{name}");
            assert_eq!(inspection.middleware_entry, name);
            assert_eq!(inspection.package_name, "guard");
        }
    }

    #[test]
    fn magpie_pages_wins_and_ids_are_made_unique() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("multi");
        write_package(
            &plugin,
            r#"{
                "name": "multi",
                "magpie": {
                    "page": { "file": "single.html" },
                    "pages": [
                        { "id": "Stats", "title": "Stats", "file": "pages/stats.html" },
                        { "title": "Stats", "file": "pages/other.html" }
                    ]
                }
            }"#,
        );
        write_page(&plugin, "single.html", "<html></html>");
        write_page(&plugin, "pages/stats.html", "<html></html>");
        write_page(&plugin, "pages/other.html", "<html></html>");

        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.kind, PluginKind::Page);
        assert_eq!(inspection.pages.len(), 2);
        assert_eq!(inspection.pages[0].id, "stats");
        assert_eq!(inspection.pages[1].id, "stats-2");
        assert_eq!(inspection.pages[1].entry_file, "pages/other.html");
    }

    #[test]
    fn rejects_page_entries_and_icons_outside_the_plugin_folder() {
        let root = tempfile::tempdir().unwrap();
        write_page(root.path(), "secret.html", "<html></html>");

        for entry in ["../secret.html", "page/../../secret.html", "C:/secret.html"] {
            let plugin = root.path().join("bad");
            write_package(
                &plugin,
                &format!(r#"{{"name":"bad","magpie":{{"page":{{"file":"{entry}"}}}}}}"#),
            );
            let error = inspect_installed_package(&plugin).unwrap_err();
            assert!(
                error.contains("outside") || error.contains("absolute") || error.contains("inside"),
                "{error}"
            );
        }

        let plugin = root.path().join("bad-icon");
        write_package(
            &plugin,
            r#"{"name":"bad-icon","magpie":{"page":{"file":"index.html","icon":"../secret.html"}}}"#,
        );
        write_page(&plugin, "index.html", "<html></html>");
        // An escaping icon never leaks a file and never blocks the page: it is
        // simply dropped, exactly like a missing icon.
        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.kind, PluginKind::Page);
        assert_eq!(inspection.pages.len(), 1);
        assert_eq!(inspection.pages[0].icon_file, None);

        for escape in ["../secret.html", "page/../../secret.html", "C:/secret.html"] {
            let plugin = root.path().join("bad-icon-escape");
            write_package(
                &plugin,
                &format!(
                    r#"{{"name":"bad-icon-escape","magpie":{{"page":{{"file":"index.html","icon":"{escape}"}}}}}}"#
                ),
            );
            write_page(&plugin, "index.html", "<html></html>");
            let inspection = inspect_installed_package(&plugin).unwrap();
            assert_eq!(
                inspection.pages[0].icon_file, None,
                "{escape} must not become a page icon"
            );
        }
    }

    #[test]
    fn rejects_page_entries_that_are_not_html_or_missing() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("bad-entry");
        write_package(
            &plugin,
            r#"{"name":"bad-entry","magpie":{"page":{"file":"page/index.js"}}}"#,
        );
        write_page(&plugin, "page/index.js", "console.log(1)");
        assert!(inspect_installed_package(&plugin).is_err());

        let plugin = root.path().join("missing-entry");
        write_package(
            &plugin,
            r#"{"name":"missing-entry","magpie":{"page":{"file":"page/index.html"}}}"#,
        );
        assert!(inspect_installed_package(&plugin).is_err());
    }

    #[test]
    fn refresh_rediscovers_pages_permissions_actions_and_panels() {
        use serde_json::json;

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let plugin = paths.root().join("local-page");
        write_package(
            &plugin,
            r#"{"name":"local-page","magpie":{"page":{"file":"index.html"},"permissions":["usage:summary"]}}"#,
        );
        write_page(&plugin, "index.html", "<html></html>");
        write_page(&plugin, "panel.html", "<html></html>");

        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "local-page".to_string(),
                spec: plugin.to_string_lossy().to_string(),
                package_name: "local-page".to_string(),
                display_name: "Local Page".to_string(),
                source_type: "local".to_string(),
                local_path: plugin.to_string_lossy().to_string(),
                enabled: true,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let refreshed = refresh_installed_plugins(&db, &paths).unwrap();
        assert_eq!(refreshed[0].kind, PluginKind::Page);
        assert_eq!(refreshed[0].pages.len(), 1);
        assert_eq!(refreshed[0].permissions, vec!["usage:summary"]);

        write_package(
            &plugin,
            r#"{"name":"local-page","magpie":{"pages":[{"file":"index.html"},{"file":"other.html"}],"permissions":["usage:day"],"actions":[{"id":"refresh","menu":"provider"}],"panels":[{"slot":"settings","file":"panel.html"}]}}"#,
        );
        write_page(&plugin, "other.html", "<html></html>");
        let refreshed = refresh_installed_plugins(&db, &paths).unwrap();
        assert_eq!(refreshed[0].pages.len(), 2);
        assert_eq!(refreshed[0].permissions, vec!["usage:day"]);
        assert_eq!(refreshed[0].actions.len(), 1);
        assert_eq!(refreshed[0].actions[0].id, "refresh");
        assert_eq!(refreshed[0].panels.len(), 1);
        assert_eq!(refreshed[0].panels[0].id, "settings-1");

        // A broken package keeps its last known pages and gains lastError.
        write_package(
            &plugin,
            &json!({"name": "local-page", "magpie": {"page": {"file": "../escape.html"}}})
                .to_string(),
        );
        let refreshed = refresh_installed_plugins(&db, &paths).unwrap();
        assert_eq!(refreshed[0].pages.len(), 2);
        assert!(refreshed[0].last_error.is_some());
    }

    #[test]
    fn packages_without_a_magpie_block_fall_back_to_the_description() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("plain-provider");
        write_package(
            &plugin,
            r#"{"name":"plain-provider","version":"1.0.0","description":"Signs in to a provider","main":"index.js","exports":{"./provider":{"import":"./dist/provider.js"}}}"#,
        );

        let inspection = inspect_installed_package(&plugin).unwrap();
        assert_eq!(inspection.kind, PluginKind::Provider);
        assert!(inspection.providers.is_empty());
        assert_eq!(
            inspection.summary.get("en").map(String::as_str),
            Some("Signs in to a provider")
        );
    }

    #[test]
    fn refresh_keeps_known_providers_when_package_json_has_no_magpie_block() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let plugin = paths.root().join("plain-provider");
        write_package(
            &plugin,
            r#"{"name":"plain-provider","version":"1.0.0","description":"A plain provider","main":"index.js"}"#,
        );

        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "plain-provider".to_string(),
                spec: plugin.to_string_lossy().to_string(),
                package_name: "plain-provider".to_string(),
                source_type: "local".to_string(),
                local_path: plugin.to_string_lossy().to_string(),
                enabled: true,
                providers: vec!["kept-channel".to_string()],
                icon: "kept-icon".to_string(),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let refreshed = refresh_installed_plugins(&db, &paths).unwrap();
        assert_eq!(refreshed[0].providers, vec!["kept-channel"]);
        assert_eq!(refreshed[0].icon, "kept-icon");
        assert_eq!(
            refreshed[0].summary.get("en").map(String::as_str),
            Some("A plain provider")
        );
    }

    #[test]
    fn refresh_backfills_missing_metadata_from_the_local_market_cache() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let plugin = paths.root().join("bare-provider");
        write_package(
            &plugin,
            r#"{"name":"bare-provider","version":"1.0.0","main":"index.js"}"#,
        );

        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "bare-provider".to_string(),
                spec: plugin.to_string_lossy().to_string(),
                package_name: "bare-provider".to_string(),
                source_type: "local".to_string(),
                local_path: plugin.to_string_lossy().to_string(),
                enabled: true,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        market::write_market_cache(
            &paths,
            "test-market",
            &[market::MarketListing {
                package: "bare-provider".to_string(),
                name: "Bare".to_string(),
                icon: "bare".to_string(),
                providers: vec!["bare-api".to_string()],
                summary: BTreeMap::from([("en".to_string(), "Cached summary".to_string())]),
                ..market::MarketListing::default()
            }],
        )
        .unwrap();

        let refreshed = refresh_installed_plugins(&db, &paths).unwrap();
        assert_eq!(refreshed[0].providers, vec!["bare-api"]);
        assert_eq!(refreshed[0].icon, "bare");
        assert_eq!(
            refreshed[0].summary.get("en").map(String::as_str),
            Some("Cached summary")
        );
    }

    #[test]
    fn missing_market_metadata_only_checks_providers_for_provider_plugins() {
        let page = InstalledPluginRecord {
            kind: PluginKind::Page,
            summary: BTreeMap::from([("en".to_string(), "Page".to_string())]),
            icon: "page-icon".to_string(),
            ..InstalledPluginRecord::default()
        };
        assert!(!missing_market_metadata(&page));

        let page_without_summary = InstalledPluginRecord {
            kind: PluginKind::Page,
            icon: "page-icon".to_string(),
            ..InstalledPluginRecord::default()
        };
        assert!(missing_market_metadata(&page_without_summary));

        let provider_without_providers = InstalledPluginRecord {
            kind: PluginKind::Provider,
            summary: BTreeMap::from([("en".to_string(), "Provider".to_string())]),
            icon: "provider-icon".to_string(),
            ..InstalledPluginRecord::default()
        };
        assert!(missing_market_metadata(&provider_without_providers));

        let provider_entry_without_providers = InstalledPluginRecord {
            kind: PluginKind::Unknown,
            has_provider_entry: true,
            summary: BTreeMap::from([("en".to_string(), "Provider".to_string())]),
            icon: "provider-icon".to_string(),
            ..InstalledPluginRecord::default()
        };
        assert!(missing_market_metadata(&provider_entry_without_providers));
    }

    #[test]
    fn cached_refresh_reuses_unchanged_packages_and_detects_edits() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let plugin = paths.root().join("cached-page");
        write_package(
            &plugin,
            r#"{"name":"cached-page","version":"1.0.0","description":"First summary","magpie":{"page":{"file":"index.html"},"icon":"page-icon"}}"#,
        );
        write_page(&plugin, "index.html", "<html></html>");

        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "cached-page".to_string(),
                spec: plugin.to_string_lossy().to_string(),
                package_name: "cached-page".to_string(),
                source_type: "local".to_string(),
                local_path: plugin.to_string_lossy().to_string(),
                enabled: true,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let first = refresh_installed_plugins_cached(&db, &paths).unwrap();
        assert_eq!(first[0].kind, PluginKind::Page);
        assert_eq!(first[0].version, "1.0.0");
        assert_eq!(
            first[0].summary.get("en").map(String::as_str),
            Some("First summary")
        );
        let cache_key = installed_refresh_cache_key(&plugin);
        assert!(installed_refresh_stamps()
            .lock()
            .unwrap()
            .contains_key(&cache_key));

        let second = refresh_installed_plugins_cached(&db, &paths).unwrap();
        assert_eq!(second, first);

        // A content change with a different length invalidates the stamp.
        write_package(
            &plugin,
            r#"{"name":"cached-page","version":"1.0.1","description":"Updated summary with more text","magpie":{"page":{"file":"index.html"},"icon":"page-icon"}}"#,
        );
        let third = refresh_installed_plugins_cached(&db, &paths).unwrap();
        assert_eq!(third[0].version, "1.0.1");
        assert_eq!(
            third[0].summary.get("en").map(String::as_str),
            Some("Updated summary with more text")
        );

        // A broken package records the error and drops its stamp so the next
        // call always retries.
        write_package(&plugin, r#"{"name":"cached-page", broken"#);
        let broken = refresh_installed_plugins_cached(&db, &paths).unwrap();
        assert!(broken[0].last_error.is_some());
        assert!(!installed_refresh_stamps()
            .lock()
            .unwrap()
            .contains_key(&cache_key));

        write_package(
            &plugin,
            r#"{"name":"cached-page","version":"1.0.1","description":"Updated summary with more text","magpie":{"page":{"file":"index.html"},"icon":"page-icon"}}"#,
        );
        let recovered = refresh_installed_plugins_cached(&db, &paths).unwrap();
        assert!(recovered[0].last_error.is_none());
        assert!(installed_refresh_stamps()
            .lock()
            .unwrap()
            .contains_key(&cache_key));

        clear_installed_refresh_cache();
        assert!(!installed_refresh_stamps()
            .lock()
            .unwrap()
            .contains_key(&cache_key));
        let after_clear = refresh_installed_plugins_cached(&db, &paths).unwrap();
        assert_eq!(after_clear, recovered);
    }

    #[test]
    fn dist_install_specs_are_relative_to_the_packages_dir() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let tarball = paths
            .dist_tarball_dir()
            .join("magpie-community-page-day-card-0.3.5.tgz");

        assert_eq!(
            dist_install_spec(&paths, &tarball).unwrap(),
            "./.dist-tarballs/magpie-community-page-day-card-0.3.5.tgz"
        );
        assert!(dist_install_spec(&paths, &root.path().join("outside.tgz")).is_err());
    }

    #[test]
    fn package_targets_are_the_bun_workspace_or_the_local_path() {
        let paths = PluginPaths::new(tempfile::tempdir().unwrap().path());
        let npm = InstalledPluginRecord {
            source_type: "npm".to_string(),
            package_name: "@scope/demo".to_string(),
            ..InstalledPluginRecord::default()
        };
        assert_eq!(
            plugin_target_path(&paths, &npm),
            paths
                .packages_dir()
                .join("node_modules")
                .join("@scope/demo")
        );

        let local = InstalledPluginRecord {
            source_type: "local".to_string(),
            local_path: "/tmp/demo".to_string(),
            ..InstalledPluginRecord::default()
        };
        assert_eq!(
            plugin_target_path(&paths, &local),
            PathBuf::from("/tmp/demo")
        );
    }

    fn write_reader_package(dir: &Path, readers_json: &str, extra: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("reader.js"), "// mock reader").unwrap();
        write_package(
            dir,
            &format!(
                r#"{{"name":"reader-demo","version":"1.0.0","aiToolbox":{{"readers":{readers_json}}}{extra}}}"#
            ),
        );
    }

    #[test]
    fn parses_ai_toolbox_readers_and_classifies_a_pure_reader_package() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("reader-demo");
        write_reader_package(
            &dir,
            r#"[{
                "id": "qoder-transcripts",
                "protocolVersion": 1,
                "runtime": "node",
                "entry": "./reader.js",
                "capabilities": ["read", "discover", "read", "stat"],
                "supports": [{
                    "sourceKind": "qoder-cli",
                    "tools": [" Qoder ", "qoder", "", "QODER"]
                }]
            }]"#,
            "",
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(inspection.contributions.has_readers);
        assert!(!inspection.has_provider_entry);
        assert!(inspection.providers.is_empty());
        assert_eq!(inspection.readers.len(), 1);
        let reader = &inspection.readers[0];
        assert_eq!(reader.id, "qoder-transcripts");
        assert_eq!(reader.protocol_version, 1);
        assert_eq!(reader.runtime, "node");
        assert_eq!(reader.entry, "reader.js");
        assert_eq!(
            reader.capabilities,
            vec![
                "read".to_string(),
                "discover".to_string(),
                "stat".to_string()
            ]
        );
        assert_eq!(reader.supports.len(), 1);
        assert_eq!(reader.supports[0].source_kind, "qoder-cli");
        assert_eq!(reader.supports[0].tools, vec!["qoder".to_string()]);

        // A provider package that also declares a reader keeps its kind and
        // still exposes the reader.
        let mixed = root.path().join("mixed");
        write_reader_package(
            &mixed,
            r#"[{
                "id": "extra",
                "protocolVersion": 1,
                "runtime": "binary",
                "entry": "reader.js",
                "capabilities": ["discover"],
                "supports": [{"sourceKind": "qoder-cli"}]
            }]"#,
            r#","main":"index.js""#,
        );
        fs::write(mixed.join("index.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&mixed).unwrap();
        assert_eq!(inspection.kind, PluginKind::Provider);
        assert!(inspection.contributions.has_readers);
        assert_eq!(inspection.readers.len(), 1);
    }

    #[test]
    fn invalid_reader_entries_are_skipped_and_a_reader_only_package_fails_clearly() {
        let root = tempfile::tempdir().unwrap();

        // One valid reader survives next to an invalid one.
        let mixed = root.path().join("mixed");
        write_reader_package(
            &mixed,
            r#"[
                {"id":"Bad Id","protocolVersion":1,"runtime":"node","entry":"reader.js",
                 "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]},
                {"id":"good","protocolVersion":1,"runtime":"node","entry":"reader.js",
                 "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}
            ]"#,
            "",
        );
        let inspection = inspect_installed_package(&mixed).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert_eq!(inspection.readers.len(), 1);
        assert_eq!(inspection.readers[0].id, "good");

        let only_invalid = root.path().join("only-invalid");
        write_reader_package(
            &only_invalid,
            r#"[{"id":"bad id","protocolVersion":1,"runtime":"node","entry":"reader.js",
                 "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}]"#,
            "",
        );
        let error = inspect_installed_package(&only_invalid).unwrap_err();
        assert!(error.contains("Invalid aiToolbox.readers"), "{error}");
        assert!(error.contains("invalid reader id"), "{error}");
    }

    #[test]
    fn reader_manifests_reject_bad_versions_runtimes_capabilities_and_paths() {
        let root = tempfile::tempdir().unwrap();

        for (name, reader) in [
            (
                "bad-version",
                r#"{"id":"r","protocolVersion":2,"runtime":"node","entry":"reader.js",
                    "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}"#,
            ),
            (
                "bad-runtime",
                r#"{"id":"r","protocolVersion":1,"runtime":"python","entry":"reader.js",
                    "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}"#,
            ),
            (
                "bad-capability",
                r#"{"id":"r","protocolVersion":1,"runtime":"node","entry":"reader.js",
                    "capabilities":["discover","write"],"supports":[{"sourceKind":"qoder-cli"}]}"#,
            ),
            (
                "empty-capabilities",
                r#"{"id":"r","protocolVersion":1,"runtime":"node","entry":"reader.js",
                    "capabilities":[],"supports":[{"sourceKind":"qoder-cli"}]}"#,
            ),
            (
                "escape",
                r#"{"id":"r","protocolVersion":1,"runtime":"node","entry":"../outside.js",
                    "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}"#,
            ),
            (
                "backslash",
                r#"{"id":"r","protocolVersion":1,"runtime":"node","entry":"sub\\reader.js",
                    "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}"#,
            ),
            (
                "absolute",
                r#"{"id":"r","protocolVersion":1,"runtime":"node","entry":"/etc/passwd",
                    "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}"#,
            ),
            (
                "bad-source-kind",
                r#"{"id":"r","protocolVersion":1,"runtime":"node","entry":"reader.js",
                    "capabilities":["discover"],"supports":[{"sourceKind":"Qoder CLI"}]}"#,
            ),
            (
                "empty-supports",
                r#"{"id":"r","protocolVersion":1,"runtime":"node","entry":"reader.js",
                    "capabilities":["discover"],"supports":[]}"#,
            ),
        ] {
            let dir = root.path().join(format!("invalid-{name}"));
            write_reader_package(&dir, &format!("[{reader}]"), "");
            let error =
                inspect_installed_package(&dir).expect_err(&format!("{name} must be rejected"));
            assert!(
                error.contains("Invalid aiToolbox.readers"),
                "{name}: {error}"
            );
        }

        // A reader entry must be a real file inside the package.
        let missing = root.path().join("missing-entry");
        fs::create_dir_all(&missing).unwrap();
        write_package(
            &missing,
            r#"{"name":"missing","aiToolbox":{"readers":[{
                "id":"r","protocolVersion":1,"runtime":"node","entry":"nope.js",
                "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}]}}"#,
        );
        let error = inspect_installed_package(&missing).unwrap_err();
        assert!(error.contains("Invalid aiToolbox.readers"), "{error}");
    }

    #[test]
    fn readers_are_not_read_from_the_magpie_namespace() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("magpie-readers");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("reader.js"), "// mock").unwrap();
        write_package(
            &dir,
            r#"{"name":"magpie-readers","magpie":{"readers":[{
                "id":"r","protocolVersion":1,"runtime":"node","entry":"reader.js",
                "capabilities":["discover"],"supports":[{"sourceKind":"qoder-cli"}]}]}}"#,
        );
        let inspection = inspect_installed_package(&dir).unwrap();
        assert!(inspection.readers.is_empty());
        assert!(!inspection.contributions.has_readers);
        assert_eq!(inspection.kind, PluginKind::Unknown);
    }

    #[test]
    fn a_pure_reader_package_never_reaches_the_bun_host() {
        use crate::plugins::bun_host::BunHost;
        use crate::plugins::bun_runtime::BunRuntime;
        use crate::plugins::store;
        use std::sync::Arc;

        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("reader-only");
        write_reader_package(
            &package,
            r#"[{
                "id": "r",
                "protocolVersion": 1,
                "runtime": "node",
                "entry": "reader.js",
                "capabilities": ["discover", "stat", "read"],
                "supports": [{"sourceKind": "qoder-cli"}]
            }]"#,
            "",
        );
        let inspection = inspect_installed_package(&package).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);

        let db = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path().join("appdata"));
        let runtime = Arc::new(BunRuntime::new(db.clone(), paths.clone()));
        let host = BunHost::new(db.clone(), paths.clone(), runtime);
        store::upsert_installed_plugin(
            &db,
            &record_from_inspection(
                "reader-only".to_string(),
                "reader-only".to_string(),
                "local",
                None,
                package.to_string_lossy().to_string(),
                inspection,
            ),
        )
        .unwrap();

        assert!(host.host_plugin_items().unwrap().is_empty());
    }

    fn write_extension_package(dir: &Path, ai_toolbox: &str, extra: &str) {
        fs::create_dir_all(dir.join("tab")).unwrap();
        fs::write(dir.join("tab/index.html"), "<html></html>").unwrap();
        fs::write(dir.join("tab/icon.svg"), "<svg></svg>").unwrap();
        write_package(
            dir,
            &format!(
                r#"{{"name":"board-extension","version":"1.0.0","aiToolbox":{ai_toolbox}{extra}}}"#
            ),
        );
    }

    #[test]
    fn parses_tabs_fs_roots_and_network_hosts_and_classifies_an_extension() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("board-extension");
        write_extension_package(
            &dir,
            r##"{
                "tabs": [
                    {"id":"board","title":"Board","titles":{"zh":"看板"},
                     "entry":"tab/index.html","icon":"tab/icon.svg"},
                    {"id":"plain","entry":"tab/index.html","keepAlive":false},
                    {"id":"Bad Id","entry":"tab/index.html"},
                    {"id":"escape","entry":"../outside.html"},
                    {"id":"board","entry":"tab/index.html"}
                ],
                "permissions": ["fs:read", "net:fetch", "fs:read"],
                "fsRoots": [
                    {"id":"notes","path":"~/Notes","kind":"dir","mode":"read",
                     "label":"Notes","reason":"Search my notes"},
                    {"id":"single","path":"/tmp/single.txt","kind":"file","mode":"readwrite"},
                    {"id":"bad id","path":"/tmp"},
                    {"id":"bad-kind","path":"/tmp","kind":"symlink"},
                    {"id":"bad-mode","path":"/tmp","mode":"write"}
                ],
                "net": {"allowHosts": [
                    "API.Example.com", "*.widgets.example.com", "127.0.0.1",
                    "::1", "*", "http://evil.example", "bad host", ""
                ]}
            }"##,
            r#","magpie":{"permissions":["fs:read","usage:summary"]}"#,
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(inspection.contributions.has_tabs);
        assert!(!inspection.contributions.has_readers);
        assert!(inspection.is_page_only());
        assert_eq!(inspection.tabs.len(), 2);
        assert_eq!(inspection.tabs[0].id, "board");
        assert_eq!(inspection.tabs[0].entry_file, "tab/index.html");
        assert_eq!(
            inspection.tabs[0].icon_file.as_deref(),
            Some("tab/icon.svg")
        );
        assert!(inspection.tabs[0].keep_alive);
        assert_eq!(inspection.tabs[0].titles["zh"], "看板");
        assert_eq!(inspection.tabs[1].id, "plain");
        assert!(!inspection.tabs[1].keep_alive);

        assert_eq!(
            inspection.permissions,
            vec![
                "fs:read".to_string(),
                "usage:summary".to_string(),
                "net:fetch".to_string()
            ]
        );
        assert_eq!(inspection.fs_roots.len(), 2);
        assert_eq!(inspection.fs_roots[0].id, "notes");
        assert_eq!(inspection.fs_roots[0].kind, "dir");
        assert_eq!(inspection.fs_roots[0].mode, "read");
        assert_eq!(inspection.fs_roots[1].kind, "file");
        assert_eq!(inspection.fs_roots[1].mode, "readwrite");
        assert_eq!(
            inspection.net_allow_hosts,
            vec![
                "api.example.com".to_string(),
                "*.widgets.example.com".to_string(),
                "127.0.0.1".to_string(),
                "::1".to_string()
            ]
        );

        // The same declarations survive a record round-trip (old records did
        // not have these fields, so they must also default cleanly).
        let record = record_from_inspection(
            "board-extension".to_string(),
            dir.to_string_lossy().to_string(),
            "local",
            None,
            dir.to_string_lossy().to_string(),
            inspection,
        );
        assert_eq!(record.tabs.len(), 2);
        assert_eq!(record.fs_roots.len(), 2);
        assert_eq!(record.net_allow_hosts.len(), 4);
        assert!(record.is_page_only());
    }

    #[test]
    fn extension_tabs_win_over_a_magpie_page_but_a_provider_stays_a_provider() {
        let root = tempfile::tempdir().unwrap();

        let page_and_tabs = root.path().join("page-and-tabs");
        write_extension_package(
            &page_and_tabs,
            r#"{"tabs":[{"id":"board","entry":"tab/index.html"}]}"#,
            r#","magpie":{"page":{"file":"tab/index.html"}}"#,
        );
        let inspection = inspect_installed_package(&page_and_tabs).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(!inspection.pages.is_empty());
        assert!(inspection.is_page_only());

        let provider_with_tabs = root.path().join("provider-with-tabs");
        write_extension_package(
            &provider_with_tabs,
            r#"{"tabs":[{"id":"board","entry":"tab/index.html"}]}"#,
            r#","main":"index.js""#,
        );
        fs::write(provider_with_tabs.join("index.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&provider_with_tabs).unwrap();
        assert_eq!(inspection.kind, PluginKind::Provider);
        assert!(!inspection.is_page_only());
    }

    #[test]
    fn a_package_with_only_invalid_tabs_fails_with_the_tab_reason() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("broken-tabs");
        write_extension_package(
            &dir,
            r#"{"tabs":[
                {"id":"Bad Id","entry":"tab/index.html"},
                {"id":"escape","entry":"../outside.html"}
            ]}"#,
            "",
        );
        let error = inspect_installed_package(&dir).unwrap_err();
        assert!(error.contains("Invalid aiToolbox.tabs"), "{error}");
        assert!(error.contains("invalid tab id"), "{error}");
    }

    #[test]
    fn parses_gateway_widgets_and_classifies_a_widget_only_extension() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("widget-extension");
        fs::create_dir_all(dir.join("widget")).unwrap();
        fs::write(dir.join("widget/index.html"), "<html></html>").unwrap();
        fs::write(dir.join("widget/other.html"), "<html></html>").unwrap();
        write_package(
            &dir,
            r##"{
                "name":"widget-extension",
                "version":"1.0.0",
                "aiToolbox":{
                    "gatewayWidgets":[
                        {"id":"usage-card","title":"Usage","titles":{"zh":"用量"},
                         "entry":"widget/index.html","replaces":["trend","overview","trend"],
                         "defaultSpan":"half","defaultHeight":1200},
                        {"id":"compact","entryFile":"widget/other.html","defaultHeight":40},
                        {"id":"Bad Id","entry":"widget/index.html"},
                        {"id":"usage-card","entry":"widget/index.html"},
                        {"id":"bad-replaces","entry":"widget/index.html","replaces":["trend","bogus"]},
                        {"id":"bad-span","entry":"widget/index.html","defaultSpan":"wide"},
                        {"id":"missing-entry"},
                        {"id":"escape","entry":"../outside.html"}
                    ],
                    "permissions":["gateway:stats:read"]
                }
            }"##,
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(inspection.contributions.has_gateway_widgets);
        assert!(inspection.is_page_only());
        assert_eq!(inspection.gateway_widgets.len(), 2);
        let usage = &inspection.gateway_widgets[0];
        assert_eq!(usage.id, "usage-card");
        assert_eq!(usage.title, "Usage");
        assert_eq!(usage.titles.get("zh").map(String::as_str), Some("用量"));
        assert_eq!(usage.entry_file, "widget/index.html");
        assert_eq!(usage.replaces, vec!["trend", "overview"]);
        assert_eq!(usage.default_span, "half");
        assert_eq!(usage.default_height, 960);
        let compact = &inspection.gateway_widgets[1];
        assert_eq!(compact.id, "compact");
        assert_eq!(compact.entry_file, "widget/other.html");
        assert!(compact.replaces.is_empty());
        assert_eq!(compact.default_span, "full");
        assert_eq!(compact.default_height, 80);

        let record = record_from_inspection(
            "widget-extension".to_string(),
            dir.to_string_lossy().to_string(),
            "local",
            None,
            dir.to_string_lossy().to_string(),
            inspection,
        );
        assert_eq!(record.gateway_widgets.len(), 2);
        assert!(record.contributions.has_gateway_widgets);
        assert!(record.is_page_only());

        // Old records without the field stay compatible.
        let legacy: InstalledPluginRecord = serde_json::from_value(serde_json::json!({
            "id": "legacy",
            "spec": "legacy",
            "packageName": "legacy",
            "displayName": "Legacy",
            "version": "1.0.0",
            "kind": "provider",
            "enabled": true,
            "sourceType": "npm"
        }))
        .unwrap();
        assert!(legacy.gateway_widgets.is_empty());
        assert!(!legacy.contributions.has_gateway_widgets);
    }

    #[test]
    fn a_package_with_only_invalid_gateway_widgets_fails_with_the_widget_reason() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("broken-widgets");
        write_extension_package(
            &dir,
            r#"{"gatewayWidgets":[
                {"id":"Bad Id","entry":"widget/index.html"},
                {"id":"escape","entry":"../outside.html"}
            ]}"#,
            "",
        );
        let error = inspect_installed_package(&dir).unwrap_err();
        assert!(
            error.contains("Invalid aiToolbox.gatewayWidgets"),
            "{error}"
        );
        assert!(error.contains("invalid gateway widget id"), "{error}");
    }

    #[test]
    fn gateway_widgets_beside_a_provider_do_not_turn_it_into_a_page_only_package() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("provider-with-widget");
        write_extension_package(
            &dir,
            r#"{"gatewayWidgets":[{"id":"usage-card","entry":"widget/index.html"}]}"#,
            r#","main":"index.js""#,
        );
        fs::create_dir_all(dir.join("widget")).unwrap();
        fs::write(dir.join("widget/index.html"), "<html></html>").unwrap();
        fs::write(dir.join("index.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Provider);
        assert!(!inspection.is_page_only());
        assert_eq!(inspection.gateway_widgets.len(), 1);
    }

    #[test]
    fn allow_hosts_accept_hosts_wildcards_and_ip_literals_only() {
        for valid in [
            "api.example.com",
            "API.Example.com",
            "*.example.com",
            "localhost",
            "127.0.0.1",
            "::1",
            "2001:db8::1",
        ] {
            assert!(
                normalize_allow_host(valid).is_some(),
                "{valid} must be accepted"
            );
        }
        for invalid in [
            "",
            " ",
            "*",
            "http://example.com",
            "example.com/path",
            "example.com?q=1",
            "user@example.com",
            "example.com:443",
            "*.com*",
            "bad host",
            "-example.com",
            "example..com",
        ] {
            assert!(
                normalize_allow_host(invalid).is_none(),
                "{invalid} must be refused"
            );
        }
        assert_eq!(
            normalize_allow_host("  API.Example.COM  ").as_deref(),
            Some("api.example.com")
        );
        assert_eq!(
            normalize_allow_host("*.Widgets.Example.Com").as_deref(),
            Some("*.widgets.example.com")
        );
    }

    #[test]
    fn a_tray_only_package_is_an_extension_and_needs_no_bun() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("tray-only");
        write_package(
            &dir,
            r#"{
                "name": "tray-only",
                "version": "1.0.0",
                "aiToolbox": {
                    "permissions": ["tray:menu"],
                    "tray": {
                        "title": "Demo",
                        "titles": { "zh": "演示" },
                        "items": [
                            { "id": "run", "title": "Run", "action": "event" },
                            { "type": "separator" },
                            {
                                "type": "check",
                                "id": "flag",
                                "title": "Flag",
                                "checked": true
                            },
                            {
                                "type": "submenu",
                                "title": "More",
                                "children": [
                                    { "id": "open", "title": "Open", "action": "openTab", "tabId": "board" }
                                ]
                            }
                        ]
                    }
                }
            }"#,
        );

        let inspection = inspect_installed_package(&dir).unwrap();
        assert_eq!(inspection.kind, PluginKind::Extension);
        assert!(inspection.contributions.has_tray);
        assert!(!inspection.contributions.has_tabs);
        assert!(inspection.is_page_only());
        let tray = inspection.tray.as_ref().expect("tray manifest");
        assert_eq!(tray.title, "Demo");
        assert_eq!(tray.titles["zh"], "演示");
        assert_eq!(tray.items.len(), 4);
        // `type` is an alias, missing actions default to `event`, and the
        // default `enabled` is true.
        assert_eq!(tray.items[1].kind, "separator");
        assert_eq!(tray.items[0].action, "event");
        assert!(tray.items[0].enabled);
        assert_eq!(tray.items[3].children[0].action, "openTab");

        let record = record_from_inspection(
            "tray-only".to_string(),
            dir.to_string_lossy().to_string(),
            "local",
            None,
            dir.to_string_lossy().to_string(),
            inspection,
        );
        assert_eq!(record.tray.as_ref().unwrap().items.len(), 4);
        assert!(record.is_page_only());
    }

    #[test]
    fn tray_menus_are_validated_with_the_same_rules_as_runtime_updates() {
        let valid: Value = serde_json::from_str(
            r#"{
                "title": "Menu",
                "items": [
                    { "id": "run", "title": "Run" },
                    {
                        "kind": "submenu",
                        "title": "More",
                        "children": [{ "kind": "check", "id": "flag", "title": "Flag" }]
                    },
                    { "kind": "separator" }
                ]
            }"#,
        )
        .unwrap();
        let mut tray: PluginTrayManifest = serde_json::from_value(valid).unwrap();
        normalise_tray_items(&mut tray.items);
        assert!(validate_tray_items(&tray.items).is_ok());

        let rejected = [
            // Unknown kind.
            r#"[{"kind":"toggle","title":"Toggle"}]"#,
            // Missing title.
            r#"[{"id":"run"}]"#,
            // Invalid id.
            r#"[{"id":"Bad Id","title":"Run"}]"#,
            // Duplicate id across levels.
            r#"[{"id":"run","title":"Run"},{"kind":"submenu","title":"More",
                "children":[{"id":"run","title":"Again"}]}]"#,
            // Unknown action.
            r#"[{"id":"run","title":"Run","action":"explode"}]"#,
            // openWindow without a URL, and with a non-http URL.
            r#"[{"id":"run","title":"Run","action":"openWindow"}]"#,
            r#"[{"id":"run","title":"Run","action":"openWindow","url":"file:///etc/passwd"}]"#,
            // A third menu level.
            r#"[{"kind":"submenu","title":"One","children":[
                {"kind":"submenu","title":"Two","children":[
                    {"id":"run","title":"Run"}
                ]}
            ]}]"#,
            // Children on a plain item.
            r#"[{"id":"run","title":"Run","children":[{"id":"nested","title":"Nested"}]}]"#,
            // Children on a separator.
            r#"[{"kind":"separator","children":[{"id":"nested","title":"Nested"}]}]"#,
        ];
        for raw in rejected {
            let mut items: Vec<PluginTrayMenuItem> = serde_json::from_str(raw).unwrap();
            normalise_tray_items(&mut items);
            assert!(validate_tray_items(&items).is_err(), "must reject: {raw}");
        }

        let long_title = "a".repeat(MAX_TRAY_TITLE_CHARS + 1);
        let long = vec![PluginTrayMenuItem {
            id: "run".to_string(),
            title: long_title,
            ..PluginTrayMenuItem::default()
        }];
        assert!(validate_tray_items(&long).is_err());
    }

    #[test]
    fn tray_menus_are_capped_across_nested_levels() {
        // 32 submenus with one child each is exactly 64 items; one more
        // top-level item is over the cap. The validator must count nested
        // entries, not just top-level ones.
        let items = (0..32)
            .map(|index| PluginTrayMenuItem {
                kind: "submenu".to_string(),
                title: format!("Menu {index}"),
                children: vec![PluginTrayMenuItem {
                    id: format!("item-{index}"),
                    title: "Item".to_string(),
                    ..PluginTrayMenuItem::default()
                }],
                ..PluginTrayMenuItem::default()
            })
            .collect::<Vec<_>>();
        // 64 items exactly is allowed.
        assert_eq!(items.len() * 2, MAX_TRAY_ITEMS);
        assert!(validate_tray_items(&items).is_ok());

        let too_many = (0..MAX_TRAY_ITEMS + 1)
            .map(|index| PluginTrayMenuItem {
                id: format!("item-{index}"),
                title: "Item".to_string(),
                ..PluginTrayMenuItem::default()
            })
            .collect::<Vec<_>>();
        let error = validate_tray_items(&too_many).unwrap_err();
        assert!(error.contains("at most"), "{error}");
    }

    #[test]
    fn workspace_snapshot_restores_existing_files_and_removes_new_ones() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages");
        fs::create_dir_all(&packages).unwrap();
        fs::write(packages.join("package.json"), b"{\"dependencies\":{}}").unwrap();
        fs::write(packages.join("bun.lock"), b"{\"lockfileVersion\":1}").unwrap();

        let snapshot = WorkspaceDepsSnapshot::capture(&packages);
        fs::write(
            packages.join("package.json"),
            b"{\"dependencies\":{\"bad\":\"1\"}}",
        )
        .unwrap();
        fs::write(packages.join("bun.lock"), b"garbage").unwrap();
        snapshot.restore().unwrap();

        assert_eq!(
            fs::read(packages.join("package.json")).unwrap(),
            b"{\"dependencies\":{}}"
        );
        assert_eq!(
            fs::read(packages.join("bun.lock")).unwrap(),
            b"{\"lockfileVersion\":1}"
        );

        // A bun.lock that did not exist before the mutation is deleted again.
        fs::remove_file(packages.join("bun.lock")).unwrap();
        let snapshot = WorkspaceDepsSnapshot::capture(&packages);
        fs::write(packages.join("bun.lock"), b"{\"lockfileVersion\":1}").unwrap();
        snapshot.restore().unwrap();
        assert!(!packages.join("bun.lock").exists());
    }

    #[test]
    fn a_different_local_tarball_dependency_is_detected() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages");
        fs::create_dir_all(&packages).unwrap();
        let write_dependency = |dependency: &str| {
            let body = serde_json::json!({
                "dependencies": {
                    "@magpie-community/demo": dependency
                }
            });
            fs::write(packages.join("package.json"), body.to_string()).unwrap();
        };

        // The same tarball is not a conflict.
        write_dependency("./.dist-tarballs/demo-1.0.0.tgz");
        assert!(!package_has_different_local_tarball_dep(
            &packages,
            "@magpie-community/demo",
            "./.dist-tarballs/demo-1.0.0.tgz"
        ));

        // Another local tarball is.
        assert!(package_has_different_local_tarball_dep(
            &packages,
            "@magpie-community/demo",
            "./.dist-tarballs/demo-2.0.0.tgz"
        ));

        // A semver range is not a local tarball.
        write_dependency("^1.0.0");
        assert!(!package_has_different_local_tarball_dep(
            &packages,
            "@magpie-community/demo",
            "./.dist-tarballs/demo-2.0.0.tgz"
        ));

        // `file:` and backslash spellings of the same path do not conflict,
        // while a different backslash path still does.
        write_dependency("file:.dist-tarballs\\demo-1.0.0.tgz");
        assert!(!package_has_different_local_tarball_dep(
            &packages,
            "@magpie-community/demo",
            "./.dist-tarballs/demo-1.0.0.tgz"
        ));
        assert!(package_has_different_local_tarball_dep(
            &packages,
            "@magpie-community/demo",
            "./.dist-tarballs/demo-2.0.0.tgz"
        ));
        write_dependency(".\\.dist-tarballs\\demo-1.0.0.tgz");
        assert!(package_has_different_local_tarball_dep(
            &packages,
            "@magpie-community/demo",
            "./.dist-tarballs/demo-2.0.0.tgz"
        ));
    }

    #[test]
    fn unsupported_package_is_reported_as_a_platform_mismatch_and_rolled_back() {
        for state in ["missing", "empty"] {
            let root = tempfile::tempdir().unwrap();
            let paths = PluginPaths::new(root.path());
            let packages = paths.packages_dir();
            fs::create_dir_all(packages.join("node_modules/keep")).unwrap();
            let original_package_json = b"{\"name\":\"ai-toolbox-plugins\",\"private\":true,\"dependencies\":{\"keep\":\"^1.0.0\"}}\n".to_vec();
            let original_lock = b"{\"lockfileVersion\":1,\"keep\":true}\n".to_vec();
            fs::write(packages.join("package.json"), &original_package_json).unwrap();
            fs::write(packages.join("bun.lock"), &original_lock).unwrap();

            let snapshot = WorkspaceDepsSnapshot::capture(&packages);
            // Simulate `bun add` exiting 0 after writing the dependency and
            // lockfile, while the package itself was skipped for this OS.
            fs::write(
                packages.join("package.json"),
                b"{\"name\":\"ai-toolbox-plugins\",\"private\":true,\"dependencies\":{\"keep\":\"^1.0.0\",\"magpie-antigravity-switch\":\"^1.2.3\"}}\n",
            )
            .unwrap();
            fs::write(
                packages.join("bun.lock"),
                b"{\"lockfileVersion\":1,\"switched\":true}\n",
            )
            .unwrap();
            let target = packages
                .join("node_modules")
                .join("magpie-antigravity-switch");
            if state == "empty" {
                fs::create_dir_all(&target).unwrap();
            }

            let error = finalize_workspace_package_install(
                &paths,
                &snapshot,
                Ok("magpie-antigravity-switch".to_string()),
            )
            .unwrap_err();
            assert!(
                error.contains("not supported on this platform"),
                "{state}: {error}"
            );
            assert!(
                error.contains("os") && error.contains("cpu"),
                "{state}: {error}"
            );
            assert_eq!(
                fs::read(packages.join("package.json")).unwrap(),
                original_package_json,
                "{state}: the dependency residue must be rolled back"
            );
            assert_eq!(
                fs::read(packages.join("bun.lock")).unwrap(),
                original_lock,
                "{state}: the lockfile must be rolled back"
            );
            assert!(!target.exists(), "{state}: residual directory must be gone");
            assert!(
                packages.join("node_modules/keep").is_dir(),
                "{state}: unrelated packages must be untouched"
            );
        }
        assert!(
            workspace_package_dir(&PluginPaths::new(Path::new("unused")), "../escape").is_err()
        );
    }

    #[test]
    fn unsupported_plugin_after_bun_add_rolls_back_workspace_and_residue() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let packages = paths.packages_dir();
        fs::create_dir_all(&packages).unwrap();
        let original_package_json =
            b"{\"name\":\"ai-toolbox-plugins\",\"private\":true}\n".to_vec();
        fs::write(packages.join("package.json"), &original_package_json).unwrap();
        let snapshot = WorkspaceDepsSnapshot::capture(&packages);

        // Simulate `bun add utility` succeeding and creating a package that
        // declares no plugin capabilities.
        fs::write(
            packages.join("package.json"),
            b"{\"name\":\"ai-toolbox-plugins\",\"private\":true,\"dependencies\":{\"utility\":\"^1.0.0\"}}\n",
        )
        .unwrap();
        fs::write(packages.join("bun.lock"), b"{\"lockfileVersion\":1}\n").unwrap();
        let target = packages.join("node_modules/utility");
        write_package(&target, r#"{"name":"utility","bin":{"tool":"cli.js"}}"#);

        let error =
            finalize_workspace_package_install(&paths, &snapshot, Ok("utility".to_string()))
                .unwrap_err();
        assert!(error.contains("is not a plugin"), "{error}");
        assert_eq!(
            fs::read(packages.join("package.json")).unwrap(),
            original_package_json
        );
        assert!(!packages.join("bun.lock").exists());
        assert!(!target.exists());
    }

    #[test]
    fn workspace_dependency_match_requires_the_exact_spec() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages");
        fs::create_dir_all(&packages).unwrap();
        fs::write(
            packages.join("package.json"),
            br#"{"name":"ai-toolbox-plugins","private":true,"dependencies":{"demo":"github:owner/repo"}}"#,
        )
        .unwrap();

        assert_eq!(
            workspace_dependency_spec(&packages, "demo").as_deref(),
            Some("github:owner/repo")
        );
        assert!(workspace_has_matching_dependency(
            &packages,
            "demo",
            "github:owner/repo"
        ));
        assert!(workspace_has_matching_dependency(
            &packages,
            " demo ",
            " github:owner/repo "
        ));
        assert!(!workspace_has_matching_dependency(
            &packages,
            "demo",
            "github:other/repo"
        ));
        assert!(!workspace_has_matching_dependency(
            &packages,
            "demo",
            "github:owner/repo#main"
        ));
        assert!(!workspace_has_matching_dependency(
            &packages,
            "",
            "github:owner/repo"
        ));
        assert!(!workspace_has_matching_dependency(
            &packages,
            "missing",
            "github:owner/repo"
        ));

        let empty = root.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(workspace_dependency_spec(&empty, "demo"), None);
        assert!(!workspace_has_matching_dependency(
            &empty,
            "demo",
            "github:owner/repo"
        ));
    }

    #[test]
    fn finalize_git_update_rolls_back_workspace_when_the_installed_version_is_stale() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let packages = paths.packages_dir();
        let target = packages.join("node_modules/demo-pkg");
        write_package(
            &target,
            r#"{"name":"demo-pkg","version":"1.0.0","main":"index.js","magpie":{"providers":["demo"]}}"#,
        );
        let original_package_json =
            b"{\"name\":\"ai-toolbox-plugins\",\"private\":true,\"dependencies\":{\"demo-pkg\":\"github:owner/repo\"}}\n"
                .to_vec();
        let original_lock = b"{\"lockfileVersion\":1,\"old\":true}\n".to_vec();
        fs::write(packages.join("package.json"), &original_package_json).unwrap();
        fs::write(packages.join("bun.lock"), &original_lock).unwrap();

        let snapshot = WorkspaceDepsSnapshot::capture(&packages);
        // Simulate a refresh that reported success but left the old copy.
        fs::write(
            packages.join("package.json"),
            b"{\"name\":\"ai-toolbox-plugins\",\"private\":true,\"dependencies\":{\"demo-pkg\":\"github:owner/repo\"},\"updated\":true}\n",
        )
        .unwrap();
        fs::write(packages.join("bun.lock"), b"{\"lockfileVersion\":1,\"new\":true}\n").unwrap();

        let error = finalize_git_update(
            &paths,
            &snapshot,
            Ok("demo-pkg".to_string()),
            Some("1.1.0"),
        )
        .unwrap_err();
        assert!(error.contains("still at 1.0.0"), "{error}");
        assert_eq!(
            fs::read(packages.join("package.json")).unwrap(),
            original_package_json
        );
        assert_eq!(fs::read(packages.join("bun.lock")).unwrap(), original_lock);

        // A matching version passes and keeps the new workspace files.
        let snapshot = WorkspaceDepsSnapshot::capture(&packages);
        fs::write(packages.join("bun.lock"), b"{\"lockfileVersion\":1,\"new\":true}\n").unwrap();
        let (package_name, inspection) = finalize_git_update(
            &paths,
            &snapshot,
            Ok("demo-pkg".to_string()),
            Some("1.0.0"),
        )
        .unwrap();
        assert_eq!(package_name, "demo-pkg");
        assert_eq!(inspection.version, "1.0.0");
        assert_eq!(
            fs::read(packages.join("bun.lock")).unwrap(),
            b"{\"lockfileVersion\":1,\"new\":true}\n"
        );

        // A reinstall without a version target skips the version comparison.
        let snapshot = WorkspaceDepsSnapshot::capture(&packages);
        fs::write(packages.join("bun.lock"), b"{\"lockfileVersion\":1,\"reinstalled\":true}\n")
            .unwrap();
        let (_, inspection) =
            finalize_git_update(&paths, &snapshot, Ok("demo-pkg".to_string()), None).unwrap();
        assert_eq!(inspection.version, "1.0.0");
    }

    fn workspace_plugin_record(package_name: &str) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: package_name.to_string(),
            spec: package_name.to_string(),
            package_name: package_name.to_string(),
            source_type: "npm".to_string(),
            enabled: true,
            ..InstalledPluginRecord::default()
        }
    }

    #[tokio::test]
    async fn uninstalling_the_last_workspace_package_removes_node_modules_and_the_lockfile() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let packages = paths.packages_dir();
        fs::create_dir_all(packages.join("node_modules/remove-me")).unwrap();
        fs::create_dir_all(packages.join("node_modules/@scope/other")).unwrap();
        fs::write(packages.join("node_modules/remove-me/index.js"), "x").unwrap();
        fs::write(packages.join("node_modules/@scope/other/index.js"), "x").unwrap();
        fs::write(
            packages.join("package.json"),
            br#"{"name":"ai-toolbox-plugins","private":true,"dependencies":{"remove-me":"^1.0.0"}}"#,
        )
        .unwrap();
        fs::write(packages.join("bun.lock"), "{}").unwrap();
        store::upsert_installed_plugin(&db, &workspace_plugin_record("remove-me")).unwrap();

        let uninstall = prepare_plugin_uninstall(&db, "remove-me").unwrap();
        assert!(
            store::get_installed_plugin(&db, "remove-me")
                .unwrap()
                .is_none(),
            "the record must be deleted before any file cleanup"
        );
        cleanup_uninstalled_plugin_package(&paths, &uninstall.record, None)
            .await
            .unwrap();

        assert!(!packages.join("node_modules").exists());
        assert!(!packages.join("bun.lock").exists());
        let package_json: Value =
            serde_json::from_slice(&fs::read(packages.join("package.json")).unwrap()).unwrap();
        assert_eq!(
            package_json["dependencies"]
                .as_object()
                .map(|deps| deps.len()),
            Some(0)
        );
    }

    #[tokio::test]
    async fn uninstalling_one_workspace_package_keeps_other_dependencies() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let packages = paths.packages_dir();
        fs::create_dir_all(packages.join("node_modules/@scope/gone")).unwrap();
        fs::create_dir_all(packages.join("node_modules/keep")).unwrap();
        fs::write(packages.join("node_modules/keep/index.js"), "x").unwrap();
        fs::write(
            packages.join("package.json"),
            br#"{"name":"ai-toolbox-plugins","private":true,"dependencies":{"@scope/gone":"^1.0.0","keep":"^2.0.0"}}"#,
        )
        .unwrap();
        fs::write(packages.join("bun.lock"), "{\"lockfileVersion\":1}").unwrap();
        store::upsert_installed_plugin(&db, &workspace_plugin_record("@scope/gone")).unwrap();

        let uninstall = prepare_plugin_uninstall(&db, "@scope/gone").unwrap();
        cleanup_uninstalled_plugin_package(&paths, &uninstall.record, None)
            .await
            .unwrap();

        assert!(!packages.join("node_modules/@scope/gone").exists());
        assert!(
            !packages.join("node_modules/@scope").exists(),
            "the empty scope folder is pruned"
        );
        assert!(packages.join("node_modules/keep/index.js").is_file());
        assert!(packages.join("bun.lock").is_file());
        let package_json: Value =
            serde_json::from_slice(&fs::read(packages.join("package.json")).unwrap()).unwrap();
        let dependencies = package_json["dependencies"].as_object().unwrap();
        assert!(!dependencies.contains_key("@scope/gone"));
        assert_eq!(
            dependencies.get("keep").and_then(Value::as_str),
            Some("^2.0.0")
        );
    }

    #[test]
    fn parse_source_accepts_known_builtin_plugins_and_rejects_unknown() {
        let source = parse_source("builtin:search-x").unwrap();
        assert_eq!(
            source,
            PluginSource::Builtin {
                id: "search-x".to_string(),
                spec: "builtin:search-x".to_string(),
            }
        );
        assert_eq!(source.source_type(), "builtin");
        assert_eq!(source.spec(), "builtin:search-x");
        assert!(source.package_name().is_none());

        let error = parse_source("builtin:missing").unwrap_err();
        assert!(error.contains("Unknown built-in plugin"), "{error}");
        let error = parse_source("builtin:").unwrap_err();
        assert!(error.contains("Unknown built-in plugin"), "{error}");
        assert!(parse_source("builtin:@ai-toolbox/search-x").is_err());
    }

    #[tokio::test]
    async fn builtin_plugin_materializes_reinstalls_refreshes_and_uninstalls() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let runtime = BunRuntime::new(db.clone(), paths.clone());

        let record = install_plugin(&db, &paths, &runtime, None, "builtin:search-x", None)
            .await
            .unwrap();
        assert_eq!(record.id, "builtin:search-x");
        assert_eq!(record.spec, "builtin:search-x");
        assert_eq!(record.package_name, "@ai-toolbox/search-x");
        assert_eq!(record.version, "1.0.0");
        assert_eq!(record.source_type, "builtin");
        assert_eq!(record.kind, PluginKind::Provider);
        assert!(record.has_provider_entry);
        assert!(record.local_path.is_empty());
        assert_eq!(record.pages.len(), 1);
        assert_eq!(record.pages[0].id, "config");
        assert_eq!(record.pages[0].entry_file, "page.html");
        assert!(record.icon.starts_with("data:image/svg+xml;base64,"));

        let def = super::super::builtin_plugins::find_builtin_plugin("builtin:search-x").unwrap();
        let dir = super::super::builtin_plugins::builtin_plugin_dir(&paths, "search-x");
        assert_eq!(plugin_target_path(&paths, &record), dir);
        for (name, bytes) in def.files {
            assert_eq!(
                fs::read(dir.join(name)).unwrap(),
                *bytes,
                "{name} was not materialised"
            );
        }
        // Built-in packages never touch the Bun workspace.
        assert!(!paths.packages_dir().exists());

        // User-owned state survives a reinstall through the same spec.
        store::set_plugin_options(
            &db,
            &record.id,
            &serde_json::json!({"channels": {"exa": {"keys": ["k1"], "enabled": true}}}),
        )
        .unwrap();
        store::set_plugin_enabled(&db, &record.id, false).unwrap();
        let record = install_plugin(&db, &paths, &runtime, None, "builtin:search-x", None)
            .await
            .unwrap();
        assert!(!record.enabled);
        assert_eq!(
            record.options["channels"]["exa"]["keys"],
            serde_json::json!(["k1"])
        );

        // Refresh restores modified or missing files and keeps options.
        fs::write(dir.join("index.mjs"), "broken").unwrap();
        fs::remove_file(dir.join("page.html")).unwrap();
        let refreshed = refresh_installed_plugins(&db, &paths).unwrap();
        let record = refreshed
            .iter()
            .find(|candidate| candidate.id == "builtin:search-x")
            .unwrap();
        assert_eq!(record.last_error, None);
        assert_eq!(
            record.options["channels"]["exa"]["keys"],
            serde_json::json!(["k1"])
        );
        assert_eq!(
            fs::read(dir.join("index.mjs")).unwrap(),
            def.file("index.mjs").unwrap()
        );
        assert!(dir.join("page.html").is_file());

        // Uninstall only removes the materialised directory.
        let uninstall = prepare_plugin_uninstall(&db, "builtin:search-x").unwrap();
        uninstall_plugin(&paths, &runtime, uninstall)
            .await
            .unwrap();
        assert!(!dir.exists());
        assert!(paths.builtin_plugins_dir().is_dir());
        assert!(store::get_installed_plugin(&db, "builtin:search-x")
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn builtin_newapi_checkin_installs_and_syncs_manifest_task_with_duplicates() {
        use crate::plugins::tasks::store as task_store;
        use crate::plugins::tasks::types::{TaskSchedule, TaskSource};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let runtime = BunRuntime::new(db.clone(), paths.clone());

        let record = install_plugin(&db, &paths, &runtime, None, "builtin:newapi-checkin", None)
            .await
            .unwrap();
        assert_eq!(record.id, "builtin:newapi-checkin");
        assert_eq!(record.spec, "builtin:newapi-checkin");
        assert_eq!(record.package_name, "@ai-toolbox/newapi-checkin");
        assert_eq!(record.display_name, "New API 登录保活与签到");
        assert_eq!(record.version, "1.0.0");
        assert_eq!(record.source_type, "builtin");
        assert_eq!(record.kind, PluginKind::Extension);
        assert!(!record.has_provider_entry);
        assert!(record.is_page_only(), "pure task plugins must never start Bun");
        assert!(!record.has_host_tasks());
        assert!(record.contributions.has_tasks);
        assert_eq!(
            record.permissions,
            vec!["tasks:notify".to_string(), "tasks:captcha".to_string()]
        );
        assert_eq!(record.tasks.len(), 1);
        let manifest_task = &record.tasks[0];
        assert_eq!(manifest_task.id, "newapi-checkin");
        assert_eq!(manifest_task.runner, crate::plugins::tasks::types::TaskRunner::Sandbox);
        assert_eq!(manifest_task.entry, "task.js");
        assert!(!manifest_task.default_enabled);
        assert_eq!(manifest_task.domains, vec!["*".to_string()]);
        // Built-in packages never touch the Bun workspace.
        assert!(!paths.packages_dir().exists());

        // The install command syncs manifest tasks right after install_plugin.
        task_store::sync_manifest_tasks_for_plugin(&db, &paths, &record).unwrap();
        let tasks = task_store::list_tasks_for_plugin(&db, &paths, &record.id).unwrap();
        assert_eq!(tasks.len(), 1);
        let task = &tasks[0];
        assert_eq!(task.source, TaskSource::Manifest);
        assert_eq!(task.plugin_id.as_deref(), Some("builtin:newapi-checkin"));
        assert_eq!(task.plugin_task_id.as_deref(), Some("newapi-checkin"));
        assert_eq!(task.name, "New API 登录保活与签到");
        assert!(!task.enabled);
        assert_eq!(task.domains, vec!["*".to_string()]);
        assert_eq!(
            task.schedule,
            TaskSchedule::Cron {
                expr: "0 9 * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            }
        );
        // Syncing again is idempotent.
        task_store::sync_manifest_tasks_for_plugin(&db, &paths, &record).unwrap();
        assert_eq!(
            task_store::list_tasks_for_plugin(&db, &paths, &record.id)
                .unwrap()
                .len(),
            1
        );

        // Duplicating the manifest task keeps both instances across a re-sync.
        let copy = task_store::duplicate_task(&db, &paths, &task.id).unwrap();
        assert_eq!(copy.source, TaskSource::Manifest);
        assert_eq!(copy.plugin_id.as_deref(), Some("builtin:newapi-checkin"));
        assert_eq!(copy.plugin_task_id.as_deref(), Some("newapi-checkin"));
        assert_eq!(copy.domains, vec!["*".to_string()]);
        task_store::sync_manifest_tasks_for_plugin(&db, &paths, &record).unwrap();
        let tasks = task_store::list_tasks_for_plugin(&db, &paths, &record.id).unwrap();
        assert_eq!(tasks.len(), 2, "duplicates must survive a manifest sync");
        let copy_record = task_store::get_task_record(&db, &copy.id).unwrap().unwrap();
        assert!(copy_record.name_customized);
        assert_eq!(copy_record.entry.as_deref(), Some("task.js"));
        assert_eq!(copy_record.domains, vec!["*".to_string()]);

        // Deleting one duplicate and re-syncing keeps exactly the remaining one.
        assert!(task_store::delete_task(&db, &paths, &copy.id).unwrap());
        task_store::sync_manifest_tasks_for_plugin(&db, &paths, &record).unwrap();
        let tasks = task_store::list_tasks_for_plugin(&db, &paths, &record.id).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, task.id);
        assert_eq!(tasks[0].plugin_task_id.as_deref(), Some("newapi-checkin"));
    }

    #[test]
    fn page_csp_manifest_sources_are_normalized_and_bounded() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("csp-demo");
        let many_frames: Vec<String> = (0..40)
            .map(|index| format!("\"https://frame{index}.example.com\""))
            .collect();
        write_package(
            &plugin,
            &format!(
                r#"{{
                    "name":"csp-demo",
                    "magpie":{{"page":{{"file":"index.html"}}}},
                    "aiToolbox":{{
                        "pageCsp":{{
                            "scriptSrc":[
                                " HTTPS://CDN.Example.COM/ ",
                                "https://cdn.example.com",
                                "https://*.assets.example.com:443",
                                "https://[::1]:8443/",
                                "http://127.0.0.1:8080/path",
                                "javascript:alert(1)",
                                "*",
                                "https://*",
                                "data:",
                                "blob:",
                                "https://user@example.com",
                                "https://a.example.com;b",
                                123,
                                "http://localhost:8080"
                            ],
                            "connectSrc":"https://not-an-array.example.com",
                            "imgSrc":["https://img.example.com"],
                            "frameSrc":[{}],
                            "unknown":"ignored"
                        }}
                    }}
                }}"#,
                many_frames.join(",")
            ),
        );
        write_page(&plugin, "index.html", "<html></html>");
        let inspection = inspect_installed_package(&plugin).unwrap();
        let csp = inspection.page_csp;
        assert_eq!(
            csp.script_src,
            vec![
                "https://cdn.example.com",
                "https://*.assets.example.com",
                "https://[::1]:8443",
                "http://localhost:8080",
            ]
        );
        assert!(csp.connect_src.is_empty());
        assert_eq!(csp.img_src, vec!["https://img.example.com"]);
        assert_eq!(csp.frame_src.len(), MAX_PAGE_CSP_SOURCES_PER_DIRECTIVE);

        // Non-object pageCsp declarations are ignored rather than failing the install.
        let plugin = root.path().join("csp-not-object");
        write_package(
            &plugin,
            r#"{"name":"csp-not-object","magpie":{"page":{"file":"index.html"}},"aiToolbox":{"pageCsp":["https://cdn.example.com"]}}"#,
        );
        write_page(&plugin, "index.html", "<html></html>");
        let inspection = inspect_installed_package(&plugin).unwrap();
        assert!(inspection.page_csp.is_empty());
    }

    #[test]
    fn reinstalling_keeps_page_policy_but_resets_approval_on_new_csp_sources() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        let plugin = paths.root().join("csp-reinstall");
        let package = |script_src: &str| {
            format!(
                r#"{{"name":"csp-reinstall","magpie":{{"page":{{"file":"index.html"}}}},"aiToolbox":{{"pageCsp":{{"scriptSrc":[{script_src}]}}}}}}"#
            )
        };
        write_package(&plugin, &package("\"https://cdn.example.com\""));
        write_page(&plugin, "index.html", "<html></html>");

        let existing = InstalledPluginRecord {
            id: "csp-reinstall".to_string(),
            spec: plugin.to_string_lossy().to_string(),
            package_name: "csp-reinstall".to_string(),
            source_type: "local".to_string(),
            local_path: plugin.to_string_lossy().to_string(),
            enabled: true,
            page_csp: PluginPageCspManifest {
                script_src: vec!["https://cdn.example.com".to_string()],
                ..PluginPageCspManifest::default()
            },
            page_policy: PluginPagePolicy {
                allow_external_csp: true,
                allow_same_origin: true,
            },
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(&db, &existing).unwrap();

        let inspection = inspect_installed_package(&plugin).unwrap();
        let record = finalize_installed_plugin(
            &db,
            &paths,
            "csp-reinstall".to_string(),
            plugin.to_string_lossy().to_string(),
            "local",
            None,
            plugin.to_string_lossy().to_string(),
            inspection,
        )
        .unwrap();
        assert!(record.page_policy.allow_external_csp);
        assert!(record.page_policy.allow_same_origin);

        // A reinstall that adds a source withdraws external CSP approval while
        // keeping the same-origin preference.
        write_package(
            &plugin,
            &package("\"https://cdn.example.com\",\"https://new.example.com\""),
        );
        let inspection = inspect_installed_package(&plugin).unwrap();
        let record = finalize_installed_plugin(
            &db,
            &paths,
            "csp-reinstall".to_string(),
            plugin.to_string_lossy().to_string(),
            "local",
            None,
            plugin.to_string_lossy().to_string(),
            inspection,
        )
        .unwrap();
        assert!(!record.page_policy.allow_external_csp);
        assert!(record.page_policy.allow_same_origin);
        assert_eq!(
            record.page_csp.script_src,
            vec!["https://cdn.example.com", "https://new.example.com"]
        );

        // Refresh follows the same rule.
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                page_policy: PluginPagePolicy {
                    allow_external_csp: true,
                    allow_same_origin: true,
                },
                ..record.clone()
            },
        )
        .unwrap();
        write_package(
            &plugin,
            &package(
                "\"https://cdn.example.com\",\"https://new.example.com\",\"https://third.example.com\"",
            ),
        );
        let refreshed = refresh_installed_plugins(&db, &paths).unwrap();
        let refreshed = refreshed
            .iter()
            .find(|candidate| candidate.id == "csp-reinstall")
            .unwrap();
        assert!(!refreshed.page_policy.allow_external_csp);
        assert!(refreshed.page_policy.allow_same_origin);

        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                page_policy: PluginPagePolicy {
                    allow_external_csp: true,
                    allow_same_origin: true,
                },
                ..refreshed.clone()
            },
        )
        .unwrap();
        let refreshed = refresh_installed_plugins(&db, &paths).unwrap();
        let refreshed = refreshed
            .iter()
            .find(|candidate| candidate.id == "csp-reinstall")
            .unwrap();
        assert!(
            refreshed.page_policy.allow_external_csp,
            "refresh without new sources keeps approval"
        );
        assert!(refreshed.page_policy.allow_same_origin);
    }

    #[test]
    fn magpie_providers_accept_both_array_and_object_forms() {
        let root = tempfile::tempdir().unwrap();

        let array_plugin = root.path().join("array-providers");
        write_package(
            &array_plugin,
            r#"{"name":"array-providers","main":"index.js","magpie":{"providers":["demo"," other ",""]}}"#,
        );
        fs::write(array_plugin.join("index.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&array_plugin).unwrap();
        assert_eq!(inspection.providers, vec!["demo", "other"]);
        assert!(inspection.provider_risks.is_empty());
        assert!(inspection.local_folder_providers.is_empty());

        let object_plugin = root.path().join("object-providers");
        write_package(
            &object_plugin,
            r#"{
                "name": "object-providers",
                "main": "index.js",
                "magpie": {
                    "providers": {
                        "alpha": { "risk": true, "localFolder": true },
                        "beta": { "risk": "Use at your own risk", "localFolder": "true" },
                        "gamma": { "risk": false, "localFolder": false },
                        "delta": { "risk": "", "localFolder": 1 },
                        "epsilon": { "risk": "  first\n\nsecond   line  " }
                    }
                }
            }"#,
        );
        fs::write(object_plugin.join("index.js"), "export default {}").unwrap();
        let inspection = inspect_installed_package(&object_plugin).unwrap();
        assert_eq!(
            inspection.providers,
            vec!["alpha", "beta", "gamma", "delta", "epsilon"]
        );
        assert_eq!(
            inspection.provider_risks.get("alpha"),
            Some(&ProviderRiskManifest { note: None })
        );
        assert_eq!(
            inspection.provider_risks.get("beta"),
            Some(&ProviderRiskManifest {
                note: Some("Use at your own risk".to_string()),
            })
        );
        assert!(!inspection.provider_risks.contains_key("gamma"));
        assert!(!inspection.provider_risks.contains_key("delta"));
        assert_eq!(
            inspection.provider_risks.get("epsilon"),
            Some(&ProviderRiskManifest {
                note: Some("first second line".to_string()),
            })
        );
        assert_eq!(inspection.local_folder_providers, vec!["alpha"]);

        let record = record_from_inspection(
            "object-id".to_string(),
            "object-providers".to_string(),
            "local",
            None,
            object_plugin.to_string_lossy().to_string(),
            inspection.clone(),
        );
        assert_eq!(record.provider_risks, inspection.provider_risks);
        assert_eq!(record.local_folder_providers, vec!["alpha"]);
    }

    #[test]
    fn provider_risk_notes_degrade_on_control_chars_and_truncate_at_300() {
        assert_eq!(
            provider_risk_manifest(&Value::Bool(true)),
            Some(ProviderRiskManifest { note: None })
        );
        assert_eq!(provider_risk_manifest(&Value::Bool(false)), None);
        assert_eq!(provider_risk_manifest(&Value::String(String::new())), None);
        assert_eq!(
            provider_risk_manifest(&Value::String("   \n\t ".to_string())),
            None
        );
        assert_eq!(provider_risk_manifest(&Value::Number(1.into())), None);

        // Control and format characters (bidi overrides, zero-width) keep the
        // warning but drop the plugin's note.
        assert_eq!(
            provider_risk_manifest(&Value::String("bad\u{0007}bell".to_string())),
            Some(ProviderRiskManifest { note: None })
        );
        assert_eq!(
            provider_risk_manifest(&Value::String("rtl \u{202E}override".to_string())),
            Some(ProviderRiskManifest { note: None })
        );
        assert_eq!(
            provider_risk_manifest(&Value::String("zero\u{200B}width".to_string())),
            Some(ProviderRiskManifest { note: None })
        );

        let short = provider_risk_manifest(&Value::String("  safe note  ".to_string()));
        assert_eq!(
            short,
            Some(ProviderRiskManifest {
                note: Some("safe note".to_string()),
            })
        );

        let long = "标".repeat(400);
        let Some(ProviderRiskManifest { note: Some(note) }) =
            provider_risk_manifest(&Value::String(long))
        else {
            panic!("a long note keeps a truncated note");
        };
        assert_eq!(note.chars().count(), PROVIDER_RISK_NOTE_MAX);
        assert!(note.ends_with('…'));

        // Exactly at the limit is kept as is.
        let exact = "a".repeat(PROVIDER_RISK_NOTE_MAX);
        assert_eq!(
            provider_risk_manifest(&Value::String(exact.clone())),
            Some(ProviderRiskManifest { note: Some(exact) })
        );
    }
}
