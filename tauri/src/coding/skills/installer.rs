use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::cache_cleanup::get_git_cache_ttl_secs;
use super::central_repo::{
    ensure_central_repo, resolve_central_repo_path, resolve_skill_central_path,
    to_relative_central_path,
};
use super::content_hash::hash_dir;
use super::git_fetcher::{clone_or_pull, set_proxy, GitProxyMode};
use super::path_executor::{
    remove_skill_target_checked, sync_copy_target_path, sync_skill_to_target, target_path_changed,
};
use super::skill_store;
use super::sync_engine::{
    copy_dir_recursive, copy_skill_dir, ensure_source_target_not_overlapping,
};
use super::tool_adapters::{
    adapter_by_key, is_tool_installed_with_state_async,
    resolve_runtime_skills_path_with_state_async, runtime_adapter_by_key, RuntimeToolAdapter,
};
use super::types::{
    now_ms, GitSkillCandidate, InstallResult, Skill, SkillTarget, UpdateResult,
    UpdateTargetResultDto,
};
use crate::http_client;
use crate::SqliteDbState;

pub const SKILL_UPDATE_STAGING_PREFIX: &str = ".skills-update-";

static ACTIVE_STAGING_DIR_NAMES: OnceLock<Mutex<HashSet<OsString>>> = OnceLock::new();

fn active_staging_dir_names() -> &'static Mutex<HashSet<OsString>> {
    ACTIVE_STAGING_DIR_NAMES.get_or_init(|| Mutex::new(HashSet::new()))
}

fn register_active_staging_dir_name(path: &Path) {
    if let Some(name) = path.file_name() {
        active_staging_dir_names()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(name.to_os_string());
    }
}

fn unregister_active_staging_dir_name(path: &Path) {
    if let Some(name) = path.file_name() {
        active_staging_dir_names()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(name);
    }
}

fn is_active_staging_dir_name(name: &OsStr) -> bool {
    active_staging_dir_names()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(name)
}

fn clear_readonly_recursive(path: &Path) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    let is_dir = metadata.file_type().is_dir();

    // Lift the current entry's permissions before descending: on Unix a
    // read-only directory (e.g. 0555 or 0444) must be writable to unlink its
    // children, and `read_dir` itself needs read/execute permission on it.
    #[cfg(windows)]
    {
        let mut permissions = metadata.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            let _ = std::fs::set_permissions(path, permissions);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = metadata.permissions();
        let mode = permissions.mode() | 0o700;
        if mode != permissions.mode() {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
        }
    }

    if is_dir {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                clear_readonly_recursive(&entry.path());
            }
        }
    }
}

fn remove_dir_all_with_retry(path: &Path) -> std::io::Result<()> {
    const RETRY_DELAYS_MS: [u64; 3] = [100, 200, 400];
    let mut attempt = 0;
    loop {
        match std::fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    clear_readonly_recursive(path);
                }
                if attempt >= RETRY_DELAYS_MS.len() {
                    return Err(error);
                }
                std::thread::sleep(std::time::Duration::from_millis(RETRY_DELAYS_MS[attempt]));
                attempt += 1;
            }
        }
    }
}

struct StagingDirGuard {
    path: Option<PathBuf>,
}

impl StagingDirGuard {
    fn new(path: PathBuf) -> Self {
        register_active_staging_dir_name(&path);
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        if let Some(path) = self.path.take() {
            unregister_active_staging_dir_name(&path);
        }
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            if let Err(error) = remove_dir_all_with_retry(&path) {
                log::warn!(
                    "[update] failed to remove staging dir {:?}: {}",
                    path,
                    error
                );
            }
            unregister_active_staging_dir_name(&path);
        }
    }
}

pub fn cleanup_stale_update_staging_dirs(central_dir: &Path) -> usize {
    if !central_dir.exists() {
        return 0;
    }
    let entries = match std::fs::read_dir(central_dir) {
        Ok(entries) => entries,
        Err(error) => {
            log::warn!(
                "[skills] failed to read central repo dir {:?}: {}",
                central_dir,
                error
            );
            return 0;
        }
    };

    let mut removed = 0usize;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                log::warn!(
                    "[skills] failed to read entry in central repo dir {:?}: {}",
                    central_dir,
                    error
                );
                continue;
            }
        };
        let name = entry.file_name();
        if is_active_staging_dir_name(&name) {
            continue;
        }
        if !name
            .to_string_lossy()
            .starts_with(SKILL_UPDATE_STAGING_PREFIX)
        {
            continue;
        }
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => continue,
            Err(error) => {
                log::warn!(
                    "[skills] failed to inspect stale staging path {:?}: {}",
                    path,
                    error
                );
                continue;
            }
        }
        match remove_dir_all_with_retry(&path) {
            Ok(()) => {
                removed += 1;
            }
            Err(error) => {
                log::warn!(
                    "[skills] failed to remove stale staging dir {:?}: {}",
                    path,
                    error
                );
            }
        }
    }
    removed
}

/// Validate a user-supplied custom skill alias name.
pub fn validate_custom_skill_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Skill name cannot be empty");
    }
    if trimmed.chars().count() > 128 {
        anyhow::bail!("Skill name cannot exceed 128 characters");
    }
    if trimmed == "." || trimmed == ".." {
        anyhow::bail!("Skill name cannot be '.' or '..'");
    }
    if trimmed.starts_with('.') {
        anyhow::bail!("Skill name cannot start with '.'");
    }
    if trimmed.ends_with('.') {
        anyhow::bail!("Skill name cannot end with '.'");
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
    }) {
        anyhow::bail!("Skill name contains invalid characters");
    }
    Ok(trimmed.to_string())
}

fn resolve_install_skill_name(default_name: String, custom_name: Option<&str>) -> Result<String> {
    match custom_name {
        Some(raw) if !raw.trim().is_empty() => validate_custom_skill_name(raw),
        _ => Ok(default_name),
    }
}

/// Align `SKILL.md` frontmatter `name:` with the managed skill record name when
/// `SKILL.md` exists and declares a different `name:`.
fn sync_skill_md_name_to_record(dir: &Path, expected_name: &str) -> Result<()> {
    let skill_md = dir.join("SKILL.md");
    if !skill_md.is_file() {
        return Ok(());
    }
    let (parsed_name, _) = super::frontmatter::parse_skill_md_frontmatter(&skill_md);
    if let Some(current_name) = parsed_name {
        if current_name != expected_name {
            super::frontmatter::rewrite_skill_md_name(&skill_md, expected_name)
                .with_context(|| format!("failed to rewrite SKILL.md name in {:?}", skill_md))?;
        }
    }
    Ok(())
}

async fn prepare_install_target(
    state: &SqliteDbState,
    central_dir: &Path,
    name: &str,
    source_path_for_overlap_check: Option<&Path>,
    overwrite: bool,
) -> Result<(PathBuf, Option<Skill>)> {
    ensure_central_repo(central_dir)?;
    let central_path = central_dir.join(name);
    if let Some(source_path) = source_path_for_overlap_check {
        ensure_source_target_not_overlapping(source_path, &central_path)?;
    }

    let existing_skill = skill_store::get_skill_by_name_ci(state, name)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;

    if central_path.exists() || existing_skill.is_some() {
        if !overwrite {
            anyhow::bail!("SKILL_EXISTS|{}", name);
        }
        if let Some(existing) = existing_skill.as_ref() {
            super::builtin::guard_builtin_overwrite(existing).map_err(anyhow::Error::msg)?;
        }
        if central_path.exists() {
            std::fs::remove_dir_all(&central_path)
                .with_context(|| format!("failed to remove existing skill: {:?}", central_path))?;
        }
        if let Some(existing) = existing_skill.as_ref() {
            let old_central_path = resolve_skill_central_path(&existing.central_path, central_dir);
            if old_central_path != central_path && old_central_path.exists() {
                if let Some(source_path) = source_path_for_overlap_check {
                    ensure_source_target_not_overlapping(source_path, &old_central_path)?;
                }
                std::fs::remove_dir_all(&old_central_path).with_context(|| {
                    format!("failed to remove existing skill: {:?}", old_central_path)
                })?;
            }
        }
        return Ok((central_path, existing_skill));
    }

    Ok((central_path, None))
}

async fn save_installed_skill(
    state: &SqliteDbState,
    central_dir: &Path,
    central_path: PathBuf,
    name: String,
    source_type: &str,
    source_ref: Option<String>,
    source_revision: Option<String>,
    existing_skill: Option<Skill>,
) -> Result<InstallResult> {
    sync_skill_md_name_to_record(&central_path, &name)?;

    let now = now_ms();
    let content_hash = compute_content_hash(&central_path);

    let record = Skill {
        tags: existing_skill
            .as_ref()
            .map(|skill| skill.tags.clone())
            .unwrap_or_default(),
        id: existing_skill
            .as_ref()
            .map(|skill| skill.id.clone())
            .unwrap_or_default(),
        name: name.clone(),
        source_type: source_type.to_string(),
        source_ref,
        source_revision,
        central_path: to_relative_central_path(&central_path, central_dir),
        content_hash: content_hash.clone(),
        created_at: existing_skill
            .as_ref()
            .map(|skill| skill.created_at)
            .unwrap_or(now),
        updated_at: now,
        last_sync_at: None,
        status: "ok".to_string(),
        sort_index: existing_skill
            .as_ref()
            .map(|skill| skill.sort_index)
            .unwrap_or(0),
        user_group: existing_skill
            .as_ref()
            .and_then(|skill| skill.user_group.clone()),
        group_id: existing_skill
            .as_ref()
            .and_then(|skill| skill.group_id.clone()),
        user_note: existing_skill
            .as_ref()
            .and_then(|skill| skill.user_note.clone()),
        management_enabled: existing_skill
            .as_ref()
            .map(|skill| skill.management_enabled)
            .unwrap_or(true),
        disabled_previous_tools: existing_skill
            .as_ref()
            .map(|skill| skill.disabled_previous_tools.clone())
            .unwrap_or_default(),
        enabled_tools: Vec::new(),
        sync_details: None,
    };

    let skill_id = skill_store::upsert_skill(state, &record)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;

    Ok(InstallResult {
        skill_id,
        name,
        central_path,
        content_hash,
    })
}

async fn install_local_skill_into_central_dir(
    state: &SqliteDbState,
    central_dir: &Path,
    source_path: &Path,
    overwrite: bool,
    custom_name: Option<&str>,
) -> Result<InstallResult> {
    if !source_path.exists() {
        anyhow::bail!("source path not found: {:?}", source_path);
    }

    let default_name = source_path
        .file_name()
        .map(|v| v.to_string_lossy().to_string())
        .unwrap_or_else(|| "unnamed-skill".to_string());
    let name = resolve_install_skill_name(default_name, custom_name)?;

    let (central_path, existing_skill) =
        prepare_install_target(state, central_dir, &name, Some(source_path), overwrite).await?;

    copy_skill_dir(source_path, &central_path)
        .with_context(|| format!("copy {:?} -> {:?}", source_path, central_path))?;

    save_installed_skill(
        state,
        central_dir,
        central_path,
        name,
        "local",
        Some(source_path.to_string_lossy().to_string()),
        None,
        existing_skill,
    )
    .await
}

/// Install a skill from a local folder
pub async fn install_local_skill(
    app: &crate::host::AppHandle<impl crate::host::Runtime>,
    state: &SqliteDbState,
    source_path: &Path,
    overwrite: bool,
    custom_name: Option<&str>,
) -> Result<InstallResult> {
    let central_dir = resolve_central_repo_path(app, state).await?;
    install_local_skill_into_central_dir(state, &central_dir, source_path, overwrite, custom_name)
        .await
}

/// List skills in a local folder by scanning for SKILL.md files
pub fn list_local_skills(source_path: &Path) -> Result<Vec<GitSkillCandidate>> {
    if !source_path.exists() {
        anyhow::bail!("source path not found: {:?}", source_path);
    }
    if !source_path.is_dir() {
        anyhow::bail!("source path is not a directory: {:?}", source_path);
    }

    let mut out: Vec<GitSkillCandidate> = Vec::new();

    // Check root for SKILL.md
    let root_skill = source_path.join("SKILL.md");
    if root_skill.exists() {
        let (name, desc) = parse_skill_md(&root_skill).unwrap_or(("root-skill".to_string(), None));
        out.push(GitSkillCandidate {
            name,
            description: desc,
            subpath: ".".to_string(),
        });
    } else {
        // Recursively scan subdirectories for skills
        scan_skills_recursive(source_path, source_path, &mut out);
    }

    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.subpath == b.subpath);

    Ok(out)
}

async fn install_local_skill_from_selection_into_central_dir(
    state: &SqliteDbState,
    central_dir: &Path,
    source_path: &Path,
    subpath: &str,
    overwrite: bool,
    custom_name: Option<&str>,
) -> Result<InstallResult> {
    let copy_src = if subpath == "." {
        source_path.to_path_buf()
    } else {
        source_path.join(subpath)
    };
    if !copy_src.exists() {
        anyhow::bail!("path not found: {:?}", copy_src);
    }

    // Try to read name from SKILL.md, fallback to folder name
    let default_name = read_skill_name_from_dir(&copy_src).unwrap_or_else(|| {
        copy_src
            .file_name()
            .map(|v| v.to_string_lossy().to_string())
            .unwrap_or_else(|| "unnamed-skill".to_string())
    });
    let name = resolve_install_skill_name(default_name, custom_name)?;

    let (central_path, existing_skill) =
        prepare_install_target(state, central_dir, &name, Some(&copy_src), overwrite).await?;

    copy_skill_dir(&copy_src, &central_path)
        .with_context(|| format!("copy {:?} -> {:?}", copy_src, central_path))?;

    // Build source_ref: full path including subpath
    let full_source_ref = if subpath == "." {
        source_path.to_string_lossy().to_string()
    } else {
        copy_src.to_string_lossy().to_string()
    };

    save_installed_skill(
        state,
        central_dir,
        central_path,
        name,
        "local",
        Some(full_source_ref),
        None,
        existing_skill,
    )
    .await
}

/// Install a specific skill from a local folder selection (sub-folder)
pub async fn install_local_skill_from_selection(
    app: &crate::host::AppHandle<impl crate::host::Runtime>,
    state: &SqliteDbState,
    source_path: &Path,
    subpath: &str,
    overwrite: bool,
    custom_name: Option<&str>,
) -> Result<InstallResult> {
    let central_dir = resolve_central_repo_path(app, state).await?;
    install_local_skill_from_selection_into_central_dir(
        state,
        &central_dir,
        source_path,
        subpath,
        overwrite,
        custom_name,
    )
    .await
}

/// Install a skill from a Git URL
pub async fn install_git_skill(
    app: &crate::host::AppHandle,
    state: &SqliteDbState,
    repo_url: &str,
    branch: Option<&str>,
    overwrite: bool,
    custom_name: Option<&str>,
) -> Result<InstallResult> {
    // Initialize proxy from app settings
    init_proxy_from_settings(state).await;

    let parsed = parse_github_url(repo_url);
    // Use provided branch, or fall back to parsed branch from URL, or default to "main"
    let effective_branch = branch.or(parsed.branch.as_deref());

    // Clone first, then read skill name from SKILL.md
    let ttl = get_git_cache_ttl_secs(state).await;
    let (repo_dir, rev) = clone_to_cache(app, ttl, &parsed.clone_url, effective_branch, None)?;

    let copy_src = if let Some(subpath) = &parsed.subpath {
        let sub_src = repo_dir.join(subpath);
        if !sub_src.exists() {
            anyhow::bail!("subpath not found in repo: {:?}", sub_src);
        }
        sub_src
    } else {
        // Collect all skill locations: root + subdirectories
        let mut candidates = Vec::new();

        // Check root for SKILL.md
        if repo_dir.join("SKILL.md").exists() {
            candidates.push(repo_dir.clone());
        }

        // Scan subdirectories for more skills (skip root itself)
        for entry in std::fs::read_dir(&repo_dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                let dir_name = entry.file_name().to_string_lossy().to_string();
                if dir_name == ".git" {
                    continue;
                }
                scan_skills_recursive_paths(&path, &mut candidates);
            }
        }

        match candidates.len() {
            0 => repo_dir.clone(), // No SKILL.md found, copy root as-is
            1 => candidates.into_iter().next().unwrap(), // Single skill, use it directly
            _ => anyhow::bail!(
                "MULTI_SKILLS|This repository contains multiple Skills. Please provide a specific folder URL."
            ),
        }
    };

    // Try to read name from SKILL.md, fallback to URL-derived name
    let default_name = read_skill_name_from_dir(&copy_src)
        .unwrap_or_else(|| derive_name_from_repo_url(&parsed.clone_url));
    let name = resolve_install_skill_name(default_name, custom_name)?;

    let central_dir = resolve_central_repo_path(app, state).await?;
    let (central_path, existing_skill) =
        prepare_install_target(state, &central_dir, &name, Some(&copy_src), overwrite).await?;

    copy_skill_dir(&copy_src, &central_path)
        .with_context(|| format!("copy {:?} -> {:?}", copy_src, central_path))?;

    // Build full source_ref URL including subpath for later updates
    let full_source_ref = if copy_src == repo_dir {
        // Using repo root
        repo_url.to_string()
    } else {
        // Using a subdirectory - build GitHub tree URL
        let subpath = copy_src
            .strip_prefix(&repo_dir)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let branch_for_url = effective_branch.unwrap_or("main");
        format!(
            "{}/tree/{}/{}",
            parsed.clone_url.trim_end_matches(".git"),
            branch_for_url,
            subpath
        )
    };

    save_installed_skill(
        state,
        &central_dir,
        central_path,
        name,
        "git",
        Some(full_source_ref),
        Some(rev),
        existing_skill,
    )
    .await
}

/// List skills in a Git repository
pub fn list_git_skills(
    app: &crate::host::AppHandle,
    cache_ttl_secs: i64,
    repo_url: &str,
    branch: Option<&str>,
) -> Result<Vec<GitSkillCandidate>> {
    let parsed = parse_github_url(repo_url);
    // Use provided branch, or fall back to parsed branch from URL
    let effective_branch = branch.or(parsed.branch.as_deref());
    let (repo_dir, _rev) =
        clone_to_cache(app, cache_ttl_secs, &parsed.clone_url, effective_branch, None)?;

    let mut out: Vec<GitSkillCandidate> = Vec::new();

    // If user provided a folder URL, treat as single candidate
    if let Some(subpath) = &parsed.subpath {
        let dir = repo_dir.join(subpath);
        if dir.is_dir() && dir.join("SKILL.md").exists() {
            let (name, desc) = parse_skill_md(&dir.join("SKILL.md")).unwrap_or((
                dir.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string(),
                None,
            ));
            out.push(GitSkillCandidate {
                name,
                description: desc,
                subpath: subpath.to_string(),
            });
        }
        return Ok(out);
    }

    // Root-level skill
    let root_skill = repo_dir.join("SKILL.md");
    if root_skill.exists() {
        let (name, desc) = parse_skill_md(&root_skill).unwrap_or(("root-skill".to_string(), None));
        out.push(GitSkillCandidate {
            name,
            description: desc,
            subpath: ".".to_string(),
        });
    } else {
        // Recursively scan entire repo for skills (including hidden dirs like .claude, .cursor)
        scan_skills_recursive(&repo_dir, &repo_dir, &mut out);
    }

    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.subpath == b.subpath);

    Ok(out)
}

/// Install a specific skill from a Git repo selection
pub async fn install_git_skill_from_selection(
    app: &crate::host::AppHandle,
    state: &SqliteDbState,
    repo_url: &str,
    subpath: &str,
    branch: Option<&str>,
    overwrite: bool,
    custom_name: Option<&str>,
) -> Result<InstallResult> {
    // Initialize proxy from app settings
    init_proxy_from_settings(state).await;

    let parsed = parse_github_url(repo_url);
    // Use provided branch, or fall back to parsed branch from URL
    let effective_branch = branch.or(parsed.branch.as_deref());

    // Clone first, then read skill name from SKILL.md
    let ttl = get_git_cache_ttl_secs(state).await;
    let (repo_dir, revision) = clone_to_cache(app, ttl, &parsed.clone_url, effective_branch, None)?;

    let copy_src = if subpath == "." {
        repo_dir.clone()
    } else {
        repo_dir.join(subpath)
    };
    if !copy_src.exists() {
        anyhow::bail!("path not found in repo: {:?}", copy_src);
    }

    // Try to read name from SKILL.md, fallback to subpath or URL-derived name
    let default_name = read_skill_name_from_dir(&copy_src).unwrap_or_else(|| {
        Path::new(subpath)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| derive_name_from_repo_url(&parsed.clone_url))
    });
    let display_name = resolve_install_skill_name(default_name, custom_name)?;

    let central_dir = resolve_central_repo_path(app, state).await?;
    let (central_path, existing_skill) = prepare_install_target(
        state,
        &central_dir,
        &display_name,
        Some(&copy_src),
        overwrite,
    )
    .await?;

    copy_skill_dir(&copy_src, &central_path)
        .with_context(|| format!("copy {:?} -> {:?}", copy_src, central_path))?;

    // Build full source_ref URL including subpath for later updates
    let branch_for_url = effective_branch.unwrap_or("main");
    let full_source_ref = if subpath == "." {
        repo_url.to_string()
    } else {
        // Build GitHub tree URL: https://github.com/owner/repo/tree/branch/subpath
        format!(
            "{}/tree/{}/{}",
            parsed.clone_url.trim_end_matches(".git"),
            branch_for_url,
            subpath
        )
    };

    save_installed_skill(
        state,
        &central_dir,
        central_path,
        display_name,
        "git",
        Some(full_source_ref),
        Some(revision),
        existing_skill,
    )
    .await
}

/// Re-sync managed tool targets after a Skill update.
///
/// Returns the tools that were actually written to disk (`updated_targets`)
/// together with one result row per recorded target. Target failures are
/// recorded in `sync_details` and reported in the result instead of aborting
/// the loop, so one broken tool directory never blocks the others.
///
/// `only_errored` is used when the central content did not change: healthy
/// targets are reported as-is without touching disk (zero churn), while a
/// target that was left in `status = "error"` by an earlier update is retried
/// automatically.
async fn resync_targets_after_update(
    state: &SqliteDbState,
    skill_id: &str,
    record: &Skill,
    central_path: &Path,
    now: i64,
    only_errored: bool,
) -> (Vec<String>, Vec<UpdateTargetResultDto>) {
    let targets = skill_store::get_skill_targets(state, skill_id)
        .await
        .unwrap_or_default();
    let custom_tools = skill_store::get_custom_tools(state)
        .await
        .unwrap_or_default();
    let mut updated_targets: Vec<String> = Vec::new();
    let mut results: Vec<UpdateTargetResultDto> = Vec::new();

    for t in targets {
        if only_errored && t.status != "error" {
            results.push(UpdateTargetResultDto {
                tool: t.tool,
                mode: t.mode,
                status: t.status,
                target_path: t.target_path,
                synced_at: t.synced_at,
                error: t.error_message,
            });
            continue;
        }

        let runtime_adapter = runtime_adapter_by_key(&t.tool, &custom_tools)
            .or_else(|| adapter_by_key(&t.tool).map(|adapter| RuntimeToolAdapter::from(&adapter)));
        let Some(runtime_adapter) = runtime_adapter else {
            results.push(UpdateTargetResultDto {
                tool: t.tool,
                mode: t.mode,
                status: "skipped".to_string(),
                target_path: t.target_path,
                synced_at: t.synced_at,
                error: Some("unknown tool".to_string()),
            });
            continue;
        };

        if !runtime_adapter.is_custom
            && !is_tool_installed_with_state_async(state, &runtime_adapter)
                .await
                .unwrap_or(false)
        {
            results.push(UpdateTargetResultDto {
                tool: t.tool,
                mode: t.mode,
                status: "skipped".to_string(),
                target_path: t.target_path,
                synced_at: t.synced_at,
                error: Some("tool is not installed".to_string()),
            });
            continue;
        }

        let tool_root =
            match resolve_runtime_skills_path_with_state_async(state, &runtime_adapter).await {
                Ok(path) => path,
                Err(err) => {
                    results.push(UpdateTargetResultDto {
                        tool: t.tool,
                        mode: t.mode,
                        status: "skipped".to_string(),
                        target_path: t.target_path,
                        synced_at: t.synced_at,
                        error: Some(format!("{:#}", err)),
                    });
                    continue;
                }
            };

        let custom_tool_force_copy = custom_tools
            .iter()
            .find(|ct| ct.key == t.tool)
            .map(|ct| ct.force_copy)
            .unwrap_or(false);
        let current_target = tool_root.join(&record.name);
        let target_path_moved = target_path_changed(&t.target_path, &current_target);
        let force_copy = t.mode == "copy"
            || crate::coding::tools::builtin_tool_forces_skill_copy(&t.tool)
            || custom_tool_force_copy;

        let sync_result = if target_path_moved {
            sync_skill_to_target(
                &t.tool,
                central_path,
                &current_target,
                true,
                runtime_adapter.force_copy,
            )
            .map(|outcome| {
                if let Err(err) = remove_skill_target_checked(central_path, &t.target_path) {
                    log::warn!(
                        "Failed to remove outdated skill target for '{}' ({}): {}",
                        record.name,
                        t.tool,
                        err
                    );
                }
                outcome
            })
        } else if force_copy {
            sync_copy_target_path(central_path, &t.target_path)
        } else if t.status == "error" {
            sync_skill_to_target(
                &t.tool,
                central_path,
                &current_target,
                true,
                runtime_adapter.force_copy,
            )
        } else {
            // Healthy symlink / junction / overlap-skip target: the central
            // directory swap already made the content visible, so keep the
            // existing record untouched.
            results.push(UpdateTargetResultDto {
                tool: t.tool,
                mode: t.mode,
                status: "ok".to_string(),
                target_path: t.target_path,
                synced_at: t.synced_at,
                error: None,
            });
            continue;
        };

        match sync_result {
            Ok(outcome) => {
                let target_record = SkillTarget {
                    tool: t.tool.clone(),
                    target_path: outcome.target_path.to_string_lossy().to_string(),
                    mode: outcome.mode_used.as_str().to_string(),
                    status: "ok".to_string(),
                    synced_at: Some(now),
                    error_message: None,
                };
                let _ = skill_store::upsert_skill_target(state, skill_id, &target_record).await;
                if !updated_targets.iter().any(|tool| tool == &t.tool) {
                    updated_targets.push(t.tool.clone());
                }
                results.push(UpdateTargetResultDto {
                    tool: target_record.tool,
                    mode: target_record.mode,
                    status: "ok".to_string(),
                    target_path: target_record.target_path,
                    synced_at: target_record.synced_at,
                    error: None,
                });
            }
            Err(err) => {
                let error_text = format!("{:#}", err);
                let target_record = SkillTarget {
                    tool: t.tool.clone(),
                    target_path: t.target_path.clone(),
                    mode: t.mode.clone(),
                    status: "error".to_string(),
                    synced_at: t.synced_at,
                    error_message: Some(error_text.clone()),
                };
                let _ = skill_store::upsert_skill_target(state, skill_id, &target_record).await;
                results.push(UpdateTargetResultDto {
                    tool: t.tool,
                    mode: t.mode,
                    status: "error".to_string(),
                    target_path: t.target_path,
                    synced_at: t.synced_at,
                    error: Some(error_text),
                });
            }
        }
    }

    (updated_targets, results)
}

/// Update a managed skill from its source
pub async fn update_managed_skill_from_source(
    app: &crate::host::AppHandle<impl crate::host::Runtime>,
    state: &SqliteDbState,
    skill_id: &str,
) -> Result<UpdateResult> {
    // Initialize proxy from app settings (for git source types)
    init_proxy_from_settings(state).await;

    let record = skill_store::get_skill_by_id(state, skill_id)
        .await
        .map_err(|e| anyhow::anyhow!(e))?
        .ok_or_else(|| anyhow::anyhow!("skill not found"))?;

    // Resolve central_path: supports both relative (new) and legacy absolute paths
    let central_dir = resolve_central_repo_path(app, state).await?;
    let central_path = resolve_skill_central_path(&record.central_path, &central_dir);
    if !central_path.exists() {
        anyhow::bail!("central path not found: {:?}", central_path);
    }
    let central_parent = central_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid central path"))?
        .to_path_buf();

    let now = now_ms();

    // Build new content in a staging dir
    let staging_dir =
        central_parent.join(format!("{}{}", SKILL_UPDATE_STAGING_PREFIX, Uuid::new_v4()));
    let mut staging_guard = StagingDirGuard::new(staging_dir.clone());
    if staging_dir.exists() {
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    let mut new_revision: Option<String> = None;

    if record.source_type == "git" {
        let repo_url = record
            .source_ref
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing source_ref for git skill"))?;
        let parsed = parse_github_url(repo_url);

        let ttl = get_git_cache_ttl_secs(state).await;
        let (repo_dir, rev) = clone_to_cache(
            app,
            ttl,
            &parsed.clone_url,
            parsed.branch.as_deref(),
            record.source_revision.as_deref(),
        )?;
        new_revision = Some(rev);

        let copy_src = if let Some(subpath) = &parsed.subpath {
            repo_dir.join(subpath)
        } else {
            repo_dir.clone()
        };
        if !copy_src.exists() {
            anyhow::bail!("path not found in repo: {:?}", copy_src);
        }

        copy_skill_dir(&copy_src, &staging_dir)
            .with_context(|| format!("copy {:?} -> {:?}", copy_src, staging_dir))?;
    } else if record.source_type == "local" {
        let source = record
            .source_ref
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing source_ref for local skill"))?;
        let source_path = PathBuf::from(source);
        if !source_path.exists() {
            anyhow::bail!("source path not found: {:?}", source_path);
        }
        copy_skill_dir(&source_path, &staging_dir)
            .with_context(|| format!("copy {:?} -> {:?}", source_path, staging_dir))?;
    } else {
        anyhow::bail!("unsupported source_type for update: {}", record.source_type);
    }

    sync_skill_md_name_to_record(&staging_dir, &record.name)?;

    let final_revision = new_revision
        .clone()
        .or_else(|| record.source_revision.clone());

    // Skip the swap when the staged content is identical to what is already in
    // the central repo: an update pass must not rewrite the directory (and
    // clobber mtimes / tool copy targets) for no change, and a scheduled
    // auto-update must not churn every skill on every tick. The DB row is still
    // refreshed (updated_at / git revision / status="ok") so this path matches the
    // other refresh entries: "success writes the timestamp; failure writes nothing".
    let staged_hash = compute_content_hash(&staging_dir);
    let current_hash = compute_content_hash(&central_path);
    if staged_hash.is_some() && staged_hash == current_hash {
        log::debug!(
            "[update] content unchanged, skipping swap for '{}'",
            record.name
        );
        // The directory did not change, but this update pass still succeeded: refresh
        // updated_at, normalize the git revision onto the row, and assert status="ok".
        // This aligns the hash-identical path with the other three refresh entries
        // ("success writes the timestamp; failure writes nothing"). The filesystem
        // swap stays skipped — only the DB row is touched, plus a retry of any
        // target left in status="error" by an earlier update.
        let relative_central_path = to_relative_central_path(&central_path, &central_dir);
        let updated = Skill {
            tags: record.tags.clone(),
            id: record.id.clone(),
            name: record.name.clone(),
            source_type: record.source_type.clone(),
            source_ref: record.source_ref.clone(),
            source_revision: final_revision.clone(),
            central_path: relative_central_path,
            content_hash: current_hash.clone(),
            created_at: record.created_at,
            updated_at: now,
            last_sync_at: record.last_sync_at,
            status: "ok".to_string(),
            sort_index: record.sort_index,
            user_group: record.user_group.clone(),
            group_id: record.group_id.clone(),
            user_note: record.user_note.clone(),
            management_enabled: record.management_enabled,
            disabled_previous_tools: record.disabled_previous_tools.clone(),
            enabled_tools: record.enabled_tools.clone(),
            sync_details: record.sync_details.clone(),
        };
        skill_store::upsert_skill(state, &updated)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        if !record.management_enabled {
            return Ok(UpdateResult {
                skill_id: record.id.clone(),
                name: record.name.clone(),
                central_path: central_path.clone(),
                content_hash: current_hash,
                source_revision: final_revision,
                updated_targets: Vec::new(),
                content_changed: false,
                targets: Vec::new(),
            });
        }
        let (updated_targets, targets) = resync_targets_after_update(
            state,
            skill_id,
            &record,
            &central_path,
            now,
            true,
        )
        .await;
        return Ok(UpdateResult {
            skill_id: record.id.clone(),
            name: record.name.clone(),
            central_path: central_path.clone(),
            content_hash: current_hash,
            source_revision: final_revision,
            updated_targets,
            content_changed: false,
            targets,
        });
    }

    // Keep a recoverable copy of the previous central content before replacing
    // it: the central dir may contain direct user edits (or edits made through
    // a symlinked tool directory) that an update would otherwise lose. Copies
    // are pruned to the newest 5 per skill.
    backup_central_before_replace(app, &record, &central_path)?;

    // Swap: remove old dir and rename staging into place
    std::fs::remove_dir_all(&central_path)
        .with_context(|| format!("failed to remove old central dir {:?}", central_path))?;
    match std::fs::rename(&staging_dir, &central_path) {
        Ok(()) => staging_guard.disarm(),
        Err(err) => {
            copy_dir_recursive(&staging_dir, &central_path).with_context(|| {
                format!("fallback copy {:?} -> {:?}", staging_dir, central_path)
            })?;
            drop(staging_guard);
            log::warn!("[update] rename warning: {}", err);
        }
    }

    let content_hash = compute_content_hash(&central_path);

    // Update DB skill row (store relative central_path)
    let relative_central_path = to_relative_central_path(&central_path, &central_dir);
    let updated = Skill {
        tags: record.tags.clone(),
        id: record.id.clone(),
        name: record.name.clone(),
        source_type: record.source_type.clone(),
        source_ref: record.source_ref.clone(),
        source_revision: final_revision.clone(),
        central_path: relative_central_path,
        content_hash: content_hash.clone(),
        created_at: record.created_at,
        updated_at: now,
        last_sync_at: record.last_sync_at,
        status: "ok".to_string(),
        sort_index: record.sort_index,
        user_group: record.user_group.clone(),
        group_id: record.group_id.clone(),
        user_note: record.user_note.clone(),
        management_enabled: record.management_enabled,
        disabled_previous_tools: record.disabled_previous_tools.clone(),
        enabled_tools: record.enabled_tools.clone(),
        sync_details: record.sync_details.clone(),
    };
    skill_store::upsert_skill(state, &updated)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;

    if !record.management_enabled {
        return Ok(UpdateResult {
            skill_id: record.id.clone(),
            name: record.name.clone(),
            central_path,
            content_hash,
            source_revision: final_revision,
            updated_targets: Vec::new(),
            content_changed: true,
            targets: Vec::new(),
        });
    }

    // Re-sync affected targets (symlinks already follow the swapped central dir)
    let (updated_targets, targets) = resync_targets_after_update(
        state,
        skill_id,
        &record,
        &central_path,
        now,
        false,
    )
    .await;

    Ok(UpdateResult {
        skill_id: record.id,
        name: record.name,
        central_path,
        content_hash,
        source_revision: final_revision,
        updated_targets,
        content_changed: true,
        targets,
    })
}

/// Copy the current central content to `{app_data}/skills-backup/{id}-{ts}`
/// before an update replaces it, so direct user edits (or edits made through a
/// symlinked tool directory) can be recovered. Keeps the newest 5 copies per
/// skill; failures here are logged, not fatal — the swap still proceeds.
fn backup_central_before_replace(
    _app: &crate::host::AppHandle<impl crate::host::Runtime>,
    record: &Skill,
    central_path: &Path,
) -> Result<(), anyhow::Error> {
    let backups_root = crate::app_paths::resolved_data_dir().join("skills-backup");
    if !backups_root.exists() {
        std::fs::create_dir_all(&backups_root)
            .with_context(|| format!("create backup root {:?}", backups_root))?;
    }

    // The skill id is filesystem-safe where the display name may not be.
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let backup_dir = backups_root.join(format!("{}-{}", record.id, stamp));
    if let Err(error) = copy_dir_recursive(central_path, &backup_dir) {
        log::warn!(
            "Failed to back up central skill '{}' before update: {}",
            record.name,
            error
        );
        return Ok(());
    }

    // Prune old backups of the same skill, keeping the newest 5.
    let prefix = format!("{}-", record.id);
    let mut entries: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    if let Ok(read_dir) = std::fs::read_dir(&backups_root) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with(&prefix))
                .unwrap_or(false)
            {
                let modified = entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                entries.push((modified, path));
            }
        }
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_path) in entries.into_iter().skip(5) {
        let _ = std::fs::remove_dir_all(&old_path);
    }

    Ok(())
}

// --- Git URL parsing ---

#[derive(Clone, Debug)]
struct ParsedGitSource {
    clone_url: String,
    branch: Option<String>,
    subpath: Option<String>,
}

fn parse_github_url(input: &str) -> ParsedGitSource {
    let trimmed = input.trim().trim_end_matches('/');

    // Convenience: allow GitHub shorthand inputs
    let normalized = if trimmed.starts_with("https://github.com/") {
        trimmed.to_string()
    } else if trimmed.starts_with("http://github.com/") {
        trimmed.replacen("http://github.com/", "https://github.com/", 1)
    } else if trimmed.starts_with("github.com/") {
        format!("https://{}", trimmed)
    } else if looks_like_github_shorthand(trimmed) {
        format!("https://github.com/{}", trimmed)
    } else {
        trimmed.to_string()
    };

    let trimmed = normalized.trim_end_matches('/');
    let gh_prefix = "https://github.com/";
    if !trimmed.starts_with(gh_prefix) {
        return ParsedGitSource {
            clone_url: trimmed.to_string(),
            branch: None,
            subpath: None,
        };
    }

    let rest = &trimmed[gh_prefix.len()..];
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 2 {
        return ParsedGitSource {
            clone_url: trimmed.to_string(),
            branch: None,
            subpath: None,
        };
    }

    let owner = parts[0];
    let mut repo = parts[1].to_string();
    if let Some(stripped) = repo.strip_suffix(".git") {
        repo = stripped.to_string();
    }
    let clone_url = format!("https://github.com/{}/{}.git", owner, repo);

    if parts.len() >= 4 && (parts[2] == "tree" || parts[2] == "blob") {
        let branch = Some(parts[3].to_string());
        let subpath = if parts.len() > 4 {
            Some(parts[4..].join("/"))
        } else {
            None
        };
        return ParsedGitSource {
            clone_url,
            branch,
            subpath,
        };
    }

    ParsedGitSource {
        clone_url,
        branch: None,
        subpath: None,
    }
}

fn looks_like_github_shorthand(input: &str) -> bool {
    if input.is_empty() {
        return false;
    }
    if input.starts_with('/') || input.starts_with('~') || input.starts_with('.') {
        return false;
    }
    if input.contains("://") || input.contains('@') || input.contains(':') {
        return false;
    }

    let parts: Vec<&str> = input.split('/').collect();
    if parts.len() < 2 {
        return false;
    }

    let owner = parts[0];
    let repo = parts[1];
    if owner.is_empty()
        || repo.is_empty()
        || owner == "."
        || owner == ".."
        || repo == "."
        || repo == ".."
    {
        return false;
    }

    let is_safe_segment = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    };
    if !is_safe_segment(owner) || !is_safe_segment(repo.trim_end_matches(".git")) {
        return false;
    }

    if parts.len() > 2 {
        matches!(parts[2], "tree" | "blob")
    } else {
        true
    }
}

fn derive_name_from_repo_url(repo_url: &str) -> String {
    let mut name = repo_url
        .split('/')
        .next_back()
        .unwrap_or("skill")
        .to_string();
    if let Some(stripped) = name.strip_suffix(".git") {
        name = stripped.to_string();
    }
    if name.is_empty() {
        "skill".to_string()
    } else {
        name
    }
}

fn compute_content_hash(path: &Path) -> Option<String> {
    hash_dir(path).ok()
}

fn parse_skill_md(path: &Path) -> Option<(String, Option<String>)> {
    let (name, description) = super::frontmatter::parse_skill_md_frontmatter(path);
    let name = name?;
    Some((name, description))
}

/// Recursively scan a directory for SKILL.md files and add matching candidates to the output vector.
/// When a SKILL.md is found, the directory is added and its subdirectories are not scanned further.
fn scan_skills_recursive(current_dir: &Path, base_dir: &Path, out: &mut Vec<GitSkillCandidate>) {
    let skill_md = current_dir.join("SKILL.md");

    if skill_md.exists() {
        let (name, desc) = parse_skill_md(&skill_md).unwrap_or((
            current_dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string(),
            None,
        ));
        let rel = current_dir
            .strip_prefix(base_dir)
            .unwrap_or(current_dir)
            .to_string_lossy()
            .to_string();
        // Normalize path separators to forward slashes for cross-platform consistency
        let subpath = rel.replace('\\', "/");
        out.push(GitSkillCandidate {
            name,
            description: desc,
            subpath,
        });
        // Found skill, don't scan subdirectories of this skill dir
        return;
    }

    // Recursively scan subdirectories
    if let Ok(entries) = std::fs::read_dir(current_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let dir_name = entry.file_name().to_string_lossy().to_string();
                // Skip .git directory but allow other hidden dirs like .claude, .cursor etc.
                if dir_name == ".git" {
                    continue;
                }
                scan_skills_recursive(&path, base_dir, out);
            }
        }
    }
}

/// Read skill name from SKILL.md in a directory
fn read_skill_name_from_dir(dir: &Path) -> Option<String> {
    let skill_md = dir.join("SKILL.md");
    if skill_md.exists() {
        parse_skill_md(&skill_md).map(|(name, _)| name)
    } else {
        None
    }
}

/// Recursively scan a directory for SKILL.md files and collect their paths.
/// When a SKILL.md is found, the directory path is added and its subdirectories are not scanned further.
fn scan_skills_recursive_paths(current_dir: &Path, out: &mut Vec<PathBuf>) {
    let skill_md = current_dir.join("SKILL.md");

    if skill_md.exists() {
        out.push(current_dir.to_path_buf());
        // Found skill, don't scan subdirectories of this skill dir
        return;
    }

    // Recursively scan subdirectories
    if let Ok(entries) = std::fs::read_dir(current_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let dir_name = entry.file_name().to_string_lossy().to_string();
                // Skip .git directory but allow other hidden dirs like .claude, .cursor etc.
                if dir_name == ".git" {
                    continue;
                }
                scan_skills_recursive_paths(&path, out);
            }
        }
    }
}

// --- Git cache ---

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RepoCacheMeta {
    last_fetched_ms: i64,
    head: Option<String>,
}

static GIT_CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn clone_to_cache(
    app: &crate::host::AppHandle<impl crate::host::Runtime>,
    cache_ttl_secs: i64,
    clone_url: &str,
    branch: Option<&str>,
    known_revision: Option<&str>,
) -> Result<(PathBuf, String)> {
    let _ = app;
    let cache_root = crate::app_paths::resolved_cache_dir().join("skills-git-cache");
    clone_to_cache_in_dir(
        &cache_root,
        cache_ttl_secs,
        clone_url,
        branch,
        known_revision,
    )
}

fn read_repo_cache_meta(repo_dir: &Path, meta_path: &Path) -> Option<RepoCacheMeta> {
    if !repo_dir.join(".git").exists() {
        return None;
    }
    let raw = std::fs::read_to_string(meta_path).ok()?;
    let meta = serde_json::from_str::<RepoCacheMeta>(&raw).ok()?;
    meta.head.as_ref()?;
    Some(meta)
}

fn write_repo_cache_meta(meta_path: &Path, head: &str) -> std::io::Result<()> {
    std::fs::write(
        meta_path,
        serde_json::to_string(&RepoCacheMeta {
            last_fetched_ms: now_ms(),
            head: Some(head.to_string()),
        })
        .unwrap_or_else(|_| "{}".to_string()),
    )
}

/// Clone or update a repo in the git cache rooted at `cache_root`.
///
/// `known_revision` is the commit recorded on the skill record (the
/// `source_revision` column). When present, a lightweight `git ls-remote`
/// probe checks whether the remote branch tip still equals the cached commit;
/// an unchanged repo reuses the existing checkout without running `git fetch`.
/// Probe failures fall back to the normal fetch path.
fn clone_to_cache_in_dir(
    cache_root: &Path,
    cache_ttl_secs: i64,
    clone_url: &str,
    branch: Option<&str>,
    known_revision: Option<&str>,
) -> Result<(PathBuf, String)> {
    std::fs::create_dir_all(cache_root)
        .with_context(|| format!("failed to create cache dir {:?}", cache_root))?;

    let repo_dir = cache_root.join(repo_cache_key(clone_url, branch));
    let meta_path = repo_dir.join(".skills-cache.json");

    let lock = GIT_CACHE_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|err| err.into_inner());

    let cached_meta = read_repo_cache_meta(&repo_dir, &meta_path);

    // Check cache freshness
    if let Some(meta) = cached_meta.as_ref() {
        if let Some(head) = meta.head.as_deref() {
            let ttl_ms = cache_ttl_secs.saturating_mul(1000);
            if ttl_ms > 0 && now_ms().saturating_sub(meta.last_fetched_ms) < ttl_ms {
                return Ok((repo_dir, head.to_string()));
            }
        }
    }

    // Update fast path: ask the remote for the branch tip before paying for a
    // full fetch. Reuse the cached checkout when it already sits on that
    // commit (normally the recorded `source_revision`, or a commit fetched by
    // an earlier update that did not finish recording it).
    if let (Some(known_revision), Some(cached_head)) = (
        known_revision,
        cached_meta
            .as_ref()
            .and_then(|meta| meta.head.as_deref()),
    ) {
        match crate::coding::skills::git_fetcher::probe_remote_head(clone_url, branch) {
            Ok(remote_head) if remote_head == cached_head => {
                log::debug!(
                    "[skills] git remote unchanged ({}), reusing cache for {} (recorded {})",
                    remote_head,
                    clone_url,
                    known_revision
                );
                let _ = write_repo_cache_meta(&meta_path, &remote_head);
                return Ok((repo_dir, remote_head));
            }
            Ok(remote_head) => {
                log::debug!(
                    "[skills] git remote moved for {}: recorded {} cached {} remote {}",
                    clone_url,
                    known_revision,
                    cached_head,
                    remote_head
                );
            }
            Err(err) => {
                log::debug!(
                    "[skills] git ls-remote probe failed for {}, falling back to fetch: {:#}",
                    clone_url,
                    err
                );
            }
        }
    }

    let rev = match clone_or_pull(clone_url, &repo_dir, branch) {
        Ok(rev) => rev,
        Err(err) => {
            // If cache got corrupted, retry once from a clean state
            if repo_dir.exists() {
                let _ = std::fs::remove_dir_all(&repo_dir);
            }
            clone_or_pull(clone_url, &repo_dir, branch).with_context(|| format!("{:#}", err))?
        }
    };

    let _ = write_repo_cache_meta(&meta_path, &rev);

    Ok((repo_dir, rev))
}

fn repo_cache_key(clone_url: &str, branch: Option<&str>) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(clone_url.as_bytes());
    hasher.update(b"\n");
    if let Some(b) = branch {
        hasher.update(b.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Initialize proxy settings from app settings database
async fn init_proxy_from_settings(state: &SqliteDbState) {
    let proxy_result = http_client::get_proxy_from_settings(state).await.ok();
    let proxy_mode = match proxy_result {
        Some((http_client::ProxyMode::Direct, _)) => GitProxyMode::Direct,
        Some((http_client::ProxyMode::Custom, url)) if !url.is_empty() => GitProxyMode::Custom(url),
        _ => GitProxyMode::System,
    };
    set_proxy(proxy_mode);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::skills::frontmatter::parse_skill_md_frontmatter;

    fn create_test_db() -> (tempfile::TempDir, SqliteDbState) {
        let temp_dir = tempfile::tempdir().expect("create temp db dir");
        let db_path = temp_dir.path().join("ai-toolbox.db");
        let state = SqliteDbState::open(db_path).expect("open sqlite test db");
        (temp_dir, state)
    }

    #[test]
    fn validate_custom_skill_name_accepts_and_rejects_expected_cases() {
        assert_eq!(
            validate_custom_skill_name("  my-alias_1.0  ").expect("valid alias"),
            "my-alias_1.0"
        );
        assert_eq!(
            validate_custom_skill_name("中文别名").expect("unicode alias"),
            "中文别名"
        );
        assert_eq!(
            validate_custom_skill_name(&"a".repeat(128)).expect("max length alias"),
            "a".repeat(128)
        );

        for invalid in [
            "",
            "   ",
            ".",
            "..",
            ".hidden",
            "foo.",
            "foo. ",
            "a/b",
            "a\\b",
            "a:b",
            "a<b>c",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\nb",
            "a\0b",
            &"a".repeat(129),
        ] {
            assert!(
                validate_custom_skill_name(invalid).is_err(),
                "expected invalid name error for {invalid:?}"
            );
        }
    }

    #[test]
    fn resolve_install_skill_name_uses_custom_only_when_non_blank() {
        assert_eq!(
            resolve_install_skill_name("orig".to_string(), None).unwrap(),
            "orig"
        );
        assert_eq!(
            resolve_install_skill_name("orig".to_string(), Some("   ")).unwrap(),
            "orig"
        );
        assert_eq!(
            resolve_install_skill_name("orig".to_string(), Some(" alias ")).unwrap(),
            "alias"
        );
        assert!(resolve_install_skill_name("orig".to_string(), Some(".hidden")).is_err());
    }

    #[test]
    fn sync_skill_md_name_to_record_updates_only_when_needed() {
        let temp = tempfile::tempdir().expect("temp dir");

        // Missing SKILL.md should succeed without creating one.
        let empty_dir = temp.path().join("no-md");
        std::fs::create_dir(&empty_dir).expect("create empty dir");
        sync_skill_md_name_to_record(&empty_dir, "alias").expect("no SKILL.md ok");
        assert!(!empty_dir.join("SKILL.md").exists());

        // Matching name should leave the file untouched.
        let same_dir = temp.path().join("same");
        std::fs::create_dir(&same_dir).expect("create same dir");
        let same_content = "---\nname: \"alias\"\ndescription: desc\n---\nbody\n";
        std::fs::write(same_dir.join("SKILL.md"), same_content).expect("write same SKILL.md");
        sync_skill_md_name_to_record(&same_dir, "alias").expect("same name ok");
        assert_eq!(
            std::fs::read_to_string(same_dir.join("SKILL.md")).expect("read same"),
            same_content
        );

        // Different name should rewrite SKILL.md name while keeping description and body.
        let diff_dir = temp.path().join("diff");
        std::fs::create_dir(&diff_dir).expect("create diff dir");
        std::fs::write(
            diff_dir.join("SKILL.md"),
            "---\nname: original\ndescription: desc\n---\nbody\n",
        )
        .expect("write diff SKILL.md");
        sync_skill_md_name_to_record(&diff_dir, "alias").expect("diff name ok");
        assert_eq!(
            parse_skill_md_frontmatter(&diff_dir.join("SKILL.md")),
            (Some("alias".to_string()), Some("desc".to_string()))
        );
    }

    #[tokio::test]
    async fn local_install_supports_alias_coexistence_ci_conflict_and_overwrite_metadata() {
        let (_db_temp, state) = create_test_db();
        let workspace = tempfile::tempdir().expect("temp workspace");
        let central_dir = workspace.path().join("central");
        let source_dir = workspace.path().join("my-skill");
        std::fs::create_dir_all(&source_dir).expect("create source");
        std::fs::write(
            source_dir.join("SKILL.md"),
            "---\nname: my-skill\ndescription: Original skill\n---\n# Hello\n",
        )
        .expect("write source SKILL.md");

        // 1. Default install.
        let first =
            install_local_skill_into_central_dir(&state, &central_dir, &source_dir, false, None)
                .await
                .expect("install default");
        assert_eq!(first.name, "my-skill");
        assert_eq!(first.central_path, central_dir.join("my-skill"));

        // 2. Duplicate without custom name fails with SKILL_EXISTS|.
        let dup_err =
            install_local_skill_into_central_dir(&state, &central_dir, &source_dir, false, None)
                .await
                .err()
                .expect("duplicate must fail");
        assert_eq!(dup_err.to_string(), "SKILL_EXISTS|my-skill");

        // 3. Reinstall with custom alias coexists and rewrites SKILL.md frontmatter name.
        let alias = install_local_skill_into_central_dir(
            &state,
            &central_dir,
            &source_dir,
            false,
            Some("my-skill-v2"),
        )
        .await
        .expect("install alias");
        assert_eq!(alias.name, "my-skill-v2");
        assert_eq!(alias.central_path, central_dir.join("my-skill-v2"));
        assert_ne!(alias.skill_id, first.skill_id);
        assert_eq!(
            parse_skill_md_frontmatter(&alias.central_path.join("SKILL.md"))
                .0
                .as_deref(),
            Some("my-skill-v2")
        );
        assert_eq!(
            alias.content_hash,
            compute_content_hash(&alias.central_path),
            "stored hash must be computed after rewriting SKILL.md"
        );

        // 4. Case-insensitive conflict check rejects different casing without overwrite.
        let ci_err = install_local_skill_into_central_dir(
            &state,
            &central_dir,
            &source_dir,
            false,
            Some("MY-SKILL-V2"),
        )
        .await
        .err()
        .expect("case-insensitive duplicate must fail");
        assert_eq!(ci_err.to_string(), "SKILL_EXISTS|MY-SKILL-V2");

        // 5. Overwrite preserves existing DB metadata (id, group, note, tags, enabled, disabled_previous_tools).
        let mut seeded = skill_store::get_skill_by_id(&state, &alias.skill_id)
            .await
            .expect("get alias")
            .expect("alias exists");
        seeded.user_group = Some("CustomGroup".to_string());
        seeded.group_id = Some("grp-1".to_string());
        seeded.user_note = Some("keep this note".to_string());
        seeded.tags = vec!["tag-a".to_string(), "tag-b".to_string()];
        seeded.management_enabled = false;
        seeded.disabled_previous_tools = vec!["codex".to_string()];
        skill_store::upsert_skill(&state, &seeded)
            .await
            .expect("seed metadata");

        let overwritten = install_local_skill_into_central_dir(
            &state,
            &central_dir,
            &source_dir,
            true,
            Some("my-skill-v2"),
        )
        .await
        .expect("overwrite alias");
        assert_eq!(overwritten.skill_id, alias.skill_id);

        let reloaded = skill_store::get_skill_by_id(&state, &overwritten.skill_id)
            .await
            .expect("reload")
            .expect("reloaded exists");
        assert_eq!(reloaded.user_group.as_deref(), Some("CustomGroup"));
        assert_eq!(reloaded.group_id.as_deref(), Some("grp-1"));
        assert_eq!(reloaded.user_note.as_deref(), Some("keep this note"));
        assert_eq!(reloaded.tags, vec!["tag-a".to_string(), "tag-b".to_string()]);
        assert!(!reloaded.management_enabled);
        assert_eq!(reloaded.disabled_previous_tools, vec!["codex".to_string()]);

        // 6. Staging alignment during update keeps hash identical when source has not changed.
        let staging_dir = workspace.path().join("staging");
        copy_skill_dir(&source_dir, &staging_dir).expect("copy to staging");
        sync_skill_md_name_to_record(&staging_dir, &reloaded.name).expect("align staging");
        assert_eq!(
            compute_content_hash(&staging_dir),
            compute_content_hash(&overwritten.central_path)
        );
    }

    #[tokio::test]
    async fn local_selection_install_uses_custom_name_over_frontmatter_name() {
        let (_db_temp, state) = create_test_db();
        let workspace = tempfile::tempdir().expect("temp workspace");
        let central_dir = workspace.path().join("central");
        let repo_dir = workspace.path().join("repo");
        let sub_dir = repo_dir.join("skills").join("review");
        std::fs::create_dir_all(&sub_dir).expect("create subdir");
        std::fs::write(
            sub_dir.join("SKILL.md"),
            "---\nname: review\ndescription: Review code\n---\n",
        )
        .expect("write sub SKILL.md");

        let installed = install_local_skill_from_selection_into_central_dir(
            &state,
            &central_dir,
            &repo_dir,
            "skills/review",
            false,
            Some("review-team-b"),
        )
        .await
        .expect("install selection with alias");

        assert_eq!(installed.name, "review-team-b");
        assert_eq!(installed.central_path, central_dir.join("review-team-b"));
        assert_eq!(
            parse_skill_md_frontmatter(&installed.central_path.join("SKILL.md"))
                .0
                .as_deref(),
            Some("review-team-b")
        );
    }

    #[test]
    fn cleanup_stale_update_staging_dirs_removes_only_staging_dirs() {
        let temp = tempfile::tempdir().expect("temp dir");
        let central_dir = temp.path().join("central");
        let normal_skill = central_dir.join("my-skill");
        std::fs::create_dir_all(&normal_skill).expect("create normal skill");
        std::fs::write(normal_skill.join("SKILL.md"), "# My Skill\n").expect("write skill");

        let stale_staging = central_dir.join(format!("{}test-uuid", SKILL_UPDATE_STAGING_PREFIX));
        std::fs::create_dir_all(stale_staging.join("nested")).expect("create staging dir");
        std::fs::write(stale_staging.join("nested").join("foo.txt"), "stale")
            .expect("write staging file");

        let staging_named_file = central_dir.join(format!("{}.txt", SKILL_UPDATE_STAGING_PREFIX));
        std::fs::write(&staging_named_file, "keep file").expect("write staging-named file");
        let hidden_dir = central_dir.join(".other-hidden");
        std::fs::create_dir_all(&hidden_dir).expect("create hidden dir");
        std::fs::write(hidden_dir.join("marker.txt"), "keep").expect("write hidden file");
        let hidden_file = central_dir.join(".DS_Store");
        std::fs::write(&hidden_file, "keep").expect("write hidden file");

        assert_eq!(cleanup_stale_update_staging_dirs(&central_dir), 1);
        assert!(!stale_staging.exists());
        assert!(normal_skill.join("SKILL.md").is_file());
        assert!(staging_named_file.is_file());
        assert!(hidden_dir.join("marker.txt").is_file());
        assert!(hidden_file.is_file());
        assert_eq!(cleanup_stale_update_staging_dirs(&central_dir), 0);
        assert_eq!(
            cleanup_stale_update_staging_dirs(&temp.path().join("missing")),
            0
        );
    }

    #[test]
    fn cleanup_stale_update_staging_dirs_does_not_follow_directory_symlinks() {
        let temp = tempfile::tempdir().expect("temp dir");
        let central_dir = temp.path().join("central");
        let outside_dir = temp.path().join("outside");
        std::fs::create_dir_all(&central_dir).expect("create central dir");
        std::fs::create_dir_all(&outside_dir).expect("create outside dir");
        std::fs::write(outside_dir.join("precious.txt"), "keep").expect("write outside file");

        let link_path = central_dir.join(format!("{}symlink-uuid", SKILL_UPDATE_STAGING_PREFIX));
        #[cfg(unix)]
        let link_result = std::os::unix::fs::symlink(&outside_dir, &link_path);
        #[cfg(windows)]
        let link_result = std::os::windows::fs::symlink_dir(&outside_dir, &link_path);
        #[cfg(not(any(unix, windows)))]
        let link_result: std::io::Result<()> = Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symlinks unsupported on this platform",
        ));

        if link_result.is_err() {
            // Windows without symlink privileges cannot create the link; the
            // direct-child directory/file boundary is covered by the previous test.
            return;
        }

        assert_eq!(cleanup_stale_update_staging_dirs(&central_dir), 0);
        assert!(outside_dir.join("precious.txt").is_file());
        assert!(std::fs::symlink_metadata(&link_path)
            .expect("metadata of symlink")
            .file_type()
            .is_symlink());
    }

    #[test]
    fn staging_dir_guard_removes_dir_on_drop_unless_disarmed() {
        let temp = tempfile::tempdir().expect("temp dir");

        let dropped_path = temp.path().join("drop-me");
        std::fs::create_dir_all(&dropped_path).expect("create dropped staging dir");
        std::fs::write(dropped_path.join("file.txt"), "stale").expect("write file");
        {
            let _guard = StagingDirGuard::new(dropped_path.clone());
        }
        assert!(!dropped_path.exists());

        let kept_path = temp.path().join("keep-me");
        std::fs::create_dir_all(&kept_path).expect("create kept staging dir");
        {
            let mut guard = StagingDirGuard::new(kept_path.clone());
            guard.disarm();
        }
        assert!(kept_path.is_dir());
    }

    #[test]
    fn cleanup_stale_update_staging_dirs_skips_active_guards() {
        let temp = tempfile::tempdir().expect("temp dir");
        let central_dir = temp.path().join("central");
        let active_staging = central_dir.join(".skills-update-active");
        let stale_staging = central_dir.join(".skills-update-stale");
        std::fs::create_dir_all(&active_staging).expect("create active staging dir");
        std::fs::write(active_staging.join("in-progress.txt"), "active")
            .expect("write active file");
        std::fs::create_dir_all(&stale_staging).expect("create stale staging dir");
        std::fs::write(stale_staging.join("stale.txt"), "stale").expect("write stale file");

        let _active_guard = StagingDirGuard::new(active_staging.clone());

        assert_eq!(cleanup_stale_update_staging_dirs(&central_dir), 1);
        assert!(active_staging.join("in-progress.txt").is_file());
        assert!(!stale_staging.exists());
    }

    #[test]
    fn cleanup_stale_update_staging_dirs_removes_readonly_files() {
        let temp = tempfile::tempdir().expect("temp dir");
        let central_dir = temp.path().join("central");
        let staging_dir = central_dir.join(format!("{}readonly-uuid", SKILL_UPDATE_STAGING_PREFIX));
        std::fs::create_dir_all(&staging_dir).expect("create staging dir");
        let readonly_file = staging_dir.join("readonly.txt");
        std::fs::write(&readonly_file, "readonly").expect("write readonly file");
        let mut permissions = std::fs::metadata(&readonly_file)
            .expect("readonly metadata")
            .permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&readonly_file, permissions).expect("mark readonly");

        assert_eq!(cleanup_stale_update_staging_dirs(&central_dir), 1);
        assert!(!staging_dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn remove_dir_all_with_retry_removes_readonly_directory_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("temp dir");
        let staging_dir = temp.path().join("readonly-staging");
        let nested_dir = staging_dir.join("nested");
        std::fs::create_dir_all(&nested_dir).expect("create staging dir");
        let readonly_file = nested_dir.join("readonly.txt");
        std::fs::write(&readonly_file, "readonly").expect("write readonly file");
        std::fs::set_permissions(&readonly_file, std::fs::Permissions::from_mode(0o444))
            .expect("mark readonly file");
        std::fs::set_permissions(&nested_dir, std::fs::Permissions::from_mode(0o555))
            .expect("mark readonly nested dir");
        std::fs::set_permissions(&staging_dir, std::fs::Permissions::from_mode(0o555))
            .expect("mark readonly staging dir");

        remove_dir_all_with_retry(&staging_dir).expect("remove readonly directory");

        assert!(!staging_dir.exists());
    }

    #[cfg(windows)]
    #[test]
    fn cleanup_stale_update_staging_dirs_does_not_follow_ntfs_junctions() {
        let temp = tempfile::tempdir().expect("temp dir");
        let central_dir = temp.path().join("central");
        let outside_dir = temp.path().join("outside");
        std::fs::create_dir_all(&central_dir).expect("create central dir");
        std::fs::create_dir_all(&outside_dir).expect("create outside dir");
        std::fs::write(outside_dir.join("precious.txt"), "keep").expect("write outside file");

        let junction_path =
            central_dir.join(format!("{}junction-uuid", SKILL_UPDATE_STAGING_PREFIX));
        junction::create(&outside_dir, &junction_path).expect("create junction");

        assert_eq!(cleanup_stale_update_staging_dirs(&central_dir), 0);
        assert!(outside_dir.join("precious.txt").is_file());
        assert!(std::fs::symlink_metadata(&junction_path).is_ok());
        assert!(junction::exists(&junction_path).unwrap_or(false));
    }

    fn run_git_in(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn init_git_skill_repo(dir: &Path, skill_md: &str) -> String {
        std::fs::create_dir_all(dir).expect("create git repo dir");
        run_git_in(dir, &["init", "--initial-branch=main"]);
        run_git_in(dir, &["config", "user.email", "test@example.com"]);
        run_git_in(dir, &["config", "user.name", "Test User"]);
        std::fs::write(dir.join("SKILL.md"), skill_md).expect("write SKILL.md");
        run_git_in(dir, &["add", "."]);
        run_git_in(dir, &["commit", "-m", "initial"]);
        run_git_in(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn git_probe_reports_remote_branch_head() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let remote = workspace.path().join("remote");
        let head = init_git_skill_repo(&remote, "---\nname: demo\n---\nfirst\n");
        let remote_url = remote.to_string_lossy().to_string();

        assert_eq!(
            crate::coding::skills::git_fetcher::probe_remote_head(&remote_url, Some("main"))
                .expect("probe branch head"),
            head
        );
        assert_eq!(
            crate::coding::skills::git_fetcher::probe_remote_head(&remote_url, None).expect("probe HEAD"),
            head
        );
        assert!(crate::coding::skills::git_fetcher::probe_remote_head(&remote_url, Some("missing")).is_err());
    }

    #[test]
    fn git_cache_reuses_unchanged_remote_without_fetching() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let remote = workspace.path().join("remote");
        let head = init_git_skill_repo(&remote, "---\nname: demo\n---\nfirst\n");
        let remote_url = remote.to_string_lossy().to_string();
        let cache_root = workspace.path().join("cache");

        let (repo_dir, first_rev) =
            clone_to_cache_in_dir(&cache_root, 0, &remote_url, Some("main"), Some(&head))
                .expect("initial clone into cache");
        assert_eq!(first_rev, head);
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("SKILL.md"))
                .unwrap()
                .replace("\r\n", "\n"),
            "---\nname: demo\n---\nfirst\n"
        );

        // Break the cached checkout's origin so any `git fetch` would fail,
        // and leave an untracked marker that only survives when the cache is
        // reused untouched.
        run_git_in(&repo_dir, &["remote", "set-url", "origin", "missing-origin"]);
        let marker = repo_dir.join("cache-reuse-marker.txt");
        std::fs::write(&marker, "kept").expect("write marker");

        let (reused_dir, reused_rev) =
            clone_to_cache_in_dir(&cache_root, 0, &remote_url, Some("main"), Some(&head))
                .expect("reuse unchanged cache");
        assert_eq!(reused_dir, repo_dir);
        assert_eq!(reused_rev, head);
        assert!(marker.is_file(), "unchanged remote must skip git fetch");
    }

    #[test]
    fn git_cache_fetches_when_remote_has_a_new_commit() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let remote = workspace.path().join("remote");
        let first_head = init_git_skill_repo(&remote, "---\nname: demo\n---\nfirst\n");
        let remote_url = remote.to_string_lossy().to_string();
        let cache_root = workspace.path().join("cache");

        let (_repo_dir, first_rev) =
            clone_to_cache_in_dir(&cache_root, 0, &remote_url, Some("main"), Some(&first_head))
                .expect("initial clone");
        assert_eq!(first_rev, first_head);

        std::fs::write(
            remote.join("SKILL.md"),
            "---\nname: demo\n---\nsecond\n",
        )
        .expect("write updated SKILL.md");
        run_git_in(&remote, &["add", "."]);
        run_git_in(&remote, &["commit", "-m", "second"]);
        let second_head = run_git_in(&remote, &["rev-parse", "HEAD"]);
        assert_ne!(first_head, second_head);

        let (repo_dir, second_rev) =
            clone_to_cache_in_dir(&cache_root, 0, &remote_url, Some("main"), Some(&first_head))
                .expect("pull new commit");
        assert_eq!(second_rev, second_head);
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("SKILL.md"))
                .unwrap()
                .replace("\r\n", "\n"),
            "---\nname: demo\n---\nsecond\n"
        );
    }
}
