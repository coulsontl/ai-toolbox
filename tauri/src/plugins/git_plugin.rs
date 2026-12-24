//! Git repository subdirectory plugin installation and update checks.
//!
//! A Git plugin spec (`#<ref>:<subdir>` or `#:<subdir>`) is shallow-cloned into
//! a temporary directory, the declared subdirectory is copied into a staging
//! directory under `<app_data>/plugins/git-plugins/`, optional production
//! dependencies are installed with Bun, and the staged directory is atomically
//! moved into place. Update checks ask the remote for its current commit with
//! `git ls-remote`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::coding::cli_resolver::apply_create_no_window_tokio;

use super::bun_runtime::BunRuntime;
use super::dist;
use super::installer::{self, PackageInspection};
use super::paths::PluginPaths;
use super::types::PluginKind;

/// Metadata file written beside an installed Git subdirectory plugin's
/// `package.json`, recording the exact source and commit it came from.
pub const GIT_META_FILE_NAME: &str = ".ai-toolbox-git.json";

/// Timeout for Git clone/fetch/checkout operations.
pub const GIT_CLONE_TIMEOUT: Duration = Duration::from_secs(300);
/// Timeout for the lightweight `git ls-remote` update probe.
pub const GIT_LS_REMOTE_TIMEOUT: Duration = Duration::from_secs(20);

const GIT_OUTPUT_LIMIT_CHARS: usize = 2000;
const GIT_RENAME_ATTEMPTS: u32 = 5;
const GIT_RETRY_BASE_DELAY_MS: u64 = 100;

/// Async hook invoked right before an existing installed directory is replaced.
///
/// The callback receives the plugin id being replaced when the caller already
/// knows it (for example the installed Git package name). Callers use it to
/// stop the Bun host, reader workers, tasks and native webviews so Windows file
/// handles on the old plugin directory are released before it is renamed aside.
pub type BeforeReplaceHook = std::sync::Arc<
    dyn Fn(Option<String>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Source information persisted in `.ai-toolbox-git.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPluginMeta {
    pub commit_sha: String,
    #[serde(default)]
    pub tree_sha: Option<String>,
    pub spec: String,
    pub subdir: String,
    pub installed_at: String,
}

/// Everything the installer needs after a Git subdirectory was materialised
/// into a fresh staging directory.
pub struct StagedGitPlugin {
    pub staging_dir: PathBuf,
    pub inspection: PackageInspection,
    pub meta: GitPluginMeta,
}

/// Parameters of one Git subdirectory checkout.
#[derive(Clone, Copy, Debug)]
pub struct GitCloneOptions<'a> {
    pub clone_url: &'a str,
    pub reference: Option<&'a str>,
    pub subdir: &'a str,
    pub spec: &'a str,
    pub proxy_url: Option<&'a str>,
}

/// Whether `reference` is a commit SHA (7 to 64 ASCII hex digits), aligned with
/// Magpie's `hexSHA` check. A tag that merely looks like a version is not one.
pub fn is_hex_commit_sha(reference: &str) -> bool {
    (7..=64).contains(&reference.len())
        && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// First 7 characters of a commit SHA, as shown in update items.
pub fn short_commit(sha: &str) -> String {
    sha.trim().chars().take(7).collect()
}

/// Whether two commit SHAs name the same commit; an abbreviated SHA names the
/// full commit it prefixes. Empty SHAs never match.
pub fn same_commit(left: &str, right: &str) -> bool {
    let left = left.trim().to_ascii_lowercase();
    let right = right.trim().to_ascii_lowercase();
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left.len() <= right.len() {
        right.starts_with(&left)
    } else {
        left.starts_with(&right)
    }
}

/// Materialise one Git subdirectory plugin into a fresh staging directory under
/// `paths.git_plugins_dir()`, then return the inspection and metadata. On any
/// failure the staging directory is removed; the temporary clone is always
/// cleaned up when it drops.
pub async fn stage_git_plugin(
    paths: &PluginPaths,
    runtime: &BunRuntime,
    options: &GitCloneOptions<'_>,
) -> Result<StagedGitPlugin, String> {
    installer::validate_git_subdir(options.subdir)?;
    let git_program = resolve_git_program().await?;
    let cloned = clone_repository(&git_program, options).await?;
    let checkout_root = fs::canonicalize(&cloned.checkout_root).map_err(|error| {
        format!(
            "Failed to resolve the cloned repository '{}': {error}",
            cloned.checkout_root.display()
        )
    })?;

    let source_dir = resolve_subdirectory(&checkout_root, options.subdir)?;
    let source_metadata = fs::symlink_metadata(&source_dir).map_err(|error| {
        format!(
            "Failed to inspect plugin subdirectory '{}': {error}",
            source_dir.display()
        )
    })?;
    if is_link_like(&source_metadata) {
        return Err(format!(
            "Plugin subdirectory '{}' contains a symbolic link; symbolic links are not allowed",
            options.subdir
        ));
    }
    if !source_metadata.is_dir() {
        return Err(format!(
            "Plugin subdirectory '{}' is not a directory",
            options.subdir
        ));
    }
    let canonical_source = fs::canonicalize(&source_dir).map_err(|error| {
        format!(
            "Failed to resolve plugin subdirectory '{}': {error}",
            source_dir.display()
        )
    })?;
    if canonical_source == checkout_root || !canonical_source.starts_with(&checkout_root) {
        return Err(format!(
            "Plugin subdirectory '{}' resolves outside the repository",
            options.subdir
        ));
    }
    if !canonical_source.join("package.json").is_file() {
        return Err(format!(
            "Plugin subdirectory '{}' has no package.json",
            options.subdir
        ));
    }
    // Git may materialise a committed symlink as a plain text file on Windows
    // when `core.symlinks` is off; reject symlink entries from the tree itself
    // so the rule is platform-independent.
    reject_git_tree_symlinks(
        &git_program,
        &checkout_root,
        options.subdir,
        options.clone_url,
        options.proxy_url,
    )
    .await?;

    let source_manifest = read_source_manifest(&canonical_source)?;

    let git_plugins_dir = paths.git_plugins_dir();
    fs::create_dir_all(&git_plugins_dir).map_err(|error| {
        format!(
            "Failed to create the Git plugin directory '{}': {error}",
            git_plugins_dir.display()
        )
    })?;
    let staging_dir = git_plugins_dir.join(format!(".staging-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&staging_dir).map_err(|error| {
        format!(
            "Failed to create the staged Git plugin directory '{}': {error}",
            staging_dir.display()
        )
    })?;

    let result = async {
        let source_root = canonical_source.clone();
        let destination_root = staging_dir.clone();
        let skip_node_modules = source_manifest.has_dependencies;
        tokio::task::spawn_blocking(move || {
            copy_plugin_tree(&source_root, &destination_root, skip_node_modules)
        })
        .await
        .map_err(|error| format!("Failed to copy the Git plugin subdirectory: {error}"))??;

        if source_manifest.has_dependencies {
            installer::install_plugin_dependencies_in_dir(runtime, &staging_dir).await?;
        }

        let inspection = installer::inspect_installed_package(&staging_dir)?;
        if inspection.kind == PluginKind::Unknown {
            return Err(installer::unknown_plugin_error(options.subdir, &inspection));
        }

        let meta = GitPluginMeta {
            commit_sha: cloned.commit_sha.clone(),
            tree_sha: cloned.tree_sha.clone(),
            spec: options.spec.to_string(),
            subdir: options.subdir.to_string(),
            installed_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        };
        write_git_plugin_meta(&staging_dir, &meta)?;
        Ok(StagedGitPlugin {
            staging_dir: staging_dir.clone(),
            inspection,
            meta,
        })
    }
    .await;

    if result.is_err() {
        cleanup_staging_dir(&staging_dir);
    }
    result
}

/// Atomically move `staging_dir` into `paths.git_plugin_dir(package_name)`.
///
/// When the target already exists, `before_replace` runs first so the caller
/// can release Windows file handles, the old directory is renamed to a sibling
/// `.old-<rand>` directory (with retries), and the staged directory is moved in.
/// A failed move restores the old directory; a successful one removes it
/// asynchronously, logging but not failing if that cleanup could not complete.
pub async fn commit_staged_git_plugin_dir<F, Fut>(
    paths: &PluginPaths,
    package_name: &str,
    staging_dir: &Path,
    before_replace: F,
) -> Result<(), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let parent_dir = paths.git_plugins_dir();
    fs::create_dir_all(&parent_dir).map_err(|error| {
        format!(
            "Failed to create the Git plugin directory '{}': {error}",
            parent_dir.display()
        )
    })?;
    let target_dir = paths.git_plugin_dir(package_name);
    let mut displaced_dir: Option<PathBuf> = None;
    if target_dir.exists() {
        before_replace().await;
        let backup_dir = parent_dir.join(format!(".old-{}", uuid::Uuid::new_v4().simple()));
        rename_with_retry_async(&target_dir, &backup_dir).await.map_err(|error| {
            format!(
                "Failed to move the existing Git plugin directory '{}' aside: {error}",
                target_dir.display()
            )
        })?;
        displaced_dir = Some(backup_dir);
    }
    if let Err(error) = rename_with_retry_async(staging_dir, &target_dir).await {
        if let Some(backup_dir) = displaced_dir.as_ref() {
            if let Err(restore_error) = rename_with_retry_async(backup_dir, &target_dir).await {
                log::error!(
                    "Failed to restore the previous Git plugin directory '{}' after a failed replacement: {restore_error}",
                    target_dir.display()
                );
            }
        }
        return Err(format!(
            "Failed to move the staged Git plugin into '{}': {error}",
            target_dir.display()
        ));
    }
    if let Some(backup_dir) = displaced_dir {
        if let Err(error) = remove_directory_with_retry_async(&backup_dir).await {
            log::warn!(
                "Failed to remove the previous Git plugin directory '{}': {error}",
                backup_dir.display()
            );
        }
    }
    Ok(())
}

/// Read `.ai-toolbox-git.json` from an installed Git plugin directory.
pub fn read_git_plugin_meta(directory: &Path) -> Option<GitPluginMeta> {
    let bytes = fs::read(directory.join(GIT_META_FILE_NAME)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Ask the remote repository at `clone_url` which commit `reference` (HEAD when
/// `None`) points at now using `git ls-remote`.
///
/// For an explicit ref, an annotated tag's peeled commit wins over the tag
/// object, then a branch of the same name, then a lightweight tag.
pub async fn ls_remote_commit(
    clone_url: &str,
    reference: Option<&str>,
    proxy_url: Option<&str>,
) -> Result<String, String> {
    let git_program = resolve_git_program().await?;
    let mut args: Vec<OsString> = vec![
        OsString::from("ls-remote"),
        OsString::from("--"),
        OsString::from(clone_url),
    ];
    match reference {
        Some(reference) => {
            args.push(OsString::from(format!("refs/heads/{reference}")));
            args.push(OsString::from(format!("refs/tags/{reference}")));
            args.push(OsString::from(format!("refs/tags/{reference}^{{}}")));
        }
        None => args.push(OsString::from("HEAD")),
    }
    let output = run_git_command(
        &git_program,
        &args,
        proxy_url,
        clone_url,
        GIT_LS_REMOTE_TIMEOUT,
        "ls-remote",
    )
    .await?;
    let text = String::from_utf8_lossy(&output);
    let mut refs: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some((sha, name)) = line.split_once('\t') {
            refs.insert(name.trim(), sha.trim());
        }
    }
    let candidates: Vec<String> = match reference {
        Some(reference) => vec![
            format!("refs/tags/{reference}^{{}}"),
            format!("refs/heads/{reference}"),
            format!("refs/tags/{reference}"),
        ],
        None => vec!["HEAD".to_string()],
    };
    for name in candidates {
        if let Some(sha) = refs.get(name.as_str()) {
            let sha = sha.trim().to_ascii_lowercase();
            if is_hex_commit_sha(&sha) {
                return Ok(sha);
            }
        }
    }
    Err(format!(
        "{} has no {}",
        dist::redact_url_userinfo(clone_url),
        match reference {
            Some(reference) => reference,
            None => "HEAD",
        }
    ))
}

/// The application proxy to use for `clone_url`, or `None` when the target is
/// local/private or the URL is not HTTP(S).
///
/// Loopback, RFC1918 private, link-local, unspecified and `.local` /
/// `localhost` hosts always connect directly, so an internal Gitea such as
/// `10.0.0.10` is never routed through the external application proxy.
pub(super) fn proxy_for_target_url(clone_url: &str, proxy_url: Option<&str>) -> Option<String> {
    let proxy = proxy_url?.trim();
    if proxy.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(clone_url).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    let host = parsed
        .host_str()?
        .trim_matches(|character| character == '[' || character == ']')
        .to_ascii_lowercase();
    if host.is_empty() || is_local_or_private_host(&host) {
        return None;
    }
    Some(proxy.to_string())
}

fn is_local_or_private_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".localhost")
        || host == "local"
        || host.ends_with(".local")
    {
        return true;
    }
    let ip_text = host.trim_matches(|character| character == '[' || character == ']');
    match ip_text.parse::<IpAddr>() {
        Ok(IpAddr::V4(ipv4)) => is_private_ipv4(ipv4),
        Ok(IpAddr::V6(ipv6)) => is_private_ipv6(ipv6),
        Err(_) => false,
    }
}

fn is_private_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
}

fn is_private_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_private_ipv4(mapped);
    }
    let first = ip.segments()[0];
    let unique_local = (first & 0xfe00) == 0xfc00;
    let link_local = (first & 0xffc0) == 0xfe80;
    ip.is_loopback() || ip.is_unspecified() || unique_local || link_local
}

struct SourceManifest {
    has_dependencies: bool,
}

fn read_source_manifest(source_dir: &Path) -> Result<SourceManifest, String> {
    let package_json_path = source_dir.join("package.json");
    let bytes = fs::read(&package_json_path).map_err(|error| {
        format!(
            "Failed to read '{}': {error}",
            package_json_path.display()
        )
    })?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid package.json at '{}': {error}",
            package_json_path.display()
        )
    })?;
    let mut has_dependencies = false;
    for field in ["dependencies", "optionalDependencies"] {
        let Some(dependencies) = value.get(field).and_then(Value::as_object) else {
            continue;
        };
        if dependencies.is_empty() {
            continue;
        }
        has_dependencies = true;
        for (name, spec) in dependencies {
            let Some(spec) = spec.as_str() else {
                continue;
            };
            if spec.to_ascii_lowercase().contains("workspace:") {
                return Err(format!(
                    "Plugin dependency '{name}' uses the 'workspace:' protocol ('{spec}'), which only works inside the source monorepo; declare a published version instead"
                ));
            }
        }
    }
    Ok(SourceManifest { has_dependencies })
}

struct ClonedRepository {
    _temp_dir: tempfile::TempDir,
    checkout_root: PathBuf,
    commit_sha: String,
    tree_sha: Option<String>,
}

async fn clone_repository(
    git_program: &Path,
    options: &GitCloneOptions<'_>,
) -> Result<ClonedRepository, String> {
    let temp_dir = tempfile::Builder::new()
        .prefix("ai-toolbox-git-clone-")
        .tempdir()
        .map_err(|error| format!("Failed to create a temporary Git directory: {error}"))?;
    let clone_url = options.clone_url;

    let checkout_root = match options.reference {
        Some(reference) if is_hex_commit_sha(reference) => {
            let sha = reference.to_ascii_lowercase();
            let init_dir = temp_dir.path().to_path_buf();
            let init_arg = init_dir.as_os_str().to_os_string();
            run_git_command(
                git_program,
                &[
                    OsString::from("-C"),
                    init_arg.clone(),
                    OsString::from("init"),
                ],
                options.proxy_url,
                clone_url,
                GIT_CLONE_TIMEOUT,
                "init",
            )
            .await?;
            run_git_command(
                git_program,
                &[
                    OsString::from("-C"),
                    init_arg.clone(),
                    OsString::from("remote"),
                    OsString::from("add"),
                    OsString::from("origin"),
                    OsString::from("--"),
                    OsString::from(clone_url),
                ],
                options.proxy_url,
                clone_url,
                GIT_CLONE_TIMEOUT,
                "remote add",
            )
            .await?;
            run_git_command(
                git_program,
                &[
                    OsString::from("-C"),
                    init_arg.clone(),
                    OsString::from("fetch"),
                    OsString::from("--depth"),
                    OsString::from("1"),
                    OsString::from("origin"),
                    OsString::from("--"),
                    OsString::from(&sha),
                ],
                options.proxy_url,
                clone_url,
                GIT_CLONE_TIMEOUT,
                "fetch",
            )
            .await?;
            run_git_command(
                git_program,
                &[
                    OsString::from("-C"),
                    init_arg,
                    OsString::from("checkout"),
                    OsString::from("--detach"),
                    OsString::from("FETCH_HEAD"),
                ],
                options.proxy_url,
                clone_url,
                GIT_CLONE_TIMEOUT,
                "checkout",
            )
            .await?;
            init_dir
        }
        Some(reference) => {
            let checkout = temp_dir.path().join("checkout");
            run_git_command(
                git_program,
                &[
                    OsString::from("clone"),
                    OsString::from("--depth"),
                    OsString::from("1"),
                    OsString::from("--single-branch"),
                    OsString::from(format!("--branch={reference}")),
                    OsString::from("--"),
                    OsString::from(clone_url),
                    checkout.as_os_str().to_os_string(),
                ],
                options.proxy_url,
                clone_url,
                GIT_CLONE_TIMEOUT,
                "clone",
            )
            .await?;
            checkout
        }
        None => {
            let checkout = temp_dir.path().join("checkout");
            run_git_command(
                git_program,
                &[
                    OsString::from("clone"),
                    OsString::from("--depth"),
                    OsString::from("1"),
                    OsString::from("--single-branch"),
                    OsString::from("--"),
                    OsString::from(clone_url),
                    checkout.as_os_str().to_os_string(),
                ],
                options.proxy_url,
                clone_url,
                GIT_CLONE_TIMEOUT,
                "clone",
            )
            .await?;
            checkout
        }
    };

    let head_output = run_git_command(
        git_program,
        &[
            OsString::from("-C"),
            checkout_root.as_os_str().to_os_string(),
            OsString::from("rev-parse"),
            OsString::from("HEAD"),
        ],
        options.proxy_url,
        clone_url,
        GIT_CLONE_TIMEOUT,
        "rev-parse HEAD",
    )
    .await?;
    let commit_sha = String::from_utf8_lossy(&head_output)
        .trim()
        .to_ascii_lowercase();
    if !is_hex_commit_sha(&commit_sha) {
        return Err(format!(
            "git rev-parse HEAD returned an invalid commit '{commit_sha}'"
        ));
    }

    let tree_ref = format!("HEAD:{}", options.subdir);
    let tree_sha = run_git_command(
        git_program,
        &[
            OsString::from("-C"),
            checkout_root.as_os_str().to_os_string(),
            OsString::from("rev-parse"),
            OsString::from(&tree_ref),
        ],
        options.proxy_url,
        clone_url,
        GIT_CLONE_TIMEOUT,
        "rev-parse HEAD:<subdir>",
    )
    .await
    .ok()
    .map(|output| String::from_utf8_lossy(&output).trim().to_string())
    .filter(|sha| !sha.is_empty());

    Ok(ClonedRepository {
        _temp_dir: temp_dir,
        checkout_root,
        commit_sha,
        tree_sha,
    })
}

async fn reject_git_tree_symlinks(
    git_program: &Path,
    checkout_root: &Path,
    subdir: &str,
    clone_url: &str,
    proxy_url: Option<&str>,
) -> Result<(), String> {
    let output = run_git_command(
        git_program,
        &[
            OsString::from("-C"),
            checkout_root.as_os_str().to_os_string(),
            OsString::from("ls-tree"),
            OsString::from("-r"),
            OsString::from("--full-tree"),
            OsString::from("HEAD"),
            OsString::from("--"),
            OsString::from(subdir),
        ],
        proxy_url,
        clone_url,
        GIT_CLONE_TIMEOUT,
        "ls-tree",
    )
    .await?;
    for line in String::from_utf8_lossy(&output).lines() {
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let Some(mode) = meta.split_whitespace().next() else {
            continue;
        };
        if mode == "120000" {
            return Err(format!(
                "Plugin subdirectory '{subdir}' contains a symbolic link ('{path}'); symbolic links are not allowed"
            ));
        }
    }
    Ok(())
}

fn resolve_subdirectory(checkout_root: &Path, subdir: &str) -> Result<PathBuf, String> {
    let mut current = checkout_root.to_path_buf();
    let segments: Vec<&str> = subdir.split('/').collect();
    for (index, segment) in segments.iter().enumerate() {
        current.push(segment);
        let metadata = fs::symlink_metadata(&current).map_err(|error| {
            format!("Plugin subdirectory '{subdir}' does not exist in the repository: {error}")
        })?;
        if is_link_like(&metadata) {
            return Err(format!(
                "Plugin subdirectory '{subdir}' contains a symbolic link; symbolic links are not allowed"
            ));
        }
        if index + 1 < segments.len() && !metadata.is_dir() {
            return Err(format!(
                "Plugin subdirectory '{subdir}' is not a directory"
            ));
        }
    }
    Ok(current)
}

fn write_git_plugin_meta(directory: &Path, meta: &GitPluginMeta) -> Result<(), String> {
    let path = directory.join(GIT_META_FILE_NAME);
    let mut bytes = serde_json::to_vec_pretty(meta)
        .map_err(|error| format!("Failed to serialize Git plugin metadata: {error}"))?;
    bytes.push(b'\n');
    fs::write(&path, bytes)
        .map_err(|error| format!("Failed to write '{}': {error}", path.display()))
}

fn cleanup_staging_dir(staging_dir: &Path) {
    if let Err(error) = fs::remove_dir_all(staging_dir) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!(
                "Failed to remove the staged Git plugin directory '{}': {error}",
                staging_dir.display()
            );
        }
    }
}

fn is_link_like(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        return metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Copy a plugin subdirectory recursively, rejecting every symbolic link (or
/// Windows reparse point), skipping `.git`, and optionally skipping the source
/// tree's top-level `node_modules`.
fn copy_plugin_tree(
    source_root: &Path,
    destination_root: &Path,
    skip_top_node_modules: bool,
) -> Result<(), String> {
    copy_directory_recursive(source_root, destination_root, skip_top_node_modules)
}

fn copy_directory_recursive(
    source: &Path,
    destination: &Path,
    skip_node_modules: bool,
) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|error| {
        format!(
            "Failed to create directory '{}': {error}",
            destination.display()
        )
    })?;
    let entries = fs::read_dir(source)
        .map_err(|error| format!("Failed to read '{}': {error}", source.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("Failed to read '{}': {error}", source.display()))?;
        let file_name = entry.file_name();
        let file_name_text = file_name.to_string_lossy();
        if file_name_text == ".git" {
            continue;
        }
        if skip_node_modules && file_name_text == "node_modules" {
            continue;
        }
        let source_path = entry.path();
        let destination_path = destination.join(&file_name);
        let metadata = fs::symlink_metadata(&source_path).map_err(|error| {
            format!(
                "Failed to inspect '{}': {error}",
                source_path.display()
            )
        })?;
        if is_link_like(&metadata) {
            return Err(format!(
                "Plugin subdirectory contains a symbolic link ('{}'); symbolic links are not allowed",
                source_path.display()
            ));
        }
        if metadata.is_dir() {
            copy_directory_recursive(&source_path, &destination_path, false)?;
        } else if metadata.is_file() {
            fs::copy(&source_path, &destination_path).map_err(|error| {
                format!(
                    "Failed to copy '{}' to '{}': {error}",
                    source_path.display(),
                    destination_path.display()
                )
            })?;
        } else {
            return Err(format!(
                "Plugin subdirectory contains an unsupported file type ('{}')",
                source_path.display()
            ));
        }
    }
    Ok(())
}

fn find_git_program_sync() -> Option<PathBuf> {
    if let Some(program) = crate::coding::cli_resolver::resolve_local_cli_by_name("git") {
        if program.path.is_file() {
            return Some(program.path);
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from("/opt/homebrew/bin/git"));
    }
    candidates.push(PathBuf::from("/usr/local/bin/git"));
    candidates.push(PathBuf::from("/usr/bin/git"));
    #[cfg(target_os = "windows")]
    {
        if let Ok(program_files) = std::env::var("ProgramFiles") {
            candidates.push(
                PathBuf::from(program_files)
                    .join("Git")
                    .join("cmd")
                    .join("git.exe"),
            );
        }
    }
    if let Some(path) = candidates.into_iter().find(|path| path.is_file()) {
        return Some(path);
    }
    // Last resort: let the OS resolve bare `git` on PATH. Probe it first so a
    // missing Git still produces the clear "Git is not installed" error.
    let mut probe = std::process::Command::new("git");
    probe
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::coding::cli_resolver::apply_create_no_window(&mut probe);
    probe
        .status()
        .ok()
        .filter(|status| status.success())
        .map(|_| PathBuf::from("git"))
}

async fn resolve_git_program() -> Result<PathBuf, String> {
    let resolved = tokio::task::spawn_blocking(find_git_program_sync)
        .await
        .ok()
        .flatten();
    resolved.ok_or_else(|| {
        "Git is not installed or was not found on PATH; install Git to use Git plugin sources"
            .to_string()
    })
}

fn build_git_command(
    git_program: &Path,
    proxy_url: Option<&str>,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(git_program);
    #[cfg(target_os = "windows")]
    {
        command.arg("-c").arg("core.longpaths=true");
    }
    // Never materialise OS symlinks in a temporary checkout: committed
    // symlinks become plain files, then `ls-tree` and the copy walker reject
    // them on every platform.
    command.arg("-c").arg("core.symlinks=false");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "echo")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1024")
        .env("GIT_HTTP_LOW_SPEED_TIME", "120");
    if let Some(proxy) = proxy_url {
        command
            .env("HTTP_PROXY", proxy)
            .env("HTTPS_PROXY", proxy)
            .env("http_proxy", proxy)
            .env("https_proxy", proxy);
    }
    apply_create_no_window_tokio(&mut command);
    command
}

async fn run_git_command(
    git_program: &Path,
    args: &[OsString],
    proxy_url: Option<&str>,
    target_url: &str,
    timeout: Duration,
    action: &str,
) -> Result<Vec<u8>, String> {
    let proxy = proxy_for_target_url(target_url, proxy_url);
    let mut command = build_git_command(git_program, proxy.as_deref());
    command.args(args);
    let safe_target = dist::redact_url_userinfo(target_url);
    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return Err(format!(
                "Failed to run git {action} for {safe_target}: {error}"
            ));
        }
        Err(_) => {
            return Err(format!(
                "git {action} for {safe_target} timed out after {} seconds",
                timeout.as_secs()
            ));
        }
    };
    if !output.status.success() {
        return Err(format!(
            "git {action} for {safe_target} failed: {}",
            summarize_git_output(&output.stdout, &output.stderr, target_url, proxy.as_deref())
        ));
    }
    Ok(output.stdout)
}

/// Strip `userinfo@` from every URL token in an arbitrary text, not just the
/// first `://` occurrence. A URL token ends at whitespace, a quote, a line
/// break or an angle bracket.
fn redact_all_urls_userinfo(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find("://") {
        let marker = cursor + relative;
        let mut token_start = marker;
        while token_start > cursor {
            let Some(character) = text[..token_start].chars().next_back() else {
                break;
            };
            if character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.') {
                token_start -= character.len_utf8();
            } else {
                break;
            }
        }
        let authority_start = marker + 3;
        let token_end = text[authority_start..]
            .char_indices()
            .find_map(|(offset, character)| {
                (character.is_whitespace()
                    || matches!(character, '\'' | '"' | '`' | '<' | '>'))
                .then_some(authority_start + offset)
            })
            .unwrap_or(text.len());
        let authority_end = text[authority_start..token_end]
            .find(['/', '?', '#'])
            .map(|offset| authority_start + offset)
            .unwrap_or(token_end);
        let authority = &text[authority_start..authority_end];
        output.push_str(&text[cursor..token_start]);
        if let Some(at) = authority.rfind('@') {
            output.push_str(&text[token_start..authority_start]);
            output.push_str(&text[authority_start + at + 1..token_end]);
        } else {
            output.push_str(&text[token_start..token_end]);
        }
        cursor = token_end;
    }
    output.push_str(&text[cursor..]);
    output
}

fn summarize_git_output(
    stdout: &[u8],
    stderr: &[u8],
    target_url: &str,
    proxy_url: Option<&str>,
) -> String {
    let mut combined = String::from_utf8_lossy(stdout).trim().to_string();
    let errors = String::from_utf8_lossy(stderr).trim().to_string();
    if !errors.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&errors);
    }
    if let Some(proxy_url) = proxy_url.map(str::trim).filter(|value| !value.is_empty()) {
        let redacted_proxy = dist::redact_url_userinfo(proxy_url);
        if redacted_proxy != proxy_url {
            combined = combined.replace(proxy_url, &redacted_proxy);
        }
    }
    let redacted_target = dist::redact_url_userinfo(target_url);
    if redacted_target != target_url {
        combined = combined.replace(target_url, &redacted_target);
    }
    let combined = redact_all_urls_userinfo(&combined);
    let mut summary: String = combined
        .chars()
        .rev()
        .take(GIT_OUTPUT_LIMIT_CHARS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if summary.is_empty() {
        summary = "git exited without output".to_string();
    }
    summary
}

fn git_retry_delay(attempt: u32) -> Duration {
    Duration::from_millis(GIT_RETRY_BASE_DELAY_MS * (1u64 << attempt.min(16)))
}

async fn rename_with_retry_async(from: &Path, to: &Path) -> Result<(), std::io::Error> {
    let mut last_error = None;
    for attempt in 0..GIT_RENAME_ATTEMPTS {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < GIT_RENAME_ATTEMPTS {
                    tokio::time::sleep(git_retry_delay(attempt)).await;
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

async fn remove_directory_with_retry_async(path: &Path) -> Result<(), String> {
    let mut last_error = None;
    for attempt in 0..GIT_RENAME_ATTEMPTS {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < GIT_RENAME_ATTEMPTS {
                    tokio::time::sleep(git_retry_delay(attempt)).await;
                }
            }
        }
    }
    Err(format!(
        "Failed to remove '{}' after {GIT_RENAME_ATTEMPTS} attempts: {}",
        path.display(),
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::process::{Child, Command};

    pub(crate) fn git_binary() -> PathBuf {
        find_git_program_sync().unwrap_or_else(|| PathBuf::from("git"))
    }

    pub(crate) fn run_git_os(args: &[OsString]) -> String {
        let output = Command::new(git_binary())
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "AI Toolbox Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "AI Toolbox Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}\n{}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    pub(crate) fn run_git_in(directory: &Path, args: &[&str]) -> String {
        let mut full: Vec<OsString> = vec!["-C".into(), directory.as_os_str().to_os_string()];
        full.extend(args.iter().map(OsString::from));
        run_git_os(&full)
    }

    /// A temporary bare repository served by a local `git daemon`, plus a
    /// working clone used to create and push commits. The daemon listens on a
    /// random loopback port so tests never touch the network.
    pub(crate) struct GitRepoFixture {
        _temp: tempfile::TempDir,
        work_dir: PathBuf,
        daemon: Option<Child>,
        port: u16,
    }

    impl GitRepoFixture {
        pub(crate) fn new() -> Self {
            let temp = tempfile::tempdir().expect("tempdir");
            let work_dir = temp.path().join("work");
            let bare_dir = temp.path().join("repo.git");

            run_git_os(&[
                OsString::from("init"),
                OsString::from("-q"),
                work_dir.as_os_str().to_os_string(),
            ]);
            run_git_in(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
            run_git_in(&work_dir, &["config", "user.name", "AI Toolbox Test"]);
            run_git_in(&work_dir, &["config", "user.email", "test@example.com"]);
            run_git_in(&work_dir, &["config", "core.autocrlf", "false"]);
            run_git_in(&work_dir, &["config", "core.symlinks", "false"]);

            run_git_os(&[
                OsString::from("init"),
                OsString::from("-q"),
                OsString::from("--bare"),
                bare_dir.as_os_str().to_os_string(),
            ]);
            run_git_in(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
            // Allow `git fetch origin -- <sha>` from the local daemon, the way
            // GitHub serves pinned-commit installs.
            run_git_in(
                &bare_dir,
                &["config", "uploadpack.allowReachableSHA1InWant", "true"],
            );
            run_git_in(
                &bare_dir,
                &["config", "uploadpack.allowAnySHA1InWant", "true"],
            );
            run_git_os(&[
                OsString::from("-C"),
                work_dir.as_os_str().to_os_string(),
                OsString::from("remote"),
                OsString::from("add"),
                OsString::from("origin"),
                bare_dir.as_os_str().to_os_string(),
            ]);

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback port");
            let port = listener.local_addr().expect("local addr").port();
            drop(listener);
            let base_path = temp.path().to_string_lossy().replace('\\', "/");
            let daemon = Command::new(git_binary())
                .args([
                    "daemon",
                    "--export-all",
                    &format!("--base-path={base_path}"),
                    &format!("--port={port}"),
                    "--listen=127.0.0.1",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn git daemon");
            let mut ready = false;
            for _ in 0..100 {
                if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    ready = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(ready, "git daemon did not start on port {port}");
            Self {
                _temp: temp,
                work_dir,
                daemon: Some(daemon),
                port,
            }
        }

        pub(crate) fn work_dir(&self) -> &Path {
            &self.work_dir
        }

        pub(crate) fn write_file(&self, relative_path: &str, content: &str) {
            let path = self.work_dir.join(relative_path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create parent dir");
            }
            fs::write(path, content).expect("write fixture file");
        }

        pub(crate) fn commit_all(&self, message: &str) -> String {
            run_git_in(&self.work_dir, &["add", "-A"]);
            run_git_in(&self.work_dir, &["commit", "-q", "-m", message]);
            self.head_sha()
        }

        pub(crate) fn commit_staged(&self, message: &str) -> String {
            run_git_in(&self.work_dir, &["commit", "-q", "-m", message]);
            self.head_sha()
        }

        pub(crate) fn push(&self) {
            run_git_in(
                &self.work_dir,
                &["push", "-q", "origin", "HEAD:refs/heads/main"],
            );
        }

        pub(crate) fn commit_and_push(&self, message: &str) -> String {
            let sha = self.commit_all(message);
            self.push();
            sha
        }

        pub(crate) fn head_sha(&self) -> String {
            run_git_in(&self.work_dir, &["rev-parse", "HEAD"])
        }

        pub(crate) fn url(&self) -> String {
            format!("git://127.0.0.1:{}/repo.git", self.port)
        }

        pub(crate) fn spec(&self, reference: Option<&str>, subdir: &str) -> String {
            match reference {
                Some(reference) => format!("{}#{}:{}", self.url(), reference, subdir),
                None => format!("{}#:{}", self.url(), subdir),
            }
        }

        /// Stage a symlink tree entry (`120000`) without needing OS symlink
        /// privileges, so the rejection path is testable on Windows too.
        pub(crate) fn stage_symlink_entry(&self, relative_path: &str, target: &str) {
            let mut child = Command::new(git_binary())
                .current_dir(&self.work_dir)
                .args(["hash-object", "-w", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn git hash-object");
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(target.as_bytes())
                .expect("write blob");
            let output = child.wait_with_output().expect("hash-object output");
            assert!(
                output.status.success(),
                "git hash-object failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let blob = String::from_utf8_lossy(&output.stdout).trim().to_string();
            run_git_in(
                &self.work_dir,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    "120000",
                    &blob,
                    relative_path,
                ],
            );
        }
    }

    impl Drop for GitRepoFixture {
        fn drop(&mut self) {
            if let Some(mut daemon) = self.daemon.take() {
                let _ = daemon.kill();
                let _ = daemon.wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{run_git_in, GitRepoFixture};
    use super::*;
    use crate::db::SqliteDbState;
    use serde_json::json;

    fn test_runtime(db: &SqliteDbState, paths: &PluginPaths) -> BunRuntime {
        BunRuntime::new(db.clone(), paths.clone())
    }

    fn write_plugin_package(directory: &Path, package_json: &str) {
        fs::create_dir_all(directory).unwrap();
        fs::write(directory.join("package.json"), package_json).unwrap();
        fs::write(directory.join("index.js"), "export default {};\n").unwrap();
        fs::write(directory.join("index.html"), "<html>demo</html>").unwrap();
    }

    #[test]
    fn hex_commit_shas_cover_seven_to_sixty_four_hex_digits() {
        assert!(!is_hex_commit_sha(""));
        assert!(!is_hex_commit_sha("abc123"));
        assert!(is_hex_commit_sha("abc1234"));
        assert!(is_hex_commit_sha("0123456789abcdef0123456789abcdef01234567"));
        assert!(is_hex_commit_sha("ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789"));
        assert!(!is_hex_commit_sha("abcdefg"));
        assert!(!is_hex_commit_sha(&"a".repeat(65)));
        assert!(!is_hex_commit_sha("main"));
    }

    #[test]
    fn commit_comparisons_accept_abbreviations_and_reject_empty_values() {
        assert!(same_commit("abcdef1", "abcdef1234567890"));
        assert!(same_commit("abcdef1234567890", "abcdef1"));
        assert!(same_commit("ABCDEF1", "abcdef1234567890"));
        assert!(!same_commit("abcdef1", "abcdef2"));
        assert!(!same_commit("", "abcdef1"));
        assert!(!same_commit("abcdef1", ""));
        assert_eq!(short_commit("abcdef1234567890"), "abcdef1");
        assert_eq!(short_commit("abc"), "abc");
    }

    #[test]
    fn proxy_is_used_only_for_public_http_hosts() {
        let proxy = Some("http://proxy.example.com:8080");
        assert_eq!(
            proxy_for_target_url("https://github.com/owner/repo.git", proxy),
            Some("http://proxy.example.com:8080".to_string())
        );
        assert_eq!(
            proxy_for_target_url("http://gitea.example.com/team/repo.git", proxy),
            Some("http://proxy.example.com:8080".to_string())
        );
        for local in [
            "http://10.0.0.10:3101/admin/repo.git",
            "http://10.0.0.5/repo.git",
            "http://172.16.4.2/repo.git",
            "http://127.0.0.1:3101/repo.git",
            "http://localhost:3101/repo.git",
            "http://gitea.local/repo.git",
            "http://169.254.10.1/repo.git",
            "https://[::1]/repo.git",
            "https://[fe80::1]/repo.git",
            "https://[fd12::1]/repo.git",
            "https://[::ffff:192.168.1.10]/repo.git",
        ] {
            assert_eq!(proxy_for_target_url(local, proxy), None, "{local}");
        }
        // SSH/git protocol remotes do not take HTTP proxy variables.
        assert_eq!(
            proxy_for_target_url("ssh://git@github.com/owner/repo.git", proxy),
            None
        );
        assert_eq!(proxy_for_target_url("https://github.com/owner/repo.git", None), None);
        assert_eq!(
            proxy_for_target_url("https://github.com/owner/repo.git", Some("   ")),
            None
        );
        assert_eq!(
            proxy_for_target_url("/tmp/local/repo.git", proxy),
            None
        );
    }

    #[test]
    fn output_redaction_removes_userinfo_from_every_url_token() {
        let text = "first 'https://one:two@a.example/repo.git' and second \"http://three:four@b.example:8080/proxy\" plus <https://five@c.example>";
        let redacted = redact_all_urls_userinfo(text);
        assert_eq!(
            redacted,
            "first 'https://a.example/repo.git' and second \"http://b.example:8080/proxy\" plus <https://c.example>"
        );
        assert!(!redacted.contains("one"));
        assert!(!redacted.contains("two"));
        assert!(!redacted.contains("three"));
        assert!(!redacted.contains("four"));
        assert!(!redacted.contains("five"));
    }

    #[test]
    fn summary_redacts_target_and_proxy_credentials_in_407_stderr() {
        let stderr = b"fatal: unable to access 'https://alice:secret@github.com/owner/repo.git/': The requested URL returned error: 407\n\
fatal: HTTP_PROXY=http://proxyuser:proxypass@127.0.0.1:8080 rejected the request";
        let summary = summarize_git_output(
            b"",
            stderr,
            "https://alice:secret@github.com/owner/repo.git",
            Some("http://proxyuser:proxypass@127.0.0.1:8080"),
        );
        assert!(summary.contains("https://github.com/owner/repo.git/"), "{summary}");
        assert!(summary.contains("http://127.0.0.1:8080"), "{summary}");
        for secret in ["alice", "secret", "proxyuser", "proxypass"] {
            assert!(!summary.contains(secret), "leaked {secret}: {summary}");
        }
    }

    #[tokio::test]
    async fn stage_copies_only_the_subdirectory_and_writes_metadata() {
        let fixture = GitRepoFixture::new();
        fixture.write_file(
            "packages/demo/package.json",
            r#"{"name":"git-demo","version":"2.3.4","main":"index.js","magpie":{"page":{"file":"index.html"}}}"#,
        );
        fixture.write_file("packages/demo/index.js", "export default {};\n");
        fixture.write_file("packages/demo/index.html", "<html>demo</html>");
        fixture.write_file("packages/demo/nested/extra.txt", "extra\n");
        fixture.write_file("README.md", "root readme must not be copied\n");
        let commit_sha = fixture.commit_and_push("initial");

        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path().join("appdata"));
        let runtime = test_runtime(&db, &paths);

        let spec = fixture.spec(Some("main"), "packages/demo");
        let staged = stage_git_plugin(
            &paths,
            &runtime,
            &GitCloneOptions {
                clone_url: &fixture.url(),
                reference: Some("main"),
                subdir: "packages/demo",
                spec: &spec,
                proxy_url: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(staged.meta.commit_sha, commit_sha);
        assert_eq!(staged.meta.spec, spec);
        assert_eq!(staged.meta.subdir, "packages/demo");
        assert!(staged.meta.tree_sha.is_some());
        assert_eq!(staged.inspection.package_name, "git-demo");
        assert_eq!(staged.inspection.version, "2.3.4");
        assert!(!staged.staging_dir.join(".git").exists());
        assert!(!staged.staging_dir.join("README.md").exists());
        assert!(staged.staging_dir.join("nested/extra.txt").is_file());

        let meta = read_git_plugin_meta(&staged.staging_dir).unwrap();
        assert_eq!(meta.commit_sha, commit_sha);
        assert_eq!(meta.tree_sha, staged.meta.tree_sha);
        assert_eq!(meta.spec, spec);
        assert_eq!(meta.subdir, "packages/demo");
        assert!(!meta.installed_at.is_empty());
        let raw: Value = serde_json::from_slice(
            &fs::read(staged.staging_dir.join(GIT_META_FILE_NAME)).unwrap(),
        )
        .unwrap();
        assert_eq!(raw["commitSha"], json!(commit_sha));
        assert_eq!(raw["subdir"], json!("packages/demo"));
        assert!(raw.get("installedAt").is_some());

        // Commit the staging directory into its final location.
        let target = paths.git_plugin_dir("git-demo");
        commit_staged_git_plugin_dir(&paths, "git-demo", &staged.staging_dir, || async {})
            .await
            .unwrap();
        assert!(target.join("package.json").is_file());
        assert!(!staged.staging_dir.exists());
        assert!(read_git_plugin_meta(&target).is_some());
        assert!(read_git_plugin_meta(&paths.git_plugins_dir().join("missing")).is_none());
    }

    #[tokio::test]
    async fn commit_staged_replacement_runs_before_replace_and_swaps_files() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path().join("appdata"));
        let staging = paths.git_plugins_dir().join(".staging-demo");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("version.txt"), "B").unwrap();
        let target = paths.git_plugin_dir("git-demo");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("version.txt"), "A").unwrap();

        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook_called = called.clone();
        commit_staged_git_plugin_dir(&paths, "git-demo", &staging, move || async move {
            hook_called.store(true, std::sync::atomic::Ordering::SeqCst);
        })
        .await
        .unwrap();

        assert!(called.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            fs::read_to_string(target.join("version.txt")).unwrap(),
            "B"
        );
        assert!(!staging.exists());
        let entries: Vec<_> = fs::read_dir(paths.git_plugins_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            entries,
            vec![target.file_name().unwrap().to_os_string()],
            "the replaced directory must be removed"
        );
    }

    #[tokio::test]
    async fn staging_workspace_protocol_dependencies_returns_a_clear_error() {
        let fixture = GitRepoFixture::new();
        fixture.write_file(
            "packages/demo/package.json",
            r#"{"name":"git-demo","version":"1.0.0","main":"index.js","dependencies":{"shared-utils":"workspace:*"}}"#,
        );
        fixture.commit_and_push("initial");

        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path().join("appdata"));
        let runtime = test_runtime(&db, &paths);
        let spec = fixture.spec(Some("main"), "packages/demo");

        let error = stage_git_plugin(
            &paths,
            &runtime,
            &GitCloneOptions {
                clone_url: &fixture.url(),
                reference: Some("main"),
                subdir: "packages/demo",
                spec: &spec,
                proxy_url: None,
            },
        )
        .await
        .err()
        .expect("workspace dependency must be rejected");
        assert!(error.contains("workspace:"), "{error}");
        assert!(error.contains("shared-utils"), "{error}");
        let git_plugins_dir = paths.git_plugins_dir();
        if git_plugins_dir.is_dir() {
            let leftovers: Vec<_> = fs::read_dir(&git_plugins_dir).unwrap().collect();
            assert!(leftovers.is_empty(), "staging directory must be cleaned up");
        }
    }

    #[tokio::test]
    async fn staging_rejects_committed_symlink_entries() {
        let fixture = GitRepoFixture::new();
        fixture.write_file(
            "packages/demo/package.json",
            r#"{"name":"git-demo","version":"1.0.0","main":"index.js"}"#,
        );
        fixture.write_file("packages/demo/index.js", "export default {};\n");
        fixture.commit_all("initial");
        fixture.stage_symlink_entry("packages/demo/leak", "../../../etc/passwd");
        fixture.commit_staged("add symlink");
        fixture.push();

        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path().join("appdata"));
        let runtime = test_runtime(&db, &paths);
        let spec = fixture.spec(Some("main"), "packages/demo");

        let error = stage_git_plugin(
            &paths,
            &runtime,
            &GitCloneOptions {
                clone_url: &fixture.url(),
                reference: Some("main"),
                subdir: "packages/demo",
                spec: &spec,
                proxy_url: None,
            },
        )
        .await
        .err()
        .expect("symlink entry must be rejected");
        assert!(error.contains("symbolic link"), "{error}");
    }

    #[test]
    fn copy_plugin_tree_rejects_symlinks_and_junctions() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let destination = root.path().join("destination");
        write_plugin_package(&source, r#"{"name":"demo","version":"1.0.0","main":"index.js"}"#);
        let external = root.path().join("external");
        fs::create_dir_all(&external).unwrap();
        fs::write(external.join("secret.txt"), "host secret").unwrap();
        let link = source.join("escape");
        assert!(
            create_directory_link(&external, &link),
            "failed to create a test directory link at {}",
            link.display()
        );

        let error = copy_plugin_tree(&source, &destination, false)
            .err()
            .expect("directory link must be rejected");
        assert!(error.contains("symbolic link"), "{error}");
        assert!(!destination.join("escape").exists());
    }

    #[test]
    fn copy_plugin_tree_skips_git_and_top_level_node_modules_when_requested() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        write_plugin_package(&source, r#"{"name":"demo","version":"1.0.0","main":"index.js"}"#);
        fs::create_dir_all(source.join(".git")).unwrap();
        fs::write(source.join(".git").join("HEAD"), "ref: refs/heads/main").unwrap();
        fs::create_dir_all(source.join("node_modules").join("dep")).unwrap();
        fs::write(
            source.join("node_modules").join("dep").join("index.js"),
            "module.exports = 1;",
        )
        .unwrap();
        fs::create_dir_all(source.join("nested").join("node_modules").join("keep")).unwrap();
        fs::write(
            source
                .join("nested")
                .join("node_modules")
                .join("keep")
                .join("index.js"),
            "module.exports = 2;",
        )
        .unwrap();

        let with_deps = root.path().join("with-deps");
        copy_plugin_tree(&source, &with_deps, true).unwrap();
        assert!(!with_deps.join(".git").exists());
        assert!(!with_deps.join("node_modules").exists());
        assert!(with_deps
            .join("nested")
            .join("node_modules")
            .join("keep")
            .join("index.js")
            .is_file());

        let without_deps = root.path().join("without-deps");
        copy_plugin_tree(&source, &without_deps, false).unwrap();
        assert!(!without_deps.join(".git").exists());
        assert!(without_deps
            .join("node_modules")
            .join("dep")
            .join("index.js")
            .is_file());
    }

    #[tokio::test]
    async fn pinned_commit_installation_checks_out_exactly_that_commit() {
        let fixture = GitRepoFixture::new();
        fixture.write_file(
            "packages/demo/package.json",
            r#"{"name":"git-demo","version":"1.0.0","main":"index.js"}"#,
        );
        fixture.write_file("packages/demo/index.js", "export const version = 'A';\n");
        let commit_a = fixture.commit_and_push("commit A");
        fixture.write_file("packages/demo/index.js", "export const version = 'B';\n");
        fixture.commit_and_push("commit B");

        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path().join("appdata"));
        let runtime = test_runtime(&db, &paths);
        let spec = fixture.spec(Some(&commit_a), "packages/demo");

        let staged = stage_git_plugin(
            &paths,
            &runtime,
            &GitCloneOptions {
                clone_url: &fixture.url(),
                reference: Some(&commit_a),
                subdir: "packages/demo",
                spec: &spec,
                proxy_url: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(staged.meta.commit_sha, commit_a);
        assert_eq!(
            fs::read_to_string(staged.staging_dir.join("index.js"))
                .unwrap()
                .replace("\r\n", "\n"),
            "export const version = 'A';\n"
        );
    }

    #[tokio::test]
    async fn ls_remote_prefers_peeled_tag_then_branch_then_lightweight_tag() {
        let fixture = GitRepoFixture::new();
        fixture.write_file(
            "packages/demo/package.json",
            r#"{"name":"git-demo","version":"1.0.0","main":"index.js"}"#,
        );
        fixture.write_file("packages/demo/index.js", "export const version = 'A';\n");
        let commit_a = fixture.commit_and_push("commit A");
        run_git_in(fixture.work_dir(), &["tag", "-a", "release", "-m", "annotated"]);
        run_git_in(
            fixture.work_dir(),
            &["push", "-q", "origin", "refs/tags/release"],
        );
        fixture.write_file("packages/demo/index.js", "export const version = 'B';\n");
        let commit_b = fixture.commit_and_push("commit B");
        run_git_in(fixture.work_dir(), &["tag", "lightweight", &commit_b]);
        run_git_in(
            fixture.work_dir(),
            &["push", "-q", "origin", "refs/tags/lightweight"],
        );

        let url = fixture.url();
        assert_eq!(ls_remote_commit(&url, None, None).await.unwrap(), commit_b);
        assert_eq!(
            ls_remote_commit(&url, Some("main"), None).await.unwrap(),
            commit_b
        );
        assert_eq!(
            ls_remote_commit(&url, Some("release"), None).await.unwrap(),
            commit_a
        );
        assert_eq!(
            ls_remote_commit(&url, Some("lightweight"), None)
                .await
                .unwrap(),
            commit_b
        );
        // A branch and a lightweight tag with the same name: the branch wins.
        run_git_in(fixture.work_dir(), &["branch", "same", &commit_a]);
        run_git_in(
            fixture.work_dir(),
            &["push", "-q", "origin", "refs/heads/same"],
        );
        run_git_in(fixture.work_dir(), &["tag", "same", &commit_b]);
        run_git_in(
            fixture.work_dir(),
            &["push", "-q", "origin", "refs/tags/same"],
        );
        assert_eq!(
            ls_remote_commit(&url, Some("same"), None).await.unwrap(),
            commit_a
        );
        let error = ls_remote_commit(&url, Some("missing"), None)
            .await
            .unwrap_err();
        assert!(error.contains("has no missing"), "{error}");
    }

    #[cfg(unix)]
    fn create_directory_link(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn create_directory_link(target: &Path, link: &Path) -> bool {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return true;
        }
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
}
