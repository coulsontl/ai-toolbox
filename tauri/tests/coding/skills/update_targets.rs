//! End-to-end coverage for single-Skill update target sync (issue #498).
//!
//! These exercise `update_managed_skill_from_source` against a mock Tauri app,
//! temporary central repo and custom tools backed by isolated directories, so
//! the host's real tool directories are never touched. They cover:
//! - copy targets being re-copied on content change while healthy link targets
//!   stay untouched;
//! - one failing copy target not blocking later targets, writing an error to
//!   `sync_details`, and recovering on the next update after the blocker is
//!   fixed even when central content is unchanged;
//! - unchanged content with healthy targets reporting no work;
//! - uninstalled built-in tool targets reported as `skipped`;
//! - disabled Skills refreshing central content only.

use std::path::{Path, PathBuf};

use ai_toolbox_lib::coding::skills::central_repo::save_central_repo_path;
use ai_toolbox_lib::coding::skills::installer::{
    install_local_skill, update_managed_skill_from_source,
};
use ai_toolbox_lib::coding::skills::path_executor::sync_skill_to_target;
use ai_toolbox_lib::coding::skills::skill_store;
use ai_toolbox_lib::coding::skills::tool_adapters::{
    adapter_by_key, is_tool_installed_with_state_async, RuntimeToolAdapter,
};
use ai_toolbox_lib::coding::skills::types::{CustomTool, SkillTarget, SyncMode};
use ai_toolbox_lib::db::SqliteDbState;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::Manager;

fn create_app() -> tauri::App<MockRuntime> {
    mock_builder()
        .manage(SqliteDbState::in_memory_for_test().expect("create test database"))
        .build(mock_context(noop_assets()))
        .expect("build mock app")
}

fn write_skill(dir: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(dir).expect("create skill dir");
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n\n{body}\n"),
    )
    .expect("write SKILL.md");
}

async fn add_custom_tool(
    state: &SqliteDbState,
    key: &str,
    skills_dir: &Path,
    force_copy: bool,
) {
    skill_store::save_custom_tool(
        state,
        &CustomTool {
            key: key.to_string(),
            display_name: key.to_string(),
            relative_skills_dir: skills_dir.to_string_lossy().to_string(),
            relative_detect_dir: skills_dir.to_string_lossy().to_string(),
            created_at: 0,
            force_copy,
            icon_url: None,
        },
    )
    .await
    .expect("save custom tool");
}

async fn point_central_repo_at(state: &SqliteDbState, dir: &Path) {
    save_central_repo_path(state, dir)
        .await
        .expect("save central repo path");
}

async fn seed_target(
    state: &SqliteDbState,
    skill_id: &str,
    tool: &str,
    target_path: &Path,
    mode: &str,
    synced_at: i64,
) {
    skill_store::upsert_skill_target(
        state,
        skill_id,
        &SkillTarget {
            tool: tool.to_string(),
            target_path: target_path.to_string_lossy().to_string(),
            mode: mode.to_string(),
            status: "ok".to_string(),
            synced_at: Some(synced_at),
            error_message: None,
        },
    )
    .await
    .expect("seed skill target");
}

/// Removes the backups written to the real app data dir by
/// `backup_central_before_replace` during an update (the data dir is a
/// process-global OnceLock, so tests clean up their own skill's entries rather
/// than overriding the environment).
struct BackupCleanup {
    skill_id: String,
    root_existed: bool,
}

impl BackupCleanup {
    fn new(skill_id: &str) -> Self {
        let root = backups_root();
        Self {
            skill_id: skill_id.to_string(),
            root_existed: root.exists(),
        }
    }
}

fn backups_root() -> PathBuf {
    ai_toolbox_lib::app_paths::resolved_data_dir().join("skills-backup")
}

impl Drop for BackupCleanup {
    fn drop(&mut self) {
        let root = backups_root();
        let prefix = format!("{}-", self.skill_id);
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let matches_skill = entry
                    .file_name()
                    .to_str()
                    .map(|name| name.starts_with(&prefix))
                    .unwrap_or(false);
                if !matches_skill {
                    continue;
                }
                let path = entry.path();
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        if !self.root_existed {
            let _ = std::fs::remove_dir(&root);
        }
    }
}

fn read_skill_body(target_dir: &Path) -> String {
    std::fs::read_to_string(target_dir.join("SKILL.md")).expect("read target SKILL.md")
}

#[tokio::test]
async fn local_update_recopies_copy_target_and_keeps_healthy_link_ok() {
    let temp = tempfile::tempdir().expect("temp dir");
    let central = temp.path().join("central");
    let source_dir = temp.path().join("source").join("demo");
    write_skill(&source_dir, "demo", "body v1");

    let app = create_app();
    let state = app.state::<SqliteDbState>();
    point_central_repo_at(state.inner(), &central).await;
    let installed = install_local_skill(app.handle(), state.inner(), &source_dir, false, None)
        .await
        .expect("install local skill");
    let _cleanup = BackupCleanup::new(&installed.skill_id);

    let copy_root = temp.path().join("copy-tool-skills");
    let link_root = temp.path().join("link-tool-skills");
    add_custom_tool(state.inner(), "copy_tool", &copy_root, true).await;
    add_custom_tool(state.inner(), "link_tool", &link_root, false).await;

    let central_path = central.join("demo");
    let copy_target = copy_root.join("demo");
    let link_target = link_root.join("demo");

    let copy_outcome =
        sync_skill_to_target("copy_tool", &central_path, &copy_target, false, true)
            .expect("seed copy target");
    assert_eq!(copy_outcome.mode_used.as_str(), "copy");
    let link_outcome =
        sync_skill_to_target("link_tool", &central_path, &link_target, false, false)
            .expect("seed link target");
    assert!(
        matches!(link_outcome.mode_used, SyncMode::Symlink | SyncMode::Junction),
        "healthy link target must be a symlink or junction, got {:?}",
        link_outcome.mode_used
    );

    seed_target(
        state.inner(),
        &installed.skill_id,
        "copy_tool",
        &copy_target,
        "copy",
        7,
    )
    .await;
    seed_target(
        state.inner(),
        &installed.skill_id,
        "link_tool",
        &link_target,
        link_outcome.mode_used.as_str(),
        11,
    )
    .await;

    write_skill(&source_dir, "demo", "body v2");
    let result = update_managed_skill_from_source(app.handle(), state.inner(), &installed.skill_id)
        .await
        .expect("update skill");

    assert!(result.content_changed, "content must be reported as changed");
    assert_eq!(result.updated_targets, vec!["copy_tool".to_string()]);

    let copy_result = result
        .targets
        .iter()
        .find(|target| target.tool == "copy_tool")
        .expect("copy_tool result");
    assert_eq!(copy_result.status, "ok");
    assert_eq!(copy_result.mode, "copy");
    assert!(copy_result.error.is_none());

    let link_result = result
        .targets
        .iter()
        .find(|target| target.tool == "link_tool")
        .expect("link_tool result");
    assert_eq!(link_result.status, "ok");
    assert_eq!(link_result.mode, link_outcome.mode_used.as_str());
    assert_eq!(link_result.synced_at, Some(11), "healthy link must stay untouched");
    assert!(link_result.error.is_none());

    assert!(
        read_skill_body(&copy_target).contains("body v2"),
        "copy target must be re-copied with the new content"
    );
    assert!(
        read_skill_body(&link_target).contains("body v2"),
        "link target must expose the swapped central content"
    );

    let copy_record = skill_store::get_skill_target(state.inner(), &installed.skill_id, "copy_tool")
        .await
        .expect("load copy target")
        .expect("copy target exists");
    assert_eq!(copy_record.status, "ok");
    assert_ne!(copy_record.synced_at, Some(7), "copy target must be rewritten");
    let link_record = skill_store::get_skill_target(state.inner(), &installed.skill_id, "link_tool")
        .await
        .expect("load link target")
        .expect("link target exists");
    assert_eq!(link_record.status, "ok");
    assert_eq!(link_record.synced_at, Some(11));
}

#[tokio::test]
async fn unchanged_content_and_healthy_targets_report_no_changes() {
    let temp = tempfile::tempdir().expect("temp dir");
    let central = temp.path().join("central");
    let source_dir = temp.path().join("source").join("demo");
    write_skill(&source_dir, "demo", "body v1");

    let app = create_app();
    let state = app.state::<SqliteDbState>();
    point_central_repo_at(state.inner(), &central).await;
    let installed = install_local_skill(app.handle(), state.inner(), &source_dir, false, None)
        .await
        .expect("install local skill");
    let _cleanup = BackupCleanup::new(&installed.skill_id);

    let copy_root = temp.path().join("copy-tool-skills");
    add_custom_tool(state.inner(), "copy_tool", &copy_root, true).await;
    let central_path = central.join("demo");
    let copy_target = copy_root.join("demo");
    sync_skill_to_target("copy_tool", &central_path, &copy_target, false, true)
        .expect("seed copy target");
    seed_target(
        state.inner(),
        &installed.skill_id,
        "copy_tool",
        &copy_target,
        "copy",
        7,
    )
    .await;

    let result = update_managed_skill_from_source(app.handle(), state.inner(), &installed.skill_id)
        .await
        .expect("update skill");

    assert!(!result.content_changed, "unchanged content must report false");
    assert!(
        result.updated_targets.is_empty(),
        "healthy target must not be rewritten: {:?}",
        result.updated_targets
    );
    assert_eq!(result.targets.len(), 1);
    assert_eq!(result.targets[0].tool, "copy_tool");
    assert_eq!(result.targets[0].status, "ok");
    assert_eq!(result.targets[0].synced_at, Some(7));

    let record = skill_store::get_skill_target(state.inner(), &installed.skill_id, "copy_tool")
        .await
        .expect("load target")
        .expect("target exists");
    assert_eq!(record.synced_at, Some(7));
    assert_eq!(record.status, "ok");
}

#[tokio::test]
async fn single_copy_target_failure_does_not_block_later_targets_and_retries_after_fix() {
    let temp = tempfile::tempdir().expect("temp dir");
    let central = temp.path().join("central");
    let source_dir = temp.path().join("source").join("demo");
    write_skill(&source_dir, "demo", "body v1");

    let app = create_app();
    let state = app.state::<SqliteDbState>();
    point_central_repo_at(state.inner(), &central).await;
    let installed = install_local_skill(app.handle(), state.inner(), &source_dir, false, None)
        .await
        .expect("install local skill");
    let _cleanup = BackupCleanup::new(&installed.skill_id);

    let fail_root = temp.path().join("a-fail-skills");
    let ok_root = temp.path().join("z-ok-skills");
    add_custom_tool(state.inner(), "a_fail", &fail_root, true).await;
    add_custom_tool(state.inner(), "z_ok", &ok_root, true).await;

    let fail_target = fail_root.join("demo");
    let ok_target = ok_root.join("demo");
    seed_target(
        state.inner(),
        &installed.skill_id,
        "a_fail",
        &fail_target,
        "copy",
        3,
    )
    .await;
    seed_target(
        state.inner(),
        &installed.skill_id,
        "z_ok",
        &ok_target,
        "copy",
        5,
    )
    .await;

    // Make the first tool's skills root a regular file so creating the copy
    // target under it fails, while the second tool stays writable.
    std::fs::write(&fail_root, "blocker").expect("create blocker file");
    write_skill(&source_dir, "demo", "body v2");

    let first = update_managed_skill_from_source(app.handle(), state.inner(), &installed.skill_id)
        .await
        .expect("update must not return Err for a target failure");

    assert!(first.content_changed);
    assert_eq!(
        first.updated_targets,
        vec!["z_ok".to_string()],
        "later target must still be synced after an earlier failure"
    );

    let fail_result = first
        .targets
        .iter()
        .find(|target| target.tool == "a_fail")
        .expect("a_fail result");
    assert_eq!(fail_result.status, "error");
    assert_eq!(fail_result.mode, "copy");
    assert_eq!(
        fail_result.target_path,
        fail_target.to_string_lossy().to_string()
    );
    assert_eq!(fail_result.synced_at, Some(3));
    assert!(
        fail_result.error.as_deref().is_some_and(|error| !error.is_empty()),
        "failure must carry an error message"
    );

    let ok_result = first
        .targets
        .iter()
        .find(|target| target.tool == "z_ok")
        .expect("z_ok result");
    assert_eq!(ok_result.status, "ok");
    assert!(ok_result.error.is_none());
    assert!(read_skill_body(&ok_target).contains("body v2"));

    let fail_record = skill_store::get_skill_target(state.inner(), &installed.skill_id, "a_fail")
        .await
        .expect("load failed target")
        .expect("failed target recorded");
    assert_eq!(fail_record.status, "error");
    assert_eq!(
        fail_record.target_path,
        fail_target.to_string_lossy().to_string(),
        "failed target must preserve its stored path"
    );
    assert_eq!(fail_record.mode, "copy");
    assert_eq!(fail_record.synced_at, Some(3));
    assert!(fail_record
        .error_message
        .as_deref()
        .is_some_and(|error| !error.is_empty()));

    // Fix the blocker and update again without changing the source content:
    // the unchanged path must still retry the failed target and recover it.
    std::fs::remove_file(&fail_root).expect("remove blocker file");
    std::fs::create_dir_all(&fail_root).expect("restore skills root");

    let second = update_managed_skill_from_source(app.handle(), state.inner(), &installed.skill_id)
        .await
        .expect("retry update");

    assert!(
        !second.content_changed,
        "central content did not change on the retry"
    );
    assert_eq!(
        second.updated_targets,
        vec!["a_fail".to_string()],
        "only the previously failed target may be rewritten"
    );

    let recovered = second
        .targets
        .iter()
        .find(|target| target.tool == "a_fail")
        .expect("a_fail result");
    assert_eq!(recovered.status, "ok");
    assert!(recovered.error.is_none());
    assert!(
        read_skill_body(&fail_target).contains("body v2"),
        "retried target must receive the current central content"
    );

    let untouched = second
        .targets
        .iter()
        .find(|target| target.tool == "z_ok")
        .expect("z_ok result");
    assert_eq!(untouched.status, "ok");
    assert_eq!(untouched.synced_at, ok_result.synced_at);

    let recovered_record =
        skill_store::get_skill_target(state.inner(), &installed.skill_id, "a_fail")
            .await
            .expect("reload failed target")
            .expect("record exists");
    assert_eq!(recovered_record.status, "ok");
    assert!(
        recovered_record.error_message.is_none(),
        "recovery must clear the stored error"
    );
}

#[tokio::test]
async fn uninstalled_tool_target_is_reported_skipped() {
    let temp = tempfile::tempdir().expect("temp dir");
    let central = temp.path().join("central");
    let source_dir = temp.path().join("source").join("demo");
    write_skill(&source_dir, "demo", "body v1");

    let app = create_app();
    let state = app.state::<SqliteDbState>();
    point_central_repo_at(state.inner(), &central).await;
    let installed = install_local_skill(app.handle(), state.inner(), &source_dir, false, None)
        .await
        .expect("install local skill");
    let _cleanup = BackupCleanup::new(&installed.skill_id);

    let candidates = [
        "trae_cn",
        "qclaw",
        "easyclaw",
        "autoclaw",
        "kilo_code",
        "roo_code",
        "goose",
        "droid",
        "qoder_work",
        "hermes",
        "zcode",
        "trae",
        "windsurf",
        "pi",
        "openclaw",
        "codebuddy",
        "workbuddy",
    ];
    let mut uninstalled_tool = None;
    for key in candidates {
        let Some(adapter) = adapter_by_key(key) else {
            continue;
        };
        let runtime_adapter = RuntimeToolAdapter::from(&adapter);
        let installed_now = is_tool_installed_with_state_async(state.inner(), &runtime_adapter)
            .await
            .unwrap_or(false);
        if !installed_now {
            uninstalled_tool = Some(key);
            break;
        }
    }
    let tool = uninstalled_tool.expect("at least one built-in tool should be uninstalled in tests");

    let stored_path = temp.path().join("uninstalled-tool-skills").join("demo");
    seed_target(
        state.inner(),
        &installed.skill_id,
        tool,
        &stored_path,
        "symlink",
        5,
    )
    .await;

    write_skill(&source_dir, "demo", "body v2");
    let result = update_managed_skill_from_source(app.handle(), state.inner(), &installed.skill_id)
        .await
        .expect("update skill");

    assert!(result.content_changed);
    assert!(
        result.updated_targets.is_empty(),
        "an uninstalled tool must not be counted as updated"
    );
    assert_eq!(result.targets.len(), 1);
    let skipped = &result.targets[0];
    assert_eq!(skipped.tool, tool);
    assert_eq!(skipped.status, "skipped");
    assert_eq!(skipped.error.as_deref(), Some("tool is not installed"));
    assert_eq!(
        skipped.target_path,
        stored_path.to_string_lossy().to_string()
    );
    assert_eq!(skipped.synced_at, Some(5));

    let record = skill_store::get_skill_target(state.inner(), &installed.skill_id, tool)
        .await
        .expect("load target")
        .expect("target exists");
    assert_eq!(record.status, "ok", "skipped target must not modify sync_details");
    assert_eq!(record.synced_at, Some(5));
    assert!(record.error_message.is_none());
}

#[tokio::test]
async fn disabled_skill_update_refreshes_central_only_and_preserves_revision() {
    let temp = tempfile::tempdir().expect("temp dir");
    let central = temp.path().join("central");
    let source_dir = temp.path().join("source").join("demo");
    write_skill(&source_dir, "demo", "body v1");

    let app = create_app();
    let state = app.state::<SqliteDbState>();
    point_central_repo_at(state.inner(), &central).await;
    let installed = install_local_skill(app.handle(), state.inner(), &source_dir, false, None)
        .await
        .expect("install local skill");
    let _cleanup = BackupCleanup::new(&installed.skill_id);

    let copy_root = temp.path().join("copy-tool-skills");
    add_custom_tool(state.inner(), "copy_tool", &copy_root, true).await;
    let central_path = central.join("demo");
    let copy_target = copy_root.join("demo");
    sync_skill_to_target("copy_tool", &central_path, &copy_target, false, true)
        .expect("seed copy target");
    seed_target(
        state.inner(),
        &installed.skill_id,
        "copy_tool",
        &copy_target,
        "copy",
        9,
    )
    .await;

    let previous_tools =
        skill_store::set_skill_management_enabled(state.inner(), &installed.skill_id, false)
            .await
            .expect("disable skill management");
    assert_eq!(previous_tools, vec!["copy_tool".to_string()]);

    let mut disabled_skill = skill_store::get_skill_by_id(state.inner(), &installed.skill_id)
        .await
        .expect("load disabled skill")
        .expect("skill exists");
    assert!(!disabled_skill.management_enabled);
    disabled_skill.source_revision = Some("rev-old".to_string());
    skill_store::upsert_skill(state.inner(), &disabled_skill)
        .await
        .expect("persist revision");

    write_skill(&source_dir, "demo", "body v2");
    let result = update_managed_skill_from_source(app.handle(), state.inner(), &installed.skill_id)
        .await
        .expect("update disabled skill");

    assert!(result.content_changed);
    assert!(
        result.updated_targets.is_empty(),
        "disabled Skill must not sync tools: {:?}",
        result.updated_targets
    );
    assert!(result.targets.is_empty(), "disabled Skill reports no targets");
    assert_eq!(
        result.source_revision.as_deref(),
        Some("rev-old"),
        "local updates preserve the existing source revision"
    );

    assert!(
        read_skill_body(&central_path).contains("body v2"),
        "central content must be refreshed"
    );
    assert!(
        read_skill_body(&copy_target).contains("body v1"),
        "existing tool copy must stay untouched when management is disabled"
    );

    let updated_skill = skill_store::get_skill_by_id(state.inner(), &installed.skill_id)
        .await
        .expect("reload skill")
        .expect("skill exists");
    assert!(!updated_skill.management_enabled);
    assert_eq!(updated_skill.source_revision.as_deref(), Some("rev-old"));
    assert!(updated_skill.enabled_tools.is_empty());
}
