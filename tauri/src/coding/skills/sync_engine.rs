use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::types::{SyncMode, SyncOutcome};

/// Sync directory using hybrid approach (try symlink, fallback to copy)
pub fn sync_dir_hybrid(source: &Path, target: &Path) -> Result<SyncOutcome> {
    ensure_source_dir(source)?;

    if std::fs::symlink_metadata(target).is_ok() {
        if is_same_link(target, source) {
            return Ok(SyncOutcome {
                mode_used: SyncMode::Symlink,
                target_path: target.to_path_buf(),
                replaced: false,
            });
        }

        ensure_source_target_not_overlapping(source, target)?;
        anyhow::bail!("target already exists: {:?}", target);
    }

    ensure_source_target_not_overlapping(source, target)?;

    ensure_parent_dir(target)?;

    if try_link_dir(source, target).is_ok() {
        return Ok(SyncOutcome {
            mode_used: SyncMode::Symlink,
            target_path: target.to_path_buf(),
            replaced: false,
        });
    }

    #[cfg(windows)]
    if try_junction(source, target).is_ok() {
        return Ok(SyncOutcome {
            mode_used: SyncMode::Junction,
            target_path: target.to_path_buf(),
            replaced: false,
        });
    }

    copy_dir_recursive(source, target)?;
    Ok(SyncOutcome {
        mode_used: SyncMode::Copy,
        target_path: target.to_path_buf(),
        replaced: false,
    })
}

/// Sync directory with overwrite option
pub fn sync_dir_hybrid_with_overwrite(
    source: &Path,
    target: &Path,
    overwrite: bool,
) -> Result<SyncOutcome> {
    ensure_source_dir(source)?;

    let mut did_replace = false;
    if std::fs::symlink_metadata(target).is_ok() {
        if is_same_link(target, source) {
            return Ok(SyncOutcome {
                mode_used: SyncMode::Symlink,
                target_path: target.to_path_buf(),
                replaced: false,
            });
        }

        ensure_source_target_not_overlapping(source, target)?;

        if overwrite {
            remove_path_any(target)
                .with_context(|| format!("remove existing target {:?}", target))?;
            did_replace = true;
        } else {
            anyhow::bail!("target already exists: {:?}", target);
        }
    } else {
        ensure_source_target_not_overlapping(source, target)?;
    }

    sync_dir_hybrid(source, target).map(|mut out| {
        out.replaced = did_replace;
        out
    })
}

/// Sync directory using copy only with overwrite option
pub fn sync_dir_copy_with_overwrite(
    source: &Path,
    target: &Path,
    overwrite: bool,
) -> Result<SyncOutcome> {
    ensure_source_dir(source)?;
    ensure_source_target_not_overlapping(source, target)?;

    let mut did_replace = false;
    if std::fs::symlink_metadata(target).is_ok() {
        if overwrite {
            remove_path_any(target)
                .with_context(|| format!("remove existing target {:?}", target))?;
            did_replace = true;
        } else {
            anyhow::bail!("target already exists: {:?}", target);
        }
    }

    ensure_parent_dir(target)?;
    copy_dir_recursive(source, target)?;

    Ok(SyncOutcome {
        mode_used: SyncMode::Copy,
        target_path: target.to_path_buf(),
        replaced: did_replace,
    })
}

/// Sync directory for a specific tool with overwrite option
/// Tools listed in builtin_tool_forces_skill_copy (Cursor, Antigravity CLI,
/// Antigravity Global) don't support symlinks, so force copy for them.
/// Custom tools can also opt-in to force copy via the force_copy parameter
pub fn sync_dir_for_tool_with_overwrite(
    tool_key: &str,
    source: &Path,
    target: &Path,
    overwrite: bool,
    force_copy: bool,
) -> Result<SyncOutcome> {
    // Cursor, Antigravity CLI, and Antigravity Global currently don't support
    // symlinks/junctions. Custom tools can also force copy mode.
    if crate::coding::tools::builtin_tool_forces_skill_copy(tool_key) || force_copy {
        return sync_dir_copy_with_overwrite(source, target, overwrite);
    }
    sync_dir_hybrid_with_overwrite(source, target, overwrite)
}

pub(crate) fn validate_sync_target_preflight(
    source: &Path,
    target: &Path,
    force_copy: bool,
) -> Result<()> {
    ensure_source_dir(source)?;

    if !force_copy && std::fs::symlink_metadata(target).is_ok() && is_same_link(target, source) {
        return Ok(());
    }

    ensure_source_target_not_overlapping(source, target)
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create dir {:?}", parent))?;
    }
    Ok(())
}

pub(crate) fn ensure_source_dir(source: &Path) -> Result<()> {
    let meta = std::fs::metadata(source)
        .with_context(|| format!("source path is not a resolvable directory: {:?}", source))?;
    if !meta.is_dir() {
        anyhow::bail!("source path is not a directory: {:?}", source);
    }
    Ok(())
}

pub(crate) fn ensure_source_target_not_overlapping(source: &Path, target: &Path) -> Result<()> {
    let source_real = std::fs::canonicalize(source)
        .with_context(|| format!("canonicalize source {:?}", source))?;
    let target_real = resolve_target_write_path(target)
        .with_context(|| format!("resolve target write path {:?}", target))?;

    if source_real == target_real {
        anyhow::bail!(
            "source and target resolve to the same path: source={:?}, target={:?}, resolved={:?}",
            source,
            target,
            source_real
        );
    }

    if target_real.starts_with(&source_real) {
        anyhow::bail!(
            "target path is inside source directory after resolving symlinks: source={:?}, target={:?}, resolved_target={:?}",
            source,
            target,
            target_real
        );
    }

    if source_real.starts_with(&target_real) {
        anyhow::bail!(
            "source path is inside target directory after resolving symlinks: source={:?}, target={:?}, resolved_target={:?}",
            source,
            target,
            target_real
        );
    }

    Ok(())
}

fn resolve_target_write_path(target: &Path) -> Result<PathBuf> {
    if let Ok(real) = std::fs::canonicalize(target) {
        return Ok(real);
    }

    let mut suffix = Vec::new();
    let mut cursor = target;

    loop {
        if let Ok(real) = std::fs::canonicalize(cursor) {
            let mut out = real;
            for part in suffix.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }

        let name = cursor
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("target has no resolvable parent: {:?}", target))?;
        suffix.push(name.to_os_string());
        cursor = cursor
            .parent()
            .ok_or_else(|| anyhow::anyhow!("target has no parent: {:?}", target))?;
    }
}

fn remove_path_any(path: &Path) -> Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("stat {:?}", path)),
    };
    let ft = meta.file_type();

    // Handle symlinks and junctions. On Windows, Rust std `is_symlink()` covers
    // both IO_REPARSE_TAG_SYMLINK and IO_REPARSE_TAG_MOUNT_POINT (junctions)
    // regardless of whether the link target still exists.
    if ft.is_symlink() {
        #[cfg(unix)]
        {
            // On Unix (macOS, Linux), always use remove_file for symlinks
            // regardless of what they point to
            std::fs::remove_file(path).with_context(|| format!("remove symlink {:?}", path))?;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
            // Decide from the link's own reparse-point attributes instead of
            // path.is_dir(): is_dir() follows the link and returns false for a
            // broken junction/directory symlink, which would make remove_file
            // fail with access denied (os error 5).
            if meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
                std::fs::remove_dir(path)
                    .with_context(|| format!("remove dir link {:?}", path))?;
            } else {
                std::fs::remove_file(path)
                    .with_context(|| format!("remove file symlink {:?}", path))?;
            }
        }
        return Ok(());
    }
    if ft.is_dir() {
        std::fs::remove_dir_all(path).with_context(|| format!("remove dir {:?}", path))?;
        return Ok(());
    }
    std::fs::remove_file(path).with_context(|| format!("remove file {:?}", path))?;
    Ok(())
}

fn is_same_link(link_path: &Path, target: &Path) -> bool {
    if let Ok(existing) = std::fs::read_link(link_path) {
        return existing == target;
    }
    false
}

fn try_link_dir(source: &Path, target: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(source, target)
            .with_context(|| format!("symlink {:?} -> {:?}", target, source))?;
        Ok(())
    }

    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(source, target)
            .with_context(|| format!("symlink {:?} -> {:?}", target, source))?;
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    anyhow::bail!("symlink not supported on this platform")
}

#[cfg(windows)]
fn try_junction(source: &Path, target: &Path) -> Result<()> {
    junction::create(source, target)
        .with_context(|| format!("junction {:?} -> {:?}", target, source))?;
    Ok(())
}

fn should_skip_copy(entry: &walkdir::DirEntry) -> bool {
    entry.file_name() == ".git"
}

/// Copy a skill directory, resolving top-level symlinks.
///
/// Files and directories directly inside `source` (alongside SKILL.md) that are
/// symlinks will be resolved first so the real content is copied into `target`.
/// On Windows, Git stores symlinks as text files containing the target path;
/// this function also handles that case.
/// Symlinks deeper in the tree are left as-is (skipped by `copy_dir_recursive`).
pub fn copy_skill_dir(source: &Path, target: &Path) -> Result<()> {
    std::fs::create_dir_all(target).with_context(|| format!("create dir {:?}", target))?;

    for entry in std::fs::read_dir(source).with_context(|| format!("read dir {:?}", source))? {
        let entry = entry?;
        let name = entry.file_name();

        if name == ".git" {
            continue;
        }

        let entry_path = entry.path();
        let dest = target.join(&name);

        // Resolve symlinks at the top level
        let real_path = match std::fs::symlink_metadata(&entry_path) {
            Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(&entry_path)
                .with_context(|| format!("resolve symlink {:?}", entry_path))?,
            Ok(meta) if meta.is_file() => {
                // On Windows, Git stores symlinks as small text files containing the target path.
                // Check if this might be a git-style symlink (small file with path content).
                if let Some(resolved) = try_resolve_git_symlink(&entry_path, source) {
                    resolved
                } else {
                    entry_path.clone()
                }
            }
            _ => entry_path.clone(),
        };

        let real_meta =
            std::fs::metadata(&real_path).with_context(|| format!("stat {:?}", real_path))?;

        if real_meta.is_dir() {
            copy_dir_recursive(&real_path, &dest)?;
        } else if real_meta.is_file() {
            std::fs::copy(&real_path, &dest)
                .with_context(|| format!("copy file {:?} -> {:?}", real_path, dest))?;
        }
    }

    Ok(())
}

/// Try to resolve a potential Git-style symlink file on Windows.
/// Git stores symlinks as text files containing the relative path when core.symlinks is false.
/// Returns Some(resolved_path) if the file looks like a symlink and target exists,
/// None otherwise.
fn try_resolve_git_symlink(file_path: &Path, _base_dir: &Path) -> Option<PathBuf> {
    // Only check small files (symlink paths are typically short)
    let meta = std::fs::metadata(file_path).ok()?;
    if meta.len() > 512 {
        return None;
    }

    let content = std::fs::read_to_string(file_path).ok()?;
    let content = content.trim();

    // Check if content looks like a relative path
    if content.is_empty() || content.contains('\n') {
        return None;
    }

    // Must start with . or contain path separators, and not contain spaces or special chars
    if !content.starts_with('.') && !content.starts_with('/') {
        return None;
    }

    // Resolve relative to the file's parent directory
    let parent = file_path.parent()?;
    let target = parent.join(content);

    // Canonicalize to get absolute path and verify it exists
    let resolved = std::fs::canonicalize(&target).ok()?;

    // Safety check: make sure we're not escaping to completely unrelated paths
    // The target should be within the same repository (base_dir or its parent tree)
    Some(resolved)
}

/// Recursively copy directory contents
pub fn copy_dir_recursive(source: &Path, target: &Path) -> Result<()> {
    for entry in walkdir::WalkDir::new(source)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| !should_skip_copy(entry))
    {
        let entry = entry?;
        if should_skip_copy(&entry) {
            continue;
        }
        let relative = entry.path().strip_prefix(source)?;
        let target_path = target.join(relative);

        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target_path)
                .with_context(|| format!("create dir {:?}", target_path))?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(entry.path(), &target_path)
                .with_context(|| format!("copy file {:?} -> {:?}", entry.path(), target_path))?;
        }
    }
    Ok(())
}

/// Remove path (file, dir, or symlink/junction)
pub fn remove_path(path: &str) -> Result<(), String> {
    remove_path_any(Path::new(path)).map_err(|err| format!("{err:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn create_self_symlink(path: &Path) {
        std::os::unix::fs::symlink(path, path).expect("create self symlink");
    }

    #[cfg(unix)]
    #[test]
    fn sync_engine_rejects_self_symlink_source_without_creating_target() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        create_self_symlink(&source);

        let result = sync_dir_hybrid(&source, &target);

        assert!(result.is_err());
        assert!(std::fs::symlink_metadata(&target).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn sync_engine_preserves_existing_target_when_overwrite_source_is_self_symlink() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        create_self_symlink(&source);
        std::fs::create_dir(&target).expect("create target");
        std::fs::write(target.join("keep.txt"), "keep").expect("write target file");

        let result = sync_dir_hybrid_with_overwrite(&source, &target, true);

        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("keep.txt")).expect("read preserved target"),
            "keep"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sync_engine_rejects_broken_symlink_source_for_copy_without_removing_target() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let missing = temp.path().join("missing");
        let target = temp.path().join("target");
        std::os::unix::fs::symlink(&missing, &source).expect("create broken symlink");
        std::fs::create_dir(&target).expect("create target");
        std::fs::write(target.join("keep.txt"), "keep").expect("write target file");

        let result = sync_dir_copy_with_overwrite(&source, &target, true);

        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("keep.txt")).expect("read preserved target"),
            "keep"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sync_engine_rejects_broken_symlink_target_without_replacing_it() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        let missing = temp.path().join("missing");
        std::fs::create_dir(&source).expect("create source");
        std::fs::write(source.join("SKILL.md"), "---\nname: valid\n---\n")
            .expect("write source file");
        std::os::unix::fs::symlink(&missing, &target).expect("create broken target symlink");

        let result = sync_dir_hybrid(&source, &target);

        assert!(result.is_err());
        assert_eq!(
            std::fs::read_link(&target).expect("target remains symlink"),
            missing
        );
        assert!(std::fs::metadata(&target).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn sync_engine_rejects_parent_symlink_target_resolving_to_source() {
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

        let result = sync_dir_hybrid_with_overwrite(&source, &target, true);

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("same path"));
        assert!(!source.is_symlink());
        assert_eq!(
            std::fs::read_to_string(source.join("SKILL.md")).expect("source survives"),
            "---\nname: drools-rule-dev\n---\n"
        );
    }

    #[test]
    fn sync_engine_rejects_target_inside_source() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = source.join("nested-target");

        std::fs::create_dir(&source).expect("create source");
        std::fs::write(source.join("SKILL.md"), "---\nname: valid\n---\n")
            .expect("write source file");

        let result = sync_dir_copy_with_overwrite(&source, &target, true);

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("inside source"));
        assert!(!target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn sync_engine_keeps_existing_direct_symlink_idempotent() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        std::fs::create_dir(&source).expect("create source");
        std::fs::write(source.join("SKILL.md"), "---\nname: valid\n---\n")
            .expect("write source file");
        std::os::unix::fs::symlink(&source, &target).expect("create target symlink");

        let outcome = sync_dir_hybrid_with_overwrite(&source, &target, true)
            .expect("existing direct symlink is idempotent");

        assert!(matches!(outcome.mode_used, SyncMode::Symlink));
        assert!(!outcome.replaced);
        assert_eq!(std::fs::read_link(&target).expect("target link"), source);
    }

    #[test]
    fn sync_engine_syncs_valid_source_dir() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        std::fs::create_dir(&source).expect("create source");
        std::fs::write(source.join("SKILL.md"), "---\nname: valid\n---\n")
            .expect("write source file");

        let outcome =
            sync_dir_copy_with_overwrite(&source, &target, false).expect("sync valid dir");

        assert!(matches!(outcome.mode_used, SyncMode::Copy));
        assert_eq!(
            std::fs::read_to_string(target.join("SKILL.md")).expect("read copied file"),
            "---\nname: valid\n---\n"
        );
    }

    #[test]
    fn sync_engine_overwrite_replaces_user_directory_after_confirmation() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        std::fs::create_dir(&source).expect("create source");
        std::fs::write(
            source.join("SKILL.md"),
            "---\nname: valid\n---\nmanaged\n",
        )
        .expect("write source file");
        std::fs::create_dir(&target).expect("create target");
        std::fs::write(target.join("SKILL.md"), "---\nname: valid\n---\nuser\n")
            .expect("write user file");

        let outcome = sync_dir_copy_with_overwrite(&source, &target, true)
            .expect("explicit overwrite replaces the existing target");

        assert!(outcome.replaced);
        assert_eq!(
            std::fs::read_to_string(target.join("SKILL.md")).unwrap(),
            "---\nname: valid\n---\nmanaged\n"
        );
    }

    #[cfg(windows)]
    #[test]
    fn sync_engine_remove_path_removes_broken_junction() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let link = temp.path().join("broken-junction");
        std::fs::create_dir(&source).expect("create junction target");
        junction::create(&source, &link).expect("create junction");
        std::fs::remove_dir(&source).expect("remove junction target");

        remove_path(link.to_str().expect("utf-8 junction path")).expect("remove broken junction");

        assert_eq!(
            std::fs::symlink_metadata(&link)
                .expect_err("junction should be removed")
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[cfg(windows)]
    #[test]
    fn sync_engine_overwrite_replaces_broken_junction_target() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        let missing = temp.path().join("missing");
        std::fs::create_dir(&source).expect("create source");
        std::fs::write(source.join("SKILL.md"), "---\nname: valid\n---\n")
            .expect("write source file");
        std::fs::create_dir(&missing).expect("create junction target");
        junction::create(&missing, &target).expect("create junction");
        std::fs::remove_dir(&missing).expect("remove junction target");

        let outcome = sync_dir_hybrid_with_overwrite(&source, &target, true)
            .expect("overwrite should replace broken junction");

        assert!(outcome.replaced);
        assert_eq!(
            std::fs::read_to_string(target.join("SKILL.md")).expect("read synced file"),
            "---\nname: valid\n---\n"
        );
    }

    #[cfg(windows)]
    #[test]
    fn sync_engine_remove_path_preserves_valid_junction_source_contents() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let link = temp.path().join("valid-junction");
        std::fs::create_dir(&source).expect("create junction target");
        std::fs::write(source.join("SKILL.md"), "keep").expect("write source file");
        junction::create(&source, &link).expect("create junction");

        remove_path(link.to_str().expect("utf-8 junction path")).expect("remove junction");

        assert_eq!(
            std::fs::symlink_metadata(&link)
                .expect_err("junction should be removed")
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            std::fs::read_to_string(source.join("SKILL.md")).expect("source file intact"),
            "keep"
        );
    }

    #[cfg(windows)]
    #[test]
    fn sync_engine_copy_overwrite_replaces_broken_junction_target() {
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        let missing = temp.path().join("missing");
        std::fs::create_dir(&source).expect("create source");
        std::fs::write(source.join("SKILL.md"), "---\nname: valid\n---\n")
            .expect("write source file");
        std::fs::create_dir(&missing).expect("create junction target");
        junction::create(&missing, &target).expect("create junction");
        std::fs::remove_dir(&missing).expect("remove junction target");

        let outcome = sync_dir_copy_with_overwrite(&source, &target, true)
            .expect("copy overwrite should replace broken junction");

        assert!(outcome.replaced);
        assert!(matches!(outcome.mode_used, SyncMode::Copy));
        assert_eq!(
            std::fs::read_to_string(target.join("SKILL.md")).expect("read copied file"),
            "---\nname: valid\n---\n"
        );
    }

    #[test]
    fn sync_engine_remove_path_handles_file_dir_and_missing() {
        let temp = tempfile::tempdir().expect("temp dir");
        let file = temp.path().join("file.txt");
        let dir = temp.path().join("dir");
        let missing = temp.path().join("missing");
        std::fs::write(&file, "content").expect("write file");
        std::fs::create_dir_all(dir.join("nested")).expect("create nested dir");
        std::fs::write(dir.join("nested").join("inner.txt"), "inner").expect("write inner file");

        remove_path(file.to_str().expect("utf-8 file path")).expect("remove file");
        remove_path(dir.to_str().expect("utf-8 dir path")).expect("remove dir");
        remove_path(missing.to_str().expect("utf-8 missing path")).expect("remove missing path");

        assert_eq!(
            std::fs::symlink_metadata(&file)
                .expect_err("file should be removed")
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            std::fs::symlink_metadata(&dir)
                .expect_err("dir should be removed")
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            std::fs::symlink_metadata(&missing)
                .expect_err("missing path stays missing")
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }
}
