use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::adapter::{get_sync_detail, parse_sync_details};
use super::central_repo::{
    ensure_central_repo, resolve_central_repo_path_without_app, to_relative_central_path,
};
use super::commands::sync_skill_to_tool_record;
use super::skill_store;
use super::sync_engine::remove_path;
use super::tool_adapters::{resolve_runtime_skills_path_with_state_async, runtime_adapter_by_key};
use super::types::{
    now_ms, CustomTool, Skill, SkillTarget, UpdateResultDto, UpdateTargetResultDto,
};
use crate::SqliteDbState;

pub const BUILTIN_AI_TOOLBOX_SKILL_ID: &str = "builtin:ai-toolbox";
pub const BUILTIN_AI_TOOLBOX_SKILL_NAME: &str = "ai-toolbox";
pub const BUILTIN_SOURCE_TYPE: &str = "builtin";
pub const BUILTIN_AI_TOOLBOX_VERSION: &str = env!("CARGO_PKG_VERSION");

const DEFAULT_BUILTIN_TOOL: &str = "shared_agents";
const BUILTIN_SKILL_MD: &str =
    include_str!("../../../resources/builtin_skills/ai-toolbox/SKILL.md");
const BUILTIN_PLUGINS_REFERENCE: &str =
    include_str!("../../../resources/builtin_skills/ai-toolbox/references/plugins.md");
const BUILTIN_CONTROL_CLI_REFERENCE: &str =
    include_str!("../../../resources/builtin_skills/ai-toolbox/references/control-cli.md");
const BUILTIN_DOCKER_REFERENCE: &str =
    include_str!("../../../resources/builtin_skills/ai-toolbox/references/docker.md");

pub const BUILTIN_SKILL_DELETE_ERROR: &str =
    "Built-in skills cannot be deleted. Uncheck the tools that should stop syncing this skill instead.";
pub const BUILTIN_SKILL_EDIT_ERROR: &str =
    "Built-in skills follow the application version and cannot be edited.";
pub const BUILTIN_SKILL_DISABLE_ERROR: &str =
    "Built-in skills are always managed. Uncheck the tools that should stop syncing this skill instead.";
pub const BUILTIN_SKILL_OVERWRITE_ERROR: &str =
    "Built-in skills are updated by AI Toolbox and cannot be overwritten by an install.";

/// A Skill is built in when its row explicitly says so, or when it owns the
/// reserved built-in id. The id check keeps the protection working even for
/// rows written before `source_type = "builtin"` existed.
pub fn is_builtin_skill(skill: &Skill) -> bool {
    skill.source_type == BUILTIN_SOURCE_TYPE || skill.id == BUILTIN_AI_TOOLBOX_SKILL_ID
}

pub fn guard_builtin_delete(skill: &Skill) -> Result<(), String> {
    if is_builtin_skill(skill) {
        return Err(BUILTIN_SKILL_DELETE_ERROR.to_string());
    }
    Ok(())
}

pub fn guard_builtin_metadata_edit(skill: &Skill) -> Result<(), String> {
    if is_builtin_skill(skill) {
        return Err(BUILTIN_SKILL_EDIT_ERROR.to_string());
    }
    Ok(())
}

pub fn guard_builtin_disable(skill: &Skill) -> Result<(), String> {
    if is_builtin_skill(skill) {
        return Err(BUILTIN_SKILL_DISABLE_ERROR.to_string());
    }
    Ok(())
}

pub fn guard_builtin_overwrite(skill: &Skill) -> Result<(), String> {
    if is_builtin_skill(skill) {
        return Err(BUILTIN_SKILL_OVERWRITE_ERROR.to_string());
    }
    Ok(())
}

fn embedded_files() -> [(&'static str, &'static str); 4] {
    [
        ("SKILL.md", BUILTIN_SKILL_MD),
        ("references/plugins.md", BUILTIN_PLUGINS_REFERENCE),
        ("references/control-cli.md", BUILTIN_CONTROL_CLI_REFERENCE),
        ("references/docker.md", BUILTIN_DOCKER_REFERENCE),
    ]
}

/// Stable hash over the app version and every embedded file. A version bump
/// changes the hash even when the Markdown itself did not change, so the
/// stored revision always tracks the binary that wrote it. Tool copies are
/// refreshed separately, based on the actual embedded file contents.
pub fn builtin_content_hash() -> String {
    let mut hasher = Sha256::new();
    hasher.update(BUILTIN_AI_TOOLBOX_VERSION.as_bytes());
    for (relative_path, content) in embedded_files() {
        hasher.update(relative_path.as_bytes());
        hasher.update([0]);
        hasher.update(content.as_bytes());
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

fn builtin_skill_dir(central_dir: &Path) -> PathBuf {
    central_dir.join(BUILTIN_AI_TOOLBOX_SKILL_NAME)
}

/// Headless/server builds and runs with an explicit isolated data directory
/// must not write the built-in Skill into the host's `~/.agents/skills`.
fn should_skip_host_builtin_sync(is_desktop_build: bool, env_data_dir: Option<&str>) -> bool {
    !is_desktop_build
        || env_data_dir.is_some_and(|value| !value.trim().is_empty())
}

fn should_skip_default_builtin_tool_install() -> bool {
    should_skip_host_builtin_sync(
        cfg!(feature = "desktop"),
        std::env::var("AI_TOOLBOX_DATA_DIR").ok().as_deref(),
    )
}

fn builtin_dir_matches(dir: &Path) -> bool {
    for (relative_path, expected) in embedded_files() {
        match fs::read(dir.join(relative_path)) {
            Ok(actual) if actual == expected.as_bytes() => {}
            _ => return false,
        }
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name != "SKILL.md" && name != "references" {
            return false;
        }
    }

    let references_dir = dir.join("references");
    if !references_dir.is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(&references_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name != "plugins.md" && name != "control-cli.md" && name != "docker.md" {
            return false;
        }
    }

    true
}

fn write_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Built-in skill path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create {}: {}", parent.display(), error))?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("builtin");
    let temp_path = parent.join(format!(".{}.tmp-{}", file_name, std::process::id()));
    fs::write(&temp_path, content)
        .map_err(|error| format!("Failed to write {}: {}", temp_path.display(), error))?;

    // Windows `rename` refuses to replace an existing file.
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&temp_path, path)
        .map_err(|error| format!("Failed to replace {}: {}", path.display(), error))?;
    Ok(())
}

fn remove_dir_entries_except(dir: &Path, allowed: &[&str]) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Failed to read {}: {}", dir.display(), error)),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if allowed
            .iter()
            .any(|allowed_name| allowed_name.as_bytes() == name.as_bytes())
        {
            continue;
        }
        remove_path(&entry.path().to_string_lossy()).map_err(|error| {
            format!(
                "Failed to remove stale {}: {}",
                entry.path().display(),
                error
            )
        })?;
    }
    Ok(())
}

fn write_builtin_skill_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir.join("references"))
        .map_err(|error| format!("Failed to create {}: {}", dir.display(), error))?;

    for (relative_path, content) in embedded_files() {
        write_atomic(&dir.join(relative_path), content.as_bytes())?;
    }

    remove_dir_entries_except(dir, &["SKILL.md", "references"])?;
    remove_dir_entries_except(
        &dir.join("references"),
        &["plugins.md", "control-cli.md", "docker.md"],
    )?;
    Ok(())
}

fn new_builtin_skill(central_path: String, content_hash: String) -> Skill {
    let now = now_ms();
    Skill {
        id: BUILTIN_AI_TOOLBOX_SKILL_ID.to_string(),
        name: BUILTIN_AI_TOOLBOX_SKILL_NAME.to_string(),
        source_type: BUILTIN_SOURCE_TYPE.to_string(),
        source_ref: Some(BUILTIN_AI_TOOLBOX_SKILL_NAME.to_string()),
        source_revision: Some(BUILTIN_AI_TOOLBOX_VERSION.to_string()),
        central_path,
        content_hash: Some(content_hash),
        created_at: now,
        updated_at: now,
        last_sync_at: None,
        status: "ok".to_string(),
        sort_index: -1,
        user_group: None,
        group_id: None,
        user_note: None,
        management_enabled: true,
        disabled_previous_tools: Vec::new(),
        tags: Vec::new(),
        enabled_tools: Vec::new(),
        sync_details: None,
    }
}

/// Outcome of one `ensure_builtin_skills_internal` pass. Carries enough detail
/// for the single-Skill update path without turning the routine startup call
/// into an error source: target failures are reported in `targets` (and written
/// back to `sync_details`) instead of aborting the pass.
#[derive(Debug, Default)]
struct BuiltinEnsureOutcome {
    content_changed: bool,
    updated_targets: Vec<String>,
    targets: Vec<UpdateTargetResultDto>,
}

/// Extract the candidate target path from a `TOOL_NOT_INSTALLED|key|skills_dir`
/// error. Used only to give the recorded skipped target a useful path.
fn target_path_from_not_installed_error(error: &str, skill_name: &str) -> String {
    let mut parts = error.splitn(3, '|');
    let _prefix = parts.next();
    let _tool = parts.next();
    match parts.next() {
        Some(skills_dir) if !skills_dir.is_empty() => {
            Path::new(skills_dir).join(skill_name).to_string_lossy().to_string()
        }
        _ => String::new(),
    }
}

/// Sync one built-in Skill target and record the outcome in `sync_details`.
///
/// Success is already persisted by `sync_skill_to_tool_record`. Real failures
/// are written back as `status = "error"`, preserving the previous target
/// path/mode and `synced_at` so a later pass can retry and recover.
/// `TOOL_NOT_INSTALLED|...` is only reported as `skipped` in the returned DTO
/// and never modifies `sync_details`, matching the update paths in
/// `installer.rs` and `commands.rs`.
async fn sync_builtin_tool_detailed(
    db: &SqliteDbState,
    skill: &Skill,
    tool: &str,
    source_path: &Path,
    overwrite: bool,
    custom_tools: &[CustomTool],
) -> (bool, UpdateTargetResultDto) {
    match sync_skill_to_tool_record(db, skill, tool, source_path, overwrite, custom_tools).await {
        Ok(_) => {
            let persisted = skill_store::get_skill_target(db, &skill.id, tool)
                .await
                .ok()
                .flatten();
            let (mode, target_path, synced_at) = match persisted {
                Some(target) => (target.mode, target.target_path, target.synced_at),
                None => ("symlink".to_string(), String::new(), None),
            };
            (
                true,
                UpdateTargetResultDto {
                    tool: tool.to_string(),
                    mode,
                    status: "ok".to_string(),
                    target_path,
                    synced_at,
                    error: None,
                },
            )
        }
        Err(error) => {
            let skipped = error.starts_with("TOOL_NOT_INSTALLED|");
            let status = if skipped { "skipped" } else { "error" };
            log::warn!(
                "Failed to refresh built-in Skill '{}' on tool '{}': {}",
                skill.name,
                tool,
                error
            );
            let existing = skill_store::get_skill_target(db, &skill.id, tool)
                .await
                .ok()
                .flatten();
            let (mode, target_path, synced_at) = match existing {
                Some(target) => (target.mode, target.target_path, target.synced_at),
                None => (
                    "symlink".to_string(),
                    target_path_from_not_installed_error(&error, &skill.name),
                    None,
                ),
            };
            if !skipped {
                let record = SkillTarget {
                    tool: tool.to_string(),
                    target_path: target_path.clone(),
                    mode: mode.clone(),
                    status: "error".to_string(),
                    synced_at,
                    error_message: Some(error.clone()),
                };
                if let Err(write_error) =
                    skill_store::upsert_skill_target(db, &skill.id, &record).await
                {
                    log::warn!(
                        "Failed to record built-in Skill '{}' target failure on tool '{}': {}",
                        skill.name,
                        tool,
                        write_error
                    );
                }
            }
            (
                false,
                UpdateTargetResultDto {
                    tool: tool.to_string(),
                    mode,
                    status: status.to_string(),
                    target_path,
                    synced_at,
                    // Report the user-facing reason, not the internal
                    // `TOOL_NOT_INSTALLED|key|path` sentinel.
                    error: Some(if skipped {
                        "tool is not installed".to_string()
                    } else {
                        error
                    }),
                },
            )
        }
    }
}

fn update_target_result_from_record(target: SkillTarget) -> UpdateTargetResultDto {
    UpdateTargetResultDto {
        tool: target.tool,
        mode: target.mode,
        status: target.status,
        target_path: target.target_path,
        synced_at: target.synced_at,
        error: target.error_message,
    }
}

async fn resync_enabled_builtin_tools_detailed(
    db: &SqliteDbState,
    skill: &Skill,
    source_path: &Path,
    only_errored: bool,
) -> (Vec<String>, Vec<UpdateTargetResultDto>) {
    let mut updated_targets = Vec::new();
    let mut targets = Vec::new();
    if skill.enabled_tools.is_empty() {
        return (updated_targets, targets);
    }
    let custom_tools = skill_store::get_custom_tools(db).await.unwrap_or_default();
    for tool in &skill.enabled_tools {
        if only_errored {
            if let Some(existing) = get_sync_detail(&skill.sync_details, tool) {
                if existing.status != "error" {
                    targets.push(update_target_result_from_record(existing));
                    continue;
                }
            }
        }
        let (updated, result) =
            sync_builtin_tool_detailed(db, skill, tool, source_path, true, &custom_tools).await;
        if updated && !updated_targets.iter().any(|existing| existing == tool) {
            updated_targets.push(tool.clone());
        }
        targets.push(result);
    }
    (updated_targets, targets)
}

fn existing_builtin_targets(skill: &Skill) -> Vec<UpdateTargetResultDto> {
    parse_sync_details(skill)
        .into_iter()
        .map(update_target_result_from_record)
        .collect()
}

#[cfg(test)]
thread_local! {
    /// Test-only override so a test can exercise the default install path
    /// against an isolated custom tool instead of the host's `~/.agents/skills`.
    static TEST_DEFAULT_BUILTIN_TOOL_OVERRIDE: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

/// Install the built-in Skill into the Universal (`shared_agents`) directory
/// the first time it is created. Creating the tool directory is deliberate:
/// Universal is the cross-tool public directory, and a first-run machine does
/// not necessarily have `~/.agents` yet. A pre-existing foreign directory is
/// never overwritten; the sync fails with `TARGET_EXISTS|...`, the caller only
/// logs a warning, and the Skill stays unsynced in the database for the user
/// to decide.
async fn install_default_builtin_tool(
    db: &SqliteDbState,
    skill: &Skill,
    source_path: &Path,
) -> Result<UpdateTargetResultDto, String> {
    #[cfg(test)]
    let tool_key = TEST_DEFAULT_BUILTIN_TOOL_OVERRIDE
        .with(|slot| slot.borrow().clone())
        .unwrap_or(DEFAULT_BUILTIN_TOOL);
    #[cfg(not(test))]
    let tool_key = DEFAULT_BUILTIN_TOOL;

    let custom_tools = skill_store::get_custom_tools(db).await.unwrap_or_default();
    let adapter = runtime_adapter_by_key(tool_key, &custom_tools)
        .ok_or_else(|| format!("Unknown built-in tool: {}", tool_key))?;
    let skills_dir = resolve_runtime_skills_path_with_state_async(db, &adapter)
        .await
        .map_err(|error| error.to_string())?;
    fs::create_dir_all(&skills_dir).map_err(|error| {
        format!(
            "Failed to create Universal Skills directory {}: {}",
            skills_dir.display(),
            error
        )
    })?;

    // Never go through `sync_builtin_tool_detailed` here: a failed first
    // install (for example an external directory with the same name) must not
    // write a target row, otherwise `shared_agents` would be added to
    // `enabled_tools` and a later upgrade would overwrite the external
    // directory.
    let synced = sync_skill_to_tool_record(
        db,
        skill,
        tool_key,
        source_path,
        false,
        &custom_tools,
    )
    .await?;

    let persisted = skill_store::get_skill_target(db, &skill.id, tool_key)
        .await
        .ok()
        .flatten();
    let (mode, target_path, synced_at) = match persisted {
        Some(target) => (target.mode, target.target_path, target.synced_at),
        None => (synced.mode_used, synced.target_path, Some(now_ms())),
    };
    Ok(UpdateTargetResultDto {
        tool: tool_key.to_string(),
        mode,
        status: "ok".to_string(),
        target_path,
        synced_at,
        error: None,
    })
}

async fn ensure_builtin_skills_internal(
    db: &SqliteDbState,
    install_default_tool: bool,
    resync_tools: bool,
) -> Result<BuiltinEnsureOutcome, String> {
    let central_dir = resolve_central_repo_path_without_app(db)?;
    ensure_central_repo(&central_dir).map_err(|error| error.to_string())?;

    let skill_dir = builtin_skill_dir(&central_dir);
    let relative_central_path = to_relative_central_path(&skill_dir, &central_dir);
    let embedded_hash = builtin_content_hash();
    let version = BUILTIN_AI_TOOLBOX_VERSION.to_string();

    if let Some(mut skill) = skill_store::get_skill_by_id(db, BUILTIN_AI_TOOLBOX_SKILL_ID).await? {
        let files_were_stale = !builtin_dir_matches(&skill_dir);
        if files_were_stale {
            write_builtin_skill_dir(&skill_dir)?;
        }

        let mut db_changed = false;
        if skill.name != BUILTIN_AI_TOOLBOX_SKILL_NAME {
            skill.name = BUILTIN_AI_TOOLBOX_SKILL_NAME.to_string();
            db_changed = true;
        }
        if skill.source_type != BUILTIN_SOURCE_TYPE {
            skill.source_type = BUILTIN_SOURCE_TYPE.to_string();
            db_changed = true;
        }
        if skill.source_ref.as_deref() != Some(BUILTIN_AI_TOOLBOX_SKILL_NAME) {
            skill.source_ref = Some(BUILTIN_AI_TOOLBOX_SKILL_NAME.to_string());
            db_changed = true;
        }
        if skill.source_revision.as_deref() != Some(version.as_str()) {
            skill.source_revision = Some(version.clone());
            db_changed = true;
        }
        if skill.content_hash.as_deref() != Some(embedded_hash.as_str()) {
            skill.content_hash = Some(embedded_hash.clone());
            db_changed = true;
        }
        if skill.central_path != relative_central_path {
            skill.central_path = relative_central_path;
            db_changed = true;
        }
        if !skill.management_enabled {
            skill.management_enabled = true;
            db_changed = true;
        }
        if skill.status != "ok" {
            skill.status = "ok".to_string();
            db_changed = true;
        }
        if files_were_stale || db_changed {
            skill.updated_at = now_ms();
            skill_store::upsert_skill(db, &skill).await?;
        }

        let has_errored_target = skill.enabled_tools.iter().any(|tool| {
            get_sync_detail(&skill.sync_details, tool)
                .is_some_and(|target| target.status == "error")
        });

        if resync_tools && (files_were_stale || has_errored_target) {
            // Stale central files need a full resync; when the content did not
            // change, only retry targets left in `status = "error"` and report
            // healthy targets from their recorded `sync_details` without
            // touching disk again.
            let only_errored = !files_were_stale;
            let (updated_targets, targets) =
                resync_enabled_builtin_tools_detailed(db, &skill, &skill_dir, only_errored)
                    .await;
            return Ok(BuiltinEnsureOutcome {
                content_changed: files_were_stale,
                updated_targets,
                targets,
            });
        }
        return Ok(BuiltinEnsureOutcome {
            content_changed: files_were_stale,
            updated_targets: Vec::new(),
            targets: if resync_tools {
                existing_builtin_targets(&skill)
            } else {
                Vec::new()
            },
        });
    }

    // A user-managed Skill with the same name owns the directory name. Never
    // clobber it; the built-in row is skipped until the user renames/removes it.
    if skill_store::get_skill_by_name_ci(db, BUILTIN_AI_TOOLBOX_SKILL_NAME)
        .await?
        .is_some()
    {
        log::warn!(
            "Skipped creating built-in Skill '{}' because another managed Skill already uses that name",
            BUILTIN_AI_TOOLBOX_SKILL_NAME
        );
        return Ok(BuiltinEnsureOutcome::default());
    }

    if skill_dir.exists() && !builtin_dir_matches(&skill_dir) {
        log::warn!(
            "Skipped creating built-in Skill '{}' because {} already exists and is not the embedded version",
            BUILTIN_AI_TOOLBOX_SKILL_NAME,
            skill_dir.display()
        );
        return Ok(BuiltinEnsureOutcome::default());
    }

    write_builtin_skill_dir(&skill_dir)?;
    let skill = new_builtin_skill(relative_central_path, embedded_hash);
    skill_store::upsert_skill(db, &skill).await?;

    let mut outcome = BuiltinEnsureOutcome {
        content_changed: true,
        updated_targets: Vec::new(),
        targets: Vec::new(),
    };
    if install_default_tool {
        if should_skip_default_builtin_tool_install() {
            log::debug!(
                "Skipping built-in Skill sync to Universal: headless build or isolated data directory"
            );
        } else {
            match install_default_builtin_tool(db, &skill, &skill_dir).await {
                Ok(result) => {
                    if result.status == "ok" {
                        outcome.updated_targets.push(DEFAULT_BUILTIN_TOOL.to_string());
                    }
                    outcome.targets.push(result);
                }
                Err(error) => {
                    log::warn!(
                        "Built-in Skill '{}' was created but could not be synced to Universal: {}",
                        skill.name,
                        error
                    );
                    outcome.targets.push(UpdateTargetResultDto {
                        tool: DEFAULT_BUILTIN_TOOL.to_string(),
                        mode: "symlink".to_string(),
                        status: "error".to_string(),
                        target_path: String::new(),
                        synced_at: None,
                        error: Some(error),
                    });
                }
            }
        }
    }

    Ok(outcome)
}

/// Ensure the versioned built-in `ai-toolbox` Skill exists in the central repo
/// and matches the content embedded in the running binary.
///
/// Idempotent: it is safe to call at startup and from the managed-skills query.
pub async fn ensure_builtin_skills(db: &SqliteDbState) -> Result<(), String> {
    ensure_builtin_skills_internal(db, true, true)
        .await
        .map(|_| ())
}

/// Same as [`ensure_builtin_skills`], but reports the detailed update outcome
/// (`content_changed`, `updated_targets` and per-target results) for the single
/// Skill update path. Resyncs when embedded files changed OR when an enabled
/// tool target was left in `status = "error"` by an earlier update.
pub(crate) async fn ensure_builtin_skills_detailed(
    db: &SqliteDbState,
) -> Result<UpdateResultDto, String> {
    let outcome = ensure_builtin_skills_internal(db, true, true).await?;
    let refreshed = skill_store::get_skill_by_id(db, BUILTIN_AI_TOOLBOX_SKILL_ID)
        .await?
        .ok_or_else(|| format!("Skill not found: {}", BUILTIN_AI_TOOLBOX_SKILL_ID))?;
    Ok(UpdateResultDto {
        skill_id: refreshed.id,
        name: refreshed.name,
        content_hash: refreshed.content_hash,
        source_revision: refreshed.source_revision,
        updated_targets: outcome.updated_targets,
        content_changed: outcome.content_changed,
        targets: outcome.targets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::skills::central_repo::save_central_repo_path;

    fn create_test_db() -> (tempfile::TempDir, SqliteDbState) {
        let temp_dir = tempfile::tempdir().expect("create temp db dir");
        let db_path = temp_dir.path().join("ai-toolbox.db");
        let state = SqliteDbState::open(db_path).expect("open sqlite test db");
        (temp_dir, state)
    }

    async fn create_test_env() -> (tempfile::TempDir, SqliteDbState, PathBuf) {
        let (temp_dir, state) = create_test_db();
        let central_dir = temp_dir.path().join("skills");
        save_central_repo_path(&state, &central_dir)
            .await
            .expect("save central repo path");
        (temp_dir, state, central_dir)
    }

    fn user_skill(name: &str) -> Skill {
        Skill {
            id: format!("user:{}", name),
            name: name.to_string(),
            source_type: "local".to_string(),
            source_ref: Some(format!("/tmp/{}", name)),
            source_revision: None,
            central_path: name.to_string(),
            content_hash: None,
            created_at: 1,
            updated_at: 1,
            last_sync_at: None,
            status: "ok".to_string(),
            sort_index: 0,
            user_group: None,
            group_id: None,
            user_note: None,
            management_enabled: true,
            disabled_previous_tools: Vec::new(),
            tags: Vec::new(),
            enabled_tools: Vec::new(),
            sync_details: None,
        }
    }

    #[tokio::test]
    async fn first_install_writes_embedded_files_and_creates_record() {
        let (_temp, state, central_dir) = create_test_env().await;

        ensure_builtin_skills_internal(&state, false, false)
            .await
            .expect("ensure built-in skill");

        let skill = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("query built-in skill")
            .expect("built-in skill record");
        assert_eq!(skill.name, BUILTIN_AI_TOOLBOX_SKILL_NAME);
        assert_eq!(skill.source_type, BUILTIN_SOURCE_TYPE);
        assert_eq!(
            skill.source_revision.as_deref(),
            Some(BUILTIN_AI_TOOLBOX_VERSION)
        );
        assert_eq!(
            skill.content_hash.as_deref(),
            Some(builtin_content_hash().as_str())
        );
        assert!(skill.management_enabled);
        assert_eq!(skill.sort_index, -1);
        assert_eq!(skill.central_path, BUILTIN_AI_TOOLBOX_SKILL_NAME);

        let skill_dir = central_dir.join(BUILTIN_AI_TOOLBOX_SKILL_NAME);
        assert_eq!(
            fs::read_to_string(skill_dir.join("SKILL.md")).expect("read SKILL.md"),
            BUILTIN_SKILL_MD
        );
        assert_eq!(
            fs::read_to_string(skill_dir.join("references/plugins.md"))
                .expect("read plugins reference"),
            BUILTIN_PLUGINS_REFERENCE
        );
        assert_eq!(
            fs::read_to_string(skill_dir.join("references/control-cli.md"))
                .expect("read control CLI reference"),
            BUILTIN_CONTROL_CLI_REFERENCE
        );
        assert_eq!(
            fs::read_to_string(skill_dir.join("references/docker.md"))
                .expect("read docker reference"),
            BUILTIN_DOCKER_REFERENCE
        );

        let managed = skill_store::get_managed_skills(&state)
            .await
            .expect("list managed skills");
        assert_eq!(managed.len(), 1, "ensure must be idempotent");

        ensure_builtin_skills_internal(&state, false, false)
            .await
            .expect("ensure again");
        assert_eq!(
            skill_store::get_managed_skills(&state)
                .await
                .expect("list managed skills")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn upgrade_restores_files_and_never_resurrects_removed_shared_agents() {
        let (_temp, state, central_dir) = create_test_env().await;
        ensure_builtin_skills_internal(&state, false, false)
            .await
            .expect("initial ensure");

        let mut skill = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("query built-in skill")
            .expect("built-in skill record");
        skill.source_revision = Some("0.0.0".to_string());
        skill.content_hash = Some("stale-hash".to_string());
        skill.enabled_tools = vec!["claude_code".to_string()];
        skill_store::upsert_skill(&state, &skill)
            .await
            .expect("seed stale built-in record");
        assert_eq!(
            skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
                .await
                .expect("query seeded skill")
                .expect("seeded skill record")
                .enabled_tools,
            vec!["claude_code".to_string()],
            "seed must persist enabled_tools"
        );

        let skill_dir = central_dir.join(BUILTIN_AI_TOOLBOX_SKILL_NAME);
        fs::write(skill_dir.join("SKILL.md"), "tampered").expect("tamper SKILL.md");
        fs::write(skill_dir.join("references/stale.md"), "stale").expect("write stale reference");

        ensure_builtin_skills_internal(&state, false, false)
            .await
            .expect("upgrade built-in skill");

        let refreshed = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("query refreshed skill")
            .expect("refreshed skill record");
        assert_eq!(
            refreshed.source_revision.as_deref(),
            Some(BUILTIN_AI_TOOLBOX_VERSION)
        );
        assert_eq!(
            refreshed.content_hash.as_deref(),
            Some(builtin_content_hash().as_str())
        );
        assert_eq!(
            refreshed.enabled_tools,
            vec!["claude_code".to_string()],
            "ensure must not re-add a tool the user removed"
        );
        assert!(!refreshed
            .enabled_tools
            .contains(&"shared_agents".to_string()));
        assert_eq!(
            fs::read_to_string(skill_dir.join("SKILL.md")).expect("read restored SKILL.md"),
            BUILTIN_SKILL_MD
        );
        assert_eq!(
            fs::read_to_string(skill_dir.join("references/plugins.md"))
                .expect("read restored reference"),
            BUILTIN_PLUGINS_REFERENCE
        );
        assert_eq!(
            fs::read_to_string(skill_dir.join("references/control-cli.md"))
                .expect("read restored control CLI reference"),
            BUILTIN_CONTROL_CLI_REFERENCE
        );
        assert_eq!(
            fs::read_to_string(skill_dir.join("references/docker.md"))
                .expect("read restored docker reference"),
            BUILTIN_DOCKER_REFERENCE
        );
        assert!(
            !skill_dir.join("references/stale.md").exists(),
            "stale files must be cleaned up"
        );
    }

    #[tokio::test]
    async fn existing_user_skill_with_same_name_is_not_overwritten() {
        let (_temp, state, central_dir) = create_test_env().await;
        let existing = user_skill(BUILTIN_AI_TOOLBOX_SKILL_NAME);
        skill_store::upsert_skill(&state, &existing)
            .await
            .expect("seed user skill");

        ensure_builtin_skills_internal(&state, false, false)
            .await
            .expect("ensure with name conflict");

        assert!(
            skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
                .await
                .expect("query built-in skill")
                .is_none(),
            "built-in record must not be created over a user Skill"
        );
        assert!(
            !central_dir.join(BUILTIN_AI_TOOLBOX_SKILL_NAME).exists(),
            "conflicting central directory must not be written"
        );
        let user = skill_store::get_skill_by_id(&state, &existing.id)
            .await
            .expect("query user skill")
            .expect("user skill survives");
        assert_eq!(user.source_type, "local");
    }

    #[test]
    fn host_builtin_sync_is_skipped_when_headless_or_isolated() {
        assert!(!should_skip_host_builtin_sync(true, None));
        assert!(!should_skip_host_builtin_sync(true, Some("  ")));
        assert!(should_skip_host_builtin_sync(true, Some("/data")));
        assert!(should_skip_host_builtin_sync(false, None));
        assert!(should_skip_host_builtin_sync(false, Some("/data")));
    }

    #[test]
    fn docker_reference_is_embedded_and_hashed() {
        let files = embedded_files();
        assert_eq!(files.len(), 4);
        assert!(files.iter().any(|(relative_path, content)| {
            *relative_path == "references/docker.md" && *content == BUILTIN_DOCKER_REFERENCE
        }));
        assert!(BUILTIN_DOCKER_REFERENCE.contains("AI_TOOLBOX_CONTROL_API_MODE"));

        let hash_for = |entries: &[(&str, &str)]| {
            let mut hasher = Sha256::new();
            hasher.update(BUILTIN_AI_TOOLBOX_VERSION.as_bytes());
            for (relative_path, content) in entries {
                hasher.update(relative_path.as_bytes());
                hasher.update([0]);
                hasher.update(content.as_bytes());
                hasher.update([0]);
            }
            hex::encode(hasher.finalize())
        };

        assert_eq!(hash_for(&files), builtin_content_hash());
        let without_docker: Vec<(&str, &str)> = files
            .iter()
            .copied()
            .filter(|(relative_path, _)| *relative_path != "references/docker.md")
            .collect();
        assert_eq!(without_docker.len(), 3);
        assert_ne!(hash_for(&without_docker), builtin_content_hash());
    }

    #[cfg(not(feature = "desktop"))]
    #[tokio::test]
    async fn headless_ensure_keeps_builtin_skill_local_without_host_sync() {
        let (_temp, state, central_dir) = create_test_env().await;
        ensure_builtin_skills(&state)
            .await
            .expect("ensure built-in skill in headless mode");
        let skill = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("query built-in skill")
            .expect("built-in skill record");
        assert!(
            skill.enabled_tools.is_empty(),
            "headless ensure must not install the Universal host tool"
        );
        assert!(central_dir.join("ai-toolbox").join("SKILL.md").is_file());
    }

    #[test]
    fn builtin_guards_reject_delete_edit_disable_and_overwrite() {
        let mut builtin = user_skill(BUILTIN_AI_TOOLBOX_SKILL_NAME);
        builtin.id = BUILTIN_AI_TOOLBOX_SKILL_ID.to_string();
        builtin.source_type = BUILTIN_SOURCE_TYPE.to_string();

        assert!(is_builtin_skill(&builtin));
        assert!(guard_builtin_delete(&builtin).is_err());
        assert!(guard_builtin_metadata_edit(&builtin).is_err());
        assert!(guard_builtin_disable(&builtin).is_err());
        assert!(guard_builtin_overwrite(&builtin).is_err());

        let normal = user_skill("normal-skill");
        assert!(!is_builtin_skill(&normal));
        assert!(guard_builtin_delete(&normal).is_ok());
        assert!(guard_builtin_metadata_edit(&normal).is_ok());
        assert!(guard_builtin_disable(&normal).is_ok());
        assert!(guard_builtin_overwrite(&normal).is_ok());
    }

    async fn save_custom_builtin_test_tool(
        state: &SqliteDbState,
        key: &str,
        dir: &Path,
        force_copy: bool,
    ) {
        skill_store::save_custom_tool(
            state,
            &CustomTool {
                key: key.to_string(),
                display_name: key.to_string(),
                relative_skills_dir: dir.to_string_lossy().to_string(),
                relative_detect_dir: dir.to_string_lossy().to_string(),
                created_at: 0,
                force_copy,
                icon_url: None,
            },
        )
        .await
        .expect("save custom builtin test tool");
    }

    #[tokio::test]
    async fn detailed_resync_reports_stale_content_writes_back_failures_and_recovers() {
        let (temp_dir, state, central_dir) = create_test_env().await;
        ensure_builtin_skills_internal(&state, false, false)
            .await
            .expect("create built-in skill");

        let tool_a_root = temp_dir.path().join("builtin-a-skills");
        let tool_b_root = temp_dir.path().join("builtin-b-skills");
        save_custom_builtin_test_tool(&state, "builtin_a", &tool_a_root, true).await;
        save_custom_builtin_test_tool(&state, "builtin_b", &tool_b_root, true).await;

        let mut skill = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("query built-in skill")
            .expect("built-in skill record");
        skill.enabled_tools = vec!["builtin_a".to_string(), "builtin_b".to_string()];
        skill_store::upsert_skill(&state, &skill)
            .await
            .expect("bind built-in tools");

        // Block the second tool's skills root with a regular file so its copy
        // fails while the first tool succeeds.
        fs::write(&tool_b_root, "blocker").expect("create blocker file");

        // Tamper the embedded files so the pass considers them stale.
        let skill_dir = central_dir.join(BUILTIN_AI_TOOLBOX_SKILL_NAME);
        fs::write(skill_dir.join("SKILL.md"), "tampered").expect("tamper embedded file");

        let first = ensure_builtin_skills_internal(&state, false, true)
            .await
            .expect("first detailed resync");

        assert!(first.content_changed, "stale files must report content_changed");
        assert_eq!(first.updated_targets, vec!["builtin_a".to_string()]);
        let a_result = first
            .targets
            .iter()
            .find(|target| target.tool == "builtin_a")
            .expect("builtin_a result");
        assert_eq!(a_result.status, "ok");
        let b_result = first
            .targets
            .iter()
            .find(|target| target.tool == "builtin_b")
            .expect("builtin_b result");
        assert_eq!(b_result.status, "error");
        assert!(
            b_result
                .error
                .as_deref()
                .is_some_and(|error| !error.is_empty()),
            "failure must carry an error message"
        );
        assert!(tool_a_root
            .join(BUILTIN_AI_TOOLBOX_SKILL_NAME)
            .join("SKILL.md")
            .is_file());

        let b_record =
            skill_store::get_skill_target(&state, BUILTIN_AI_TOOLBOX_SKILL_ID, "builtin_b")
                .await
                .expect("load builtin_b target")
                .expect("builtin_b target recorded");
        assert_eq!(b_record.status, "error");
        assert!(b_record.error_message.is_some());
        let a_record =
            skill_store::get_skill_target(&state, BUILTIN_AI_TOOLBOX_SKILL_ID, "builtin_a")
                .await
                .expect("load builtin_a target")
                .expect("builtin_a target recorded");
        assert_eq!(a_record.status, "ok");
        assert!(a_record.error_message.is_none());

        // Backdate the healthy target so the recovery pass can prove it was
        // reported from `sync_details` without rewriting it.
        skill_store::upsert_skill_target(
            &state,
            BUILTIN_AI_TOOLBOX_SKILL_ID,
            &SkillTarget {
                synced_at: Some(1),
                ..a_record
            },
        )
        .await
        .expect("backdate healthy builtin_a target");

        // Repair the blocker and call again with matching central files: only
        // the errored target is retried and recovers, while the healthy target
        // stays untouched.
        fs::remove_file(&tool_b_root).expect("remove blocker file");
        fs::create_dir_all(&tool_b_root).expect("recreate builtin_b root");
        let second = ensure_builtin_skills_internal(&state, false, true)
            .await
            .expect("recovery resync");
        assert!(!second.content_changed);
        assert_eq!(
            second.updated_targets,
            vec!["builtin_b".to_string()],
            "only the errored target may be rewritten"
        );
        assert!(second.targets.iter().all(|target| target.status == "ok"));
        let a_reported = second
            .targets
            .iter()
            .find(|target| target.tool == "builtin_a")
            .expect("builtin_a reported from sync_details");
        assert_eq!(
            a_reported.synced_at,
            Some(1),
            "healthy target must be reported with its recorded sync_details"
        );
        let a_after = skill_store::get_skill_target(
            &state,
            BUILTIN_AI_TOOLBOX_SKILL_ID,
            "builtin_a",
        )
        .await
        .expect("reload builtin_a target")
        .expect("builtin_a target recorded");
        assert_eq!(
            a_after.synced_at,
            Some(1),
            "healthy target must not be rewritten"
        );
        assert!(tool_b_root
            .join(BUILTIN_AI_TOOLBOX_SKILL_NAME)
            .join("SKILL.md")
            .is_file());
        let recovered =
            skill_store::get_skill_target(&state, BUILTIN_AI_TOOLBOX_SKILL_ID, "builtin_b")
                .await
                .expect("reload builtin_b target")
                .expect("builtin_b target recorded");
        assert_eq!(recovered.status, "ok");
        assert!(recovered.error_message.is_none());

        // A third pass with healthy targets and matching files does no work.
        let third = ensure_builtin_skills_internal(&state, false, true)
            .await
            .expect("steady-state resync");
        assert!(!third.content_changed);
        assert!(third.updated_targets.is_empty());
        assert_eq!(third.targets.len(), 2);
        assert!(third.targets.iter().all(|target| target.status == "ok"));
    }

    #[tokio::test]
    async fn detailed_resync_records_uninstalled_builtin_tool_as_skipped() {
        use super::super::tool_adapters::{
            default_tool_adapters, is_tool_installed_with_state_async, RuntimeToolAdapter,
        };

        let (_temp_dir, state, central_dir) = create_test_env().await;
        ensure_builtin_skills_internal(&state, false, false)
            .await
            .expect("create built-in skill");

        let mut uninstalled_tool = None;
        for adapter in default_tool_adapters() {
            let runtime_adapter = RuntimeToolAdapter::from(&adapter);
            let installed =
                is_tool_installed_with_state_async(&state, &runtime_adapter)
                    .await
                    .unwrap_or(false);
            if !installed {
                uninstalled_tool = Some(adapter.key.to_string());
                break;
            }
        }
        let tool = uninstalled_tool.expect("at least one built-in tool should be uninstalled");

        let mut skill = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("query built-in skill")
            .expect("built-in skill record");
        skill.enabled_tools = vec![tool.clone()];
        skill_store::upsert_skill(&state, &skill)
            .await
            .expect("bind uninstalled built-in tool");

        let skill_dir = central_dir.join(BUILTIN_AI_TOOLBOX_SKILL_NAME);
        fs::write(skill_dir.join("SKILL.md"), "tampered").expect("tamper embedded file");

        let outcome = ensure_builtin_skills_internal(&state, false, true)
            .await
            .expect("detailed resync with uninstalled tool");
        assert!(outcome.content_changed);
        assert!(
            outcome.updated_targets.is_empty(),
            "an uninstalled tool must not be counted as updated"
        );
        let result = outcome
            .targets
            .iter()
            .find(|target| target.tool == tool)
            .expect("uninstalled tool target result");
        assert_eq!(result.status, "skipped");
        assert_eq!(
            result.error.as_deref(),
            Some("tool is not installed"),
            "skipped targets must report the user-facing reason, not the internal sentinel"
        );

        assert!(
            skill_store::get_skill_target(&state, BUILTIN_AI_TOOLBOX_SKILL_ID, &tool)
                .await
                .expect("load skipped target")
                .is_none(),
            "skipped target must not be written to sync_details"
        );
        let stored = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("reload built-in skill")
            .expect("built-in skill record");
        assert!(
            get_sync_detail(&stored.sync_details, &tool).is_none(),
            "skipped target must leave sync_details unchanged"
        );
        assert_eq!(stored.enabled_tools, vec![tool.clone()]);

        // `skipped` is not persisted, so a second pass without stale files
        // does not resync anything and has no target rows to report.
        let next = ensure_builtin_skills_internal(&state, false, true)
            .await
            .expect("steady-state resync");
        assert!(!next.content_changed);
        assert!(next.updated_targets.is_empty());
        assert!(next.targets.is_empty());
    }

    #[cfg(test)]
    struct DefaultBuiltinToolOverrideGuard;

    #[cfg(test)]
    impl DefaultBuiltinToolOverrideGuard {
        fn set(tool_key: &'static str) -> Self {
            TEST_DEFAULT_BUILTIN_TOOL_OVERRIDE.with(|slot| {
                *slot.borrow_mut() = Some(tool_key);
            });
            Self
        }
    }

    #[cfg(test)]
    impl Drop for DefaultBuiltinToolOverrideGuard {
        fn drop(&mut self) {
            TEST_DEFAULT_BUILTIN_TOOL_OVERRIDE.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }

    #[tokio::test]
    async fn install_default_builtin_tool_keeps_db_unsynced_on_external_target() {
        let (temp_dir, state, central_dir) = create_test_env().await;
        ensure_builtin_skills_internal(&state, false, false)
            .await
            .expect("create built-in skill");

        let tool_key = "external_builtin_target_tool";
        let tool_root = temp_dir.path().join("external-tool-skills");
        fs::create_dir_all(&tool_root).expect("create isolated tool root");
        save_custom_builtin_test_tool(&state, tool_key, &tool_root, true).await;

        let external_target = tool_root.join(BUILTIN_AI_TOOLBOX_SKILL_NAME);
        fs::create_dir_all(&external_target).expect("create external same-name directory");
        fs::write(external_target.join("SKILL.md"), "user-owned content")
            .expect("seed external target");

        let skill = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("query built-in skill")
            .expect("built-in skill record");
        let skill_dir = central_dir.join(BUILTIN_AI_TOOLBOX_SKILL_NAME);

        let _guard = DefaultBuiltinToolOverrideGuard::set(tool_key);
        let error = install_default_builtin_tool(&state, &skill, &skill_dir)
            .await
            .expect_err("external same-name directory must not be overwritten");
        assert!(
            error.starts_with("TARGET_EXISTS|"),
            "unexpected error: {error}"
        );

        let persisted = skill_store::get_skill_by_id(&state, BUILTIN_AI_TOOLBOX_SKILL_ID)
            .await
            .expect("reload built-in skill")
            .expect("built-in skill record");
        assert!(
            persisted.enabled_tools.is_empty(),
            "failed default install must not enable the tool"
        );
        assert!(
            parse_sync_details(&persisted).is_empty(),
            "failed default install must not write sync_details"
        );
        assert_eq!(
            fs::read_to_string(external_target.join("SKILL.md"))
                .expect("read external target"),
            "user-owned content",
            "external target content must stay untouched"
        );
    }
}
