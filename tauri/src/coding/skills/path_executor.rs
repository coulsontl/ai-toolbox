use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::content_hash::hash_dir;
use super::sync_engine::{
    ensure_source_dir, ensure_source_target_not_overlapping, sync_dir_for_tool_with_overwrite,
    validate_sync_target_preflight,
};
use super::types::{SyncMode, SyncOutcome};
use crate::coding::runtime_location;
use crate::coding::wsl;

/// Marker written into managed copy targets by the remote/WSL sync paths.
/// Local copy targets are recognized by matching the central skill content.
const MANAGED_COPY_MARKER: &str = ".ai-toolbox-skill-source";

fn parse_wsl_target_path(target: &Path) -> Option<runtime_location::WslLocationInfo> {
    target
        .to_str()
        .and_then(runtime_location::parse_wsl_unc_path)
}

pub fn sync_skill_to_target(
    tool_key: &str,
    source: &Path,
    target: &Path,
    overwrite: bool,
    force_copy: bool,
) -> Result<SyncOutcome> {
    ensure_source_dir(source)?;

    if let Some(wsl_target) = parse_wsl_target_path(target) {
        let source_path = source.to_string_lossy().to_string();
        let unc_target_path =
            runtime_location::build_windows_unc_path(&wsl_target.distro, &wsl_target.linux_path);

        if !overwrite && wsl::wsl_path_exists(&wsl_target.distro, &wsl_target.linux_path) {
            anyhow::bail!("target already exists: {:?}", target);
        }

        if overwrite {
            wsl::remove_wsl_path(&wsl_target.distro, &wsl_target.linux_path)
                .map_err(anyhow::Error::msg)
                .with_context(|| format!("remove existing WSL target {:?}", target))?;
        }

        wsl::sync_directory(&source_path, &wsl_target.linux_path, &wsl_target.distro)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("sync directory {:?} -> {:?}", source, target))?;

        return Ok(SyncOutcome {
            mode_used: SyncMode::Copy,
            target_path: unc_target_path,
            replaced: overwrite,
        });
    }

    sync_dir_for_tool_with_overwrite(tool_key, source, target, overwrite, force_copy)
}

pub fn remove_skill_target(target_path: &str) -> Result<()> {
    if let Some(wsl_target) = runtime_location::parse_wsl_unc_path(target_path) {
        return wsl::remove_wsl_path(&wsl_target.distro, &wsl_target.linux_path)
            .map_err(anyhow::Error::msg);
    }

    super::sync_engine::remove_path(target_path).map_err(anyhow::Error::msg)
}

pub fn remove_skill_target_checked(source: &Path, target_path: &str) -> Result<()> {
    if runtime_location::parse_wsl_unc_path(target_path).is_none() {
        let target = PathBuf::from(target_path);
        if target == source || target.starts_with(source) || source.starts_with(&target) {
            anyhow::bail!(
                "source and target paths overlap: source={:?}, target={:?}",
                source,
                target
            );
        }
        if !is_direct_link_target(&target) {
            if let Err(err) = ensure_source_target_not_overlapping(source, &target) {
                if source.exists() {
                    return Err(err);
                }
            }
        }

        match local_target_ownership(source, &target)? {
            LocalTargetOwnership::Missing => return Ok(()),
            LocalTargetOwnership::Managed => {}
            LocalTargetOwnership::Foreign => {
                // Never delete a same-named directory that belongs to the user
                // or links somewhere else: only targets we synced may be removed.
                log::warn!(
                    "Preserved unmanaged skill target '{}' because it does not point to or match central skill '{}'",
                    target.display(),
                    source.display()
                );
                return Ok(());
            }
        }
    }

    remove_skill_target(target_path)
}

enum LocalTargetOwnership {
    Missing,
    Managed,
    Foreign,
}

/// Decide whether a local tool target belongs to the managed skill at `source`.
///
/// - A symlink/junction is owned only when it resolves to the central skill.
/// - A copied directory is owned when it carries a matching
///   `.ai-toolbox-skill-source` marker or its content matches the central skill.
/// - Anything else (for example a user's own same-named skill) is foreign and
///   must be preserved.
fn local_target_ownership(source: &Path, target: &Path) -> Result<LocalTargetOwnership> {
    let metadata = match std::fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LocalTargetOwnership::Missing);
        }
        Err(err) => return Err(err).with_context(|| format!("stat {:?}", target)),
    };

    if is_direct_link_target(target) {
        return Ok(if link_points_to_source(target, source) {
            LocalTargetOwnership::Managed
        } else {
            LocalTargetOwnership::Foreign
        });
    }

    if !metadata.is_dir() {
        return Ok(LocalTargetOwnership::Foreign);
    }
    if has_managed_copy_marker(target, source) {
        return Ok(LocalTargetOwnership::Managed);
    }
    if !source.is_dir() {
        // The central source is gone, so there is no content to compare with.
        // Keep the historical behavior of cleaning up the recorded target.
        return Ok(LocalTargetOwnership::Managed);
    }
    if directory_contents_match(source, target) {
        Ok(LocalTargetOwnership::Managed)
    } else {
        Ok(LocalTargetOwnership::Foreign)
    }
}

fn link_points_to_source(target: &Path, source: &Path) -> bool {
    if let (Ok(target_real), Ok(source_real)) =
        (std::fs::canonicalize(target), std::fs::canonicalize(source))
    {
        if target_real == source_real {
            return true;
        }
    }
    let Ok(link_target) = std::fs::read_link(target) else {
        return false;
    };
    if link_target == source {
        return true;
    }
    // Junctions created by the `junction` crate may read back with a `\\?\`
    // verbatim prefix; compare normalized forms as well.
    paths_equal_ignoring_verbatim_prefix(&link_target, source)
}

fn has_managed_copy_marker(target: &Path, source: &Path) -> bool {
    let marker = target.join(MANAGED_COPY_MARKER);
    if std::fs::symlink_metadata(&marker)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return false;
    }
    let Ok(recorded_source) = std::fs::read_to_string(&marker) else {
        return false;
    };
    let recorded_source = recorded_source.trim();
    if recorded_source.is_empty() {
        return false;
    }
    let recorded = Path::new(recorded_source);
    if recorded == source || paths_equal_ignoring_verbatim_prefix(recorded, source) {
        return true;
    }
    if let (Ok(recorded_real), Ok(source_real)) = (
        std::fs::canonicalize(recorded),
        std::fs::canonicalize(source),
    ) {
        return recorded_real == source_real;
    }
    false
}

fn directory_contents_match(source: &Path, target: &Path) -> bool {
    match (hash_dir(source), hash_dir(target)) {
        (Ok(source_hash), Ok(target_hash)) => source_hash == target_hash,
        _ => false,
    }
}

fn paths_equal_ignoring_verbatim_prefix(left: &Path, right: &Path) -> bool {
    let strip = |path: &Path| {
        let text = path.to_string_lossy();
        text.strip_prefix(r"\\?\")
            .map(str::to_string)
            .unwrap_or_else(|| text.to_string())
    };
    let left = strip(left);
    let right = strip(right);
    if cfg!(windows) {
        left.eq_ignore_ascii_case(&right)
    } else {
        left == right
    }
}

fn is_direct_link_target(target: &Path) -> bool {
    if std::fs::symlink_metadata(target)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return true;
    }

    #[cfg(windows)]
    {
        junction::exists(target).unwrap_or(false)
    }

    #[cfg(not(windows))]
    {
        false
    }
}

pub fn sync_copy_target_path(source: &Path, target_path: &str) -> Result<SyncOutcome> {
    let target = PathBuf::from(target_path);
    sync_skill_to_target("copy", source, &target, true, true)
}

pub fn validate_skill_sync_target(source: &Path, target: &Path, force_copy: bool) -> Result<()> {
    if parse_wsl_target_path(target).is_some() {
        ensure_source_dir(source)?;
        return Ok(());
    }

    validate_sync_target_preflight(source, target, force_copy)
}

pub fn target_path_changed(previous_target_path: &str, next_target: &Path) -> bool {
    let next_target_path = next_target.to_string_lossy();
    previous_target_path.trim().to_ascii_lowercase() != next_target_path.trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn checked_remove_deletes_direct_symlink_without_touching_source() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        std::fs::create_dir(&source).expect("create source");
        std::fs::write(source.join("SKILL.md"), "---\nname: valid\n---\n")
            .expect("write source file");
        std::os::unix::fs::symlink(&source, &target).expect("create target symlink");

        remove_skill_target_checked(&source, &target.to_string_lossy())
            .expect("remove direct link");

        assert!(source.exists());
        assert!(source.join("SKILL.md").exists());
        assert!(std::fs::symlink_metadata(&target).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn checked_remove_rejects_parent_symlink_resolving_to_source() {
        let temp = tempfile::tempdir().expect("temp dir");
        let central = temp.path().join("central");
        let runtime_skills = temp.path().join("runtime-skills");
        let source = central.join("drools-rule-dev");
        let target = runtime_skills.join("drools-rule-dev");

        std::fs::create_dir_all(&source).expect("create source");
        std::fs::write(source.join("SKILL.md"), "---\nname: drools-rule-dev\n---\n")
            .expect("write source file");
        std::os::unix::fs::symlink(&central, &runtime_skills)
            .expect("link runtime skills to central repo");

        let result = remove_skill_target_checked(&source, &target.to_string_lossy());

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("same path"));
        assert!(source.exists());
        assert_eq!(
            std::fs::read_to_string(source.join("SKILL.md")).expect("source survives"),
            "---\nname: drools-rule-dev\n---\n"
        );
    }

    #[test]
    fn checked_remove_allows_cleanup_when_source_is_missing() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("missing-source");
        let target = temp.path().join("target-copy");
        std::fs::create_dir(&target).expect("create target");
        std::fs::write(target.join("SKILL.md"), "---\nname: stale\n---\n")
            .expect("write target file");

        remove_skill_target_checked(&source, &target.to_string_lossy())
            .expect("remove stale target without source");

        assert!(!target.exists());
    }

    fn write_skill(dir: &Path, content: &str) {
        std::fs::create_dir_all(dir).expect("create skill dir");
        std::fs::write(dir.join("SKILL.md"), content).expect("write SKILL.md");
    }

    #[test]
    fn checked_remove_preserves_user_directory_with_different_content() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("central").join("foo");
        let target = temp.path().join("tool").join("foo");
        write_skill(&source, "---\nname: foo\n---\nmanaged\n");
        write_skill(&target, "---\nname: foo\n---\nuser copy\n");
        std::fs::write(target.join("notes.txt"), "only here").expect("write notes");

        remove_skill_target_checked(&source, &target.to_string_lossy())
            .expect("preserving a user directory is not an error");

        assert_eq!(
            std::fs::read_to_string(target.join("notes.txt")).expect("user notes kept"),
            "only here"
        );
        assert!(source.join("SKILL.md").is_file());
    }

    #[test]
    fn checked_remove_deletes_managed_copy_directory() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("central").join("foo");
        let target = temp.path().join("tool").join("foo");
        write_skill(&source, "---\nname: foo\n---\nmanaged\n");
        std::fs::create_dir_all(source.join("references")).expect("create references");
        std::fs::write(source.join("references").join("guide.md"), "guide").expect("write guide");
        crate::coding::skills::sync_engine::copy_dir_recursive(&source, &target)
            .expect("copy managed skill");

        remove_skill_target_checked(&source, &target.to_string_lossy())
            .expect("managed copy should be removable");

        assert!(!target.exists());
        assert!(source.join("SKILL.md").is_file());
    }

    #[test]
    fn checked_remove_deletes_copy_with_matching_marker() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("central").join("foo");
        let target = temp.path().join("tool").join("foo");
        write_skill(&source, "---\nname: foo\n---\nmanaged\n");
        write_skill(&target, "---\nname: foo\n---\nstale copy\n");
        std::fs::write(
            target.join(".ai-toolbox-skill-source"),
            source.to_string_lossy().as_bytes(),
        )
        .expect("write marker");

        remove_skill_target_checked(&source, &target.to_string_lossy())
            .expect("marked copy should be removable");

        assert!(!target.exists());
    }

    #[test]
    fn checked_remove_preserves_copy_marked_for_another_source() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("central").join("foo");
        let other_source = temp.path().join("central").join("bar");
        let target = temp.path().join("tool").join("foo");
        write_skill(&source, "---\nname: foo\n---\nmanaged\n");
        write_skill(&target, "---\nname: foo\n---\nuser copy\n");
        std::fs::write(
            target.join(".ai-toolbox-skill-source"),
            other_source.to_string_lossy().as_bytes(),
        )
        .expect("write marker");

        remove_skill_target_checked(&source, &target.to_string_lossy())
            .expect("foreign marker is preserved");

        assert!(target.join("SKILL.md").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn checked_remove_preserves_foreign_symlink() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("central").join("foo");
        let other = temp.path().join("elsewhere").join("foo");
        let target = temp.path().join("tool").join("foo");
        write_skill(&source, "---\nname: foo\n---\nmanaged\n");
        write_skill(&other, "---\nname: foo\n---\nexternal\n");
        std::fs::create_dir_all(target.parent().unwrap()).expect("create tool dir");
        std::os::unix::fs::symlink(&other, &target).expect("create foreign symlink");

        remove_skill_target_checked(&source, &target.to_string_lossy())
            .expect("foreign link is preserved");

        assert!(std::fs::symlink_metadata(&target).is_ok());
        assert_eq!(
            std::fs::read_to_string(target.join("SKILL.md")).unwrap(),
            "---\nname: foo\n---\nexternal\n"
        );
        assert!(other.join("SKILL.md").is_file());
    }
}
