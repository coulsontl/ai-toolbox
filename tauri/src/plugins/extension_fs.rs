//! User-approved directory/file grants and the file and SQLite bridge for
//! plugin extensions.
//!
//! A plugin declares paths it would like to use in `aiToolbox.fsRoots`, but
//! nothing is readable until the user approves a declared root or picks a path
//! in a native dialog. Approvals live in
//! `<app_data>/plugins/extension-grants.json` (atomic writes, same folder
//! temporary file) and every operation re-checks the plugin record, its
//! permissions and the grant on the Rust side — the frontend is never trusted.
//!
//! Path handling is deliberately strict: relative paths only, no `..`, no
//! backslashes, no drive/ADS colons, no NUL/control characters, no Windows
//! reserved names, and no symlink in any component. Every resolved target is
//! canonicalized and must stay inside the granted root.

use std::fs;
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::SqliteDbState;

use super::paths::{is_reserved_windows_name, PluginPaths};
use super::sqlite_read::{self, SqliteQueryOptions};
use super::store;
use super::types::{DeclaredFsRootStatus, ExtensionFsGrant, InstalledPluginRecord};

pub const FS_READ_PERMISSION: &str = "fs:read";
pub const FS_WRITE_PERMISSION: &str = "fs:write";
pub const SQLITE_READ_PERMISSION: &str = "sqlite:read";

const MAX_PATH_DEPTH: usize = 16;
const MAX_SEGMENT_BYTES: usize = 255;
const DEFAULT_LIST_LIMIT: usize = 500;
const MAX_LIST_LIMIT: usize = 2000;
/// Hard ceiling for one recursive scan, like the agent session host.
const MAX_LIST_SCAN: usize = 50_000;
const MAX_READ_SLICE_BYTES: usize = 8 * 1024 * 1024;
const MAX_IO_BYTES: usize = 20 * 1024 * 1024;
const GRANTS_FILE_LIMIT: usize = 4 * 1024 * 1024;

/// Serializes grant file read-modify-write runs.
static GRANTS_LOCK: Mutex<()> = Mutex::new(());

fn lock_grants() -> MutexGuard<'static, ()> {
    GRANTS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339()
}

// ---- grant storage ----------------------------------------------------------

fn load_grants(paths: &PluginPaths) -> Result<Vec<ExtensionFsGrant>, String> {
    let path = paths.extension_grants_path();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "Failed to read '{}': {error}",
                path.display()
            ))
        }
    };
    if bytes.len() > GRANTS_FILE_LIMIT {
        return Err("The extension grant file is too large".to_string());
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("Invalid extension grant file '{}': {error}", path.display()))
}

fn save_grants(paths: &PluginPaths, grants: &[ExtensionFsGrant]) -> Result<(), String> {
    let path = paths.extension_grants_path();
    let bytes = serde_json::to_vec_pretty(grants)
        .map_err(|error| format!("Failed to serialize extension grants: {error}"))?;
    write_atomic(&path, &bytes)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("'{}' has no parent folder", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("grants");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = parent.join(format!(".{file_name}.{}.{nonce}.tmp", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "Failed to write '{}': {error}",
            temporary.display()
        ));
    }
    if let Err(error) = rename_retrying_sharing_violation(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("Failed to replace '{}': {error}", path.display()));
    }
    Ok(())
}

pub(crate) fn rename_retrying_sharing_violation(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_error = None;
    for attempt in 0..3 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let sharing_violation = cfg!(windows) && error.raw_os_error() == Some(32);
                if !sharing_violation {
                    return Err(error);
                }
                last_error = Some(error);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
    Err(last_error.expect("a failed rename always records its error"))
}

pub(crate) fn find_grant(
    paths: &PluginPaths,
    plugin_id: &str,
    grant_id: &str,
) -> Result<ExtensionFsGrant, String> {
    load_grants(paths)?
        .into_iter()
        .find(|grant| grant.plugin_id == plugin_id && grant.id == grant_id)
        .ok_or_else(|| format!("Plugin '{plugin_id}' has no grant '{grant_id}'"))
}

// ---- plugin / permission checks --------------------------------------------

fn require_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    store::get_installed_plugin(db, plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))
}

fn require_enabled_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    let record = require_plugin(db, plugin_id)?;
    if !record.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    Ok(record)
}

fn require_permission(record: &InstalledPluginRecord, permission: &str) -> Result<(), String> {
    if !record
        .permissions
        .iter()
        .any(|declared| declared == permission)
    {
        return Err(format!(
            "Plugin '{}' does not declare the '{permission}' permission",
            record.display_name
        ));
    }
    Ok(())
}

fn require_fs_read(record: &InstalledPluginRecord) -> Result<(), String> {
    if record.permissions.iter().any(|permission| {
        permission == FS_READ_PERMISSION || permission == FS_WRITE_PERMISSION
    }) {
        return Ok(());
    }
    Err(format!(
        "Plugin '{}' does not declare the '{FS_READ_PERMISSION}' or '{FS_WRITE_PERMISSION}' permission",
        record.display_name
    ))
}

fn require_fs_write(record: &InstalledPluginRecord) -> Result<(), String> {
    require_permission(record, FS_WRITE_PERMISSION)
}

// ---- declared / picked grants ----------------------------------------------

pub(crate) fn expand_declared_path(raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("The declared path is empty".to_string());
    }
    let expanded = if raw == "~" {
        dirs::home_dir().ok_or_else(|| "No home directory is available".to_string())?
    } else if let Some(rest) = raw
        .strip_prefix("~/")
        .or_else(|| raw.strip_prefix("~\\"))
    {
        dirs::home_dir()
            .ok_or_else(|| "No home directory is available".to_string())?
            .join(rest)
    } else if raw.starts_with('~') {
        return Err(format!("Unsupported home path '{raw}'"));
    } else {
        PathBuf::from(raw)
    };
    if !expanded.is_absolute() {
        return Err(format!("The path '{raw}' must be absolute or start with ~"));
    }
    Ok(expanded)
}

fn check_path_kind(path: &Path, kind: &str) -> Result<fs::Metadata, String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Failed to read '{}': {error}", path.display()))?;
    match kind {
        "dir" if !metadata.is_dir() => Err(format!("'{}' is not a folder", path.display())),
        "file" if !metadata.is_file() => Err(format!("'{}' is not a file", path.display())),
        "dir" | "file" => Ok(metadata),
        other => Err(format!("Unknown path kind '{other}'")),
    }
}

fn valid_kind(kind: &str) -> bool {
    kind == "dir" || kind == "file"
}

fn valid_mode(mode: &str) -> bool {
    mode == "read" || mode == "readwrite"
}

/// Approve one root the plugin declared in `aiToolbox.fsRoots`.
///
/// `~` expands to the user's home directory. The path must exist and match
/// the declared kind; the stored grant keeps the canonical path.
pub fn approve_declared_root(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
    declared_id: &str,
) -> Result<ExtensionFsGrant, String> {
    let record = require_enabled_plugin(db, plugin_id)?;
    let declared = record
        .fs_roots
        .iter()
        .find(|root| root.id == declared_id)
        .ok_or_else(|| {
            format!("Plugin '{plugin_id}' does not declare the root '{declared_id}'")
        })?;
    let expanded = expand_declared_path(&declared.path)?;
    check_path_kind(&expanded, &declared.kind)?;
    let canonical = fs::canonicalize(&expanded)
        .map_err(|error| format!("Failed to resolve '{}': {error}", expanded.display()))?;

    let grant = ExtensionFsGrant {
        id: format!("declared:{declared_id}"),
        plugin_id: plugin_id.to_string(),
        source: "declared".to_string(),
        declared_id: Some(declared_id.to_string()),
        kind: declared.kind.clone(),
        mode: declared.mode.clone(),
        path: canonical.to_string_lossy().to_string(),
        label: if declared.label.trim().is_empty() {
            declared.id.clone()
        } else {
            declared.label.clone()
        },
        granted_at: now_rfc3339(),
    };

    let _guard = lock_grants();
    let mut grants = load_grants(paths)?;
    grants.retain(|existing| !(existing.plugin_id == plugin_id && existing.id == grant.id));
    grants.push(grant.clone());
    save_grants(paths, &grants)?;
    Ok(grant)
}

/// Register a path the user picked in a native dialog.
///
/// The same plugin + canonical path + kind is reused: a `read` grant is
/// upgraded to `readwrite` when asked, never downgraded. Returns the grant the
/// caller should use from then on.
pub fn register_picked_grant(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
    raw_path: &str,
    kind: &str,
    mode: &str,
    label: &str,
) -> Result<ExtensionFsGrant, String> {
    require_enabled_plugin(db, plugin_id)?;
    if !valid_kind(kind) {
        return Err(format!("Unknown path kind '{kind}'"));
    }
    if !valid_mode(mode) {
        return Err(format!("Unknown grant mode '{mode}'"));
    }
    let expanded = expand_declared_path(raw_path)?;
    check_path_kind(&expanded, kind)?;
    let canonical = fs::canonicalize(&expanded)
        .map_err(|error| format!("Failed to resolve '{}': {error}", expanded.display()))?;
    let canonical_text = canonical.to_string_lossy().to_string();

    let _guard = lock_grants();
    let mut grants = load_grants(paths)?;
    if let Some(existing) = grants.iter_mut().find(|grant| {
        grant.plugin_id == plugin_id
            && grant.source == "picked"
            && grant.kind == kind
            && grant.path == canonical_text
    }) {
        if mode == "readwrite" {
            existing.mode = "readwrite".to_string();
        }
        if !label.trim().is_empty() {
            existing.label = label.trim().to_string();
        }
        let updated = existing.clone();
        save_grants(paths, &grants)?;
        return Ok(updated);
    }

    let grant = ExtensionFsGrant {
        id: format!("pick-{}", short_uuid()),
        plugin_id: plugin_id.to_string(),
        source: "picked".to_string(),
        declared_id: None,
        kind: kind.to_string(),
        mode: mode.to_string(),
        path: canonical_text,
        label: label.trim().to_string(),
        granted_at: now_rfc3339(),
    };
    grants.push(grant.clone());
    save_grants(paths, &grants)?;
    Ok(grant)
}

fn short_uuid() -> String {
    uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect()
}

/// Every grant of one plugin, in approval order.
pub fn list_grants(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
) -> Result<Vec<ExtensionFsGrant>, String> {
    require_plugin(db, plugin_id)?;
    Ok(load_grants(paths)?
        .into_iter()
        .filter(|grant| grant.plugin_id == plugin_id)
        .collect())
}

/// Remove one grant. Returns whether it existed.
pub fn revoke_grant(
    paths: &PluginPaths,
    plugin_id: &str,
    grant_id: &str,
) -> Result<bool, String> {
    let _guard = lock_grants();
    let mut grants = load_grants(paths)?;
    let before = grants.len();
    grants.retain(|grant| !(grant.plugin_id == plugin_id && grant.id == grant_id));
    let removed = grants.len() != before;
    if removed {
        save_grants(paths, &grants)?;
    }
    Ok(removed)
}

/// Remove every grant of a plugin (called on uninstall with `purgeData`).
pub fn purge_plugin_grants(paths: &PluginPaths, plugin_id: &str) -> Result<(), String> {
    let _guard = lock_grants();
    let mut grants = load_grants(paths)?;
    let before = grants.len();
    grants.retain(|grant| grant.plugin_id != plugin_id);
    if grants.len() != before {
        save_grants(paths, &grants)?;
    }
    Ok(())
}

/// Every declared root with its expanded preview path and approval state.
pub fn list_declared_roots_status(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
) -> Result<Vec<DeclaredFsRootStatus>, String> {
    let record = require_plugin(db, plugin_id)?;
    let grants = load_grants(paths)?;
    Ok(record
        .fs_roots
        .iter()
        .map(|declared| {
            let expanded = expand_declared_path(&declared.path).ok();
            let exists = expanded
                .as_ref()
                .map(|path| path.exists())
                .unwrap_or(false);
            let grant = grants.iter().find(|grant| {
                grant.plugin_id == plugin_id
                    && grant.declared_id.as_deref() == Some(declared.id.as_str())
            });
            DeclaredFsRootStatus {
                id: declared.id.clone(),
                path: expanded
                    .as_ref()
                    .map(|path| path.to_string_lossy().to_string())
                    .unwrap_or_else(|| declared.path.clone()),
                kind: declared.kind.clone(),
                mode: declared.mode.clone(),
                label: declared.label.clone(),
                labels: declared.labels.clone(),
                reason: declared.reason.clone(),
                exists,
                approved: grant.is_some(),
                grant_id: grant.map(|grant| grant.id.clone()),
            }
        })
        .collect())
}

// ---- path guard -------------------------------------------------------------

fn is_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Split a plugin-controlled relative path into safe components. An empty
/// path is the grant root and is only accepted where a directory is expected.
fn relative_segments(raw: &str, allow_empty: bool) -> Result<Vec<String>, String> {
    if raw.is_empty() {
        return if allow_empty {
            Ok(Vec::new())
        } else {
            Err("A path is required".to_string())
        };
    }
    if raw.starts_with('/') || raw.starts_with('\\') || is_drive_prefix(raw) {
        return Err("Absolute paths are not allowed".to_string());
    }
    if raw.contains('\\') {
        return Err("Backslashes are not allowed".to_string());
    }
    if raw.contains('\0') {
        return Err("NUL bytes are not allowed".to_string());
    }
    if raw.contains(':') {
        return Err("Colons are not allowed in granted paths".to_string());
    }
    if raw.chars().any(char::is_control) {
        return Err("Control characters are not allowed".to_string());
    }
    let segments: Vec<&str> = raw.split('/').collect();
    if segments.len() > MAX_PATH_DEPTH {
        return Err(format!("A path has at most {MAX_PATH_DEPTH} segments"));
    }
    for segment in &segments {
        if segment.is_empty() {
            return Err("Empty path segments are not allowed".to_string());
        }
        if *segment == "." || *segment == ".." {
            return Err("The path must stay inside the granted folder".to_string());
        }
        if segment.len() > MAX_SEGMENT_BYTES {
            return Err(format!("A path segment is at most {MAX_SEGMENT_BYTES} bytes"));
        }
        if is_reserved_windows_name(segment) {
            return Err(format!("'{segment}' is a reserved file name"));
        }
    }
    Ok(segments.into_iter().map(str::to_string).collect())
}

/// The grant's canonical root, after confirming it still has the granted kind
/// and is not itself a symlink.
fn grant_root(grant: &ExtensionFsGrant) -> Result<PathBuf, String> {
    let stored = PathBuf::from(&grant.path);
    let metadata = fs::symlink_metadata(&stored)
        .map_err(|error| format!("Failed to read '{}': {error}", stored.display()))?;
    if metadata.file_type().is_symlink() {
        return Err("The granted path is now a symbolic link".to_string());
    }
    match grant.kind.as_str() {
        "dir" if !metadata.is_dir() => {
            return Err(format!("'{}' is no longer a folder", stored.display()))
        }
        "file" if !metadata.is_file() => {
            return Err(format!("'{}' is no longer a file", stored.display()))
        }
        "dir" | "file" => {}
        other => return Err(format!("Unknown grant kind '{other}'")),
    }
    fs::canonicalize(&stored)
        .map_err(|error| format!("Failed to resolve '{}': {error}", stored.display()))
}

/// Resolve an existing path below `root`, refusing symlinks in any component.
fn resolve_existing(
    root: &Path,
    segments: &[String],
) -> Result<Option<PathBuf>, String> {
    let mut current = root.to_path_buf();
    for segment in segments {
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("Symbolic links are not allowed in granted paths".to_string())
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "Failed to inspect '{}': {error}",
                    current.display()
                ))
            }
        }
    }
    let canonical = fs::canonicalize(&current)
        .map_err(|error| format!("Failed to resolve '{}': {error}", current.display()))?;
    if !canonical.starts_with(root) {
        return Err("The path resolves outside the granted folder".to_string());
    }
    Ok(Some(canonical))
}

/// Resolve a write target below `root`: every parent must already exist and be
/// a real directory (no symlinks); the final component may or may not exist.
fn resolve_write_target(root: &Path, segments: &[String]) -> Result<PathBuf, String> {
    let Some((last, parents)) = segments.split_last() else {
        return Err("A path is required".to_string());
    };
    let mut current = root.to_path_buf();
    for parent in parents {
        current.push(parent);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("Symbolic links are not allowed in granted paths".to_string())
            }
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(format!("'{}' is not a folder", current.display()));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(format!("The parent folder '{}' does not exist", current.display()))
            }
            Err(error) => {
                return Err(format!(
                    "Failed to inspect '{}': {error}",
                    current.display()
                ))
            }
        }
    }
    let canonical_parent = fs::canonicalize(&current)
        .map_err(|error| format!("Failed to resolve '{}': {error}", current.display()))?;
    if !canonical_parent.starts_with(root) {
        return Err("The path resolves outside the granted folder".to_string());
    }
    let target = canonical_parent.join(last);
    match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err("Symbolic links are not allowed in granted paths".to_string())
        }
        Ok(metadata) if metadata.is_dir() => Err("The path is a folder".to_string()),
        Ok(_) => Ok(target),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(target),
        Err(error) => Err(format!(
            "Failed to inspect '{}': {error}",
            target.display()
        )),
    }
}

pub(crate) fn resolve_grant_existing(
    grant: &ExtensionFsGrant,
    rel_path: &str,
    allow_empty: bool,
) -> Result<Option<PathBuf>, String> {
    let root = grant_root(grant)?;
    if grant.kind == "file" {
        if !rel_path.is_empty() {
            return Err("A file grant only accepts an empty relPath".to_string());
        }
        return Ok(Some(root));
    }
    let segments = relative_segments(rel_path, allow_empty)?;
    resolve_existing(&root, &segments)
}

// ---- file operations --------------------------------------------------------

/// One `fs.*` request from a plugin tab.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtensionFsRequest {
    /// `list` | `stat` | `readText` | `readBytes` | `writeText` |
    /// `writeBytes` | `mkdir` | `rename` | `remove`.
    pub op: String,
    pub grant_id: String,
    pub rel_path: String,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<usize>,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub base64: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
}

fn is_write_op(op: &str) -> bool {
    matches!(
        op,
        "writeText" | "writeBytes" | "mkdir" | "rename" | "remove"
    )
}

fn is_known_op(op: &str) -> bool {
    matches!(
        op,
        "list"
            | "stat"
            | "readText"
            | "readBytes"
            | "writeText"
            | "writeBytes"
            | "mkdir"
            | "rename"
            | "remove"
    )
}

/// One file operation, gated by the plugin record, permission and grant.
pub fn fs_op(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
    request: &ExtensionFsRequest,
) -> Result<Value, String> {
    let record = require_enabled_plugin(db, plugin_id)?;
    let op = request.op.trim();
    if !is_known_op(op) {
        return Err(format!("Unknown file operation '{op}'"));
    }
    if is_write_op(op) {
        require_fs_write(&record)?;
    } else {
        require_fs_read(&record)?;
    }

    let grant = find_grant(paths, plugin_id, &request.grant_id)?;
    if is_write_op(op) && grant.mode != "readwrite" {
        return Err("The grant is read-only".to_string());
    }
    if !is_write_op(op) && grant.mode != "read" && grant.mode != "readwrite" {
        return Err(format!("Unknown grant mode '{}'", grant.mode));
    }
    let root = grant_root(&grant)?;

    match op {
        "list" => list_op(&grant, &root, request),
        "stat" => stat_op(&grant, &root, request),
        "readText" => read_text_op(&grant, &root, request),
        "readBytes" => read_bytes_op(&grant, &root, request),
        "writeText" => {
            let content = request
                .content
                .as_deref()
                .ok_or_else(|| "Content is required".to_string())?;
            write_bytes_to_grant(&grant, &root, &request.rel_path, content.as_bytes())
        }
        "writeBytes" => {
            let encoded = request
                .base64
                .as_deref()
                .ok_or_else(|| "Base64 content is required".to_string())?;
            if encoded.len() > MAX_IO_BYTES * 4 / 3 + 1024 {
                return Err("One file is 20 MB at most".to_string());
            }
            let bytes = BASE64
                .decode(encoded.trim())
                .map_err(|error| format!("The content is not valid base64: {error}"))?;
            write_bytes_to_grant(&grant, &root, &request.rel_path, &bytes)
        }
        "mkdir" => mkdir_op(&grant, &root, &request.rel_path),
        "rename" => {
            if grant.kind != "dir" {
                return Err("rename is only supported for directory grants".to_string());
            }
            let from = request
                .from
                .as_deref()
                .ok_or_else(|| "'from' is required".to_string())?;
            let to = request
                .to
                .as_deref()
                .ok_or_else(|| "'to' is required".to_string())?;
            rename_op(&root, from, to)
        }
        "remove" => remove_op(&grant, &root, request),
        _ => unreachable!("the operation was checked above"),
    }
}

fn entries_json(root: &Path, current: &Path, name: String, is_dir: bool, metadata: &fs::Metadata) -> Value {
    let rel_path = current
        .strip_prefix(root)
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| name.clone());
    json!({
        "relPath": rel_path,
        "name": name,
        "isDir": is_dir,
        "size": if is_dir { 0 } else { metadata.len() },
        "modifiedMs": modified_ms(metadata),
    })
}

fn modified_ms(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn list_op(
    grant: &ExtensionFsGrant,
    root: &Path,
    request: &ExtensionFsRequest,
) -> Result<Value, String> {
    if grant.kind != "dir" {
        return Err("list is only supported for directory grants".to_string());
    }
    let segments = relative_segments(&request.rel_path, true)?;
    let Some(directory) = resolve_existing(root, &segments)? else {
        return Ok(json!({
            "entries": [],
            "total": 0,
            "truncated": false,
            "nextCursor": Value::Null,
        }));
    };
    let metadata = fs::metadata(&directory)
        .map_err(|error| format!("Failed to read '{}': {error}", directory.display()))?;
    if !metadata.is_dir() {
        return Err("The path is not a folder".to_string());
    }

    let mut entries: Vec<(String, Value)> = Vec::new();
    let mut pending = vec![directory];
    let mut scan_truncated = false;
    while let Some(current) = pending.pop() {
        let read_dir = fs::read_dir(&current)
            .map_err(|error| format!("Failed to read '{}': {error}", current.display()))?;
        for entry in read_dir {
            let entry = entry
                .map_err(|error| format!("Failed to read '{}': {error}", current.display()))?;
            let file_type = entry.file_type().map_err(|error| {
                format!("Failed to inspect '{}': {error}", entry.path().display())
            })?;
            // Symlinks are neither listed nor followed.
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let metadata = entry.metadata().map_err(|error| {
                format!("Failed to inspect '{}': {error}", entry.path().display())
            })?;
            let is_dir = file_type.is_dir();
            let rel_path = entry
                .path()
                .strip_prefix(root)
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| name.clone());
            entries.push((
                rel_path.clone(),
                entries_json(root, &entry.path(), name, is_dir, &metadata),
            ));
            if entries.len() >= MAX_LIST_SCAN {
                scan_truncated = true;
                break;
            }
            if request.recursive && is_dir {
                pending.push(entry.path());
            }
        }
        if scan_truncated {
            break;
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));

    let limit = request
        .limit
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);
    let cursor = request.cursor.unwrap_or(0);
    let total = entries.len();
    let page: Vec<Value> = entries
        .into_iter()
        .skip(cursor)
        .take(limit)
        .map(|(_, value)| value)
        .collect();
    let next = cursor.saturating_add(page.len());
    let more = next < total;
    Ok(json!({
        "entries": page,
        "total": total,
        "truncated": scan_truncated || more,
        "nextCursor": if more { json!(next) } else { Value::Null },
    }))
}

fn stat_op(
    grant: &ExtensionFsGrant,
    _root: &Path,
    request: &ExtensionFsRequest,
) -> Result<Value, String> {
    let Some(target) = resolve_grant_existing(grant, &request.rel_path, grant.kind == "dir")?
    else {
        return Ok(json!({
            "exists": false,
            "isDir": false,
            "size": 0u64,
            "modifiedMs": Value::Null,
        }));
    };
    let metadata = fs::metadata(&target)
        .map_err(|error| format!("Failed to read '{}': {error}", target.display()))?;
    let is_dir = metadata.is_dir();
    Ok(json!({
        "exists": true,
        "isDir": is_dir,
        "size": if is_dir { 0 } else { metadata.len() },
        "modifiedMs": modified_ms(&metadata),
    }))
}

fn read_text_op(
    grant: &ExtensionFsGrant,
    _root: &Path,
    request: &ExtensionFsRequest,
) -> Result<Value, String> {
    let Some(target) = resolve_grant_existing(grant, &request.rel_path, false)? else {
        return Err("The file does not exist".to_string());
    };
    let metadata = fs::metadata(&target)
        .map_err(|error| format!("Failed to read '{}': {error}", target.display()))?;
    if !metadata.is_file() {
        return Err("The path is not a file".to_string());
    }
    let total_size = metadata.len();
    let offset = request.offset.unwrap_or(0).min(total_size);
    let max_bytes = request
        .max_bytes
        .unwrap_or(MAX_READ_SLICE_BYTES)
        .clamp(1, MAX_READ_SLICE_BYTES) as u64;
    let mut file = fs::File::open(&target)
        .map_err(|error| format!("Failed to open '{}': {error}", target.display()))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("Failed to seek '{}': {error}", target.display()))?;
    let mut bytes = Vec::new();
    // Read a few extra bytes so the `maxBytes` window applies after the
    // skipped partial character, not to the raw offset.
    std::io::Read::by_ref(&mut file)
        .take(max_bytes.saturating_add(3))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Failed to read '{}': {error}", target.display()))?;

    // The slice may start in the middle of a character; skip continuation
    // bytes forward. A cut at the end is trimmed back to the last complete
    // character (valid_up_to).
    let skip = bytes
        .iter()
        .position(|byte| (byte & 0xC0) != 0x80)
        .unwrap_or(bytes.len());
    let offset = offset + skip as u64;
    let bytes = &bytes[skip..];
    let bytes = &bytes[..bytes.len().min(max_bytes as usize)];
    let end = match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        // A trailing incomplete character is expected when the slice was cut
        // at `maxBytes` or at the file end; keep the valid prefix. Any invalid
        // sequence inside the slice means the file is not UTF-8 text.
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => return Err("The file is not valid UTF-8".to_string()),
    };
    let content = std::str::from_utf8(&bytes[..end])
        .map_err(|_| "The file is not valid UTF-8".to_string())?
        .to_string();
    let bytes_read = end as u64;
    let next_offset = offset + bytes_read;
    let eof = next_offset >= total_size;
    Ok(json!({
        "content": content,
        "offset": offset,
        "bytesRead": bytes_read,
        "nextOffset": next_offset,
        "totalSize": total_size,
        "eof": eof,
        "truncated": !eof,
    }))
}

fn read_bytes_op(
    grant: &ExtensionFsGrant,
    _root: &Path,
    request: &ExtensionFsRequest,
) -> Result<Value, String> {
    let Some(target) = resolve_grant_existing(grant, &request.rel_path, false)? else {
        return Err("The file does not exist".to_string());
    };
    let metadata = fs::metadata(&target)
        .map_err(|error| format!("Failed to read '{}': {error}", target.display()))?;
    if !metadata.is_file() {
        return Err("The path is not a file".to_string());
    }
    if metadata.len() > MAX_IO_BYTES as u64 {
        return Err("One file is 20 MB at most".to_string());
    }
    let bytes = fs::read(&target)
        .map_err(|error| format!("Failed to read '{}': {error}", target.display()))?;
    Ok(json!({
        "base64": BASE64.encode(&bytes),
        "size": bytes.len(),
    }))
}

fn write_bytes_to_grant(
    grant: &ExtensionFsGrant,
    root: &Path,
    rel_path: &str,
    bytes: &[u8],
) -> Result<Value, String> {
    if bytes.len() > MAX_IO_BYTES {
        return Err("One file is 20 MB at most".to_string());
    }
    let target = if grant.kind == "file" {
        if !rel_path.is_empty() {
            return Err("A file grant only accepts an empty relPath".to_string());
        }
        root.to_path_buf()
    } else {
        let segments = relative_segments(rel_path, false)?;
        resolve_write_target(root, &segments)?
    };
    write_atomic(&target, bytes)?;
    Ok(json!({ "size": bytes.len() }))
}

fn mkdir_op(grant: &ExtensionFsGrant, root: &Path, rel_path: &str) -> Result<Value, String> {
    if grant.kind != "dir" {
        return Err("mkdir is only supported for directory grants".to_string());
    }
    let segments = relative_segments(rel_path, false)?;
    let mut current = root.to_path_buf();
    for segment in &segments {
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("Symbolic links are not allowed in granted paths".to_string())
            }
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(format!("'{}' is not a folder", current.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|error| {
                    format!("Failed to create '{}': {error}", current.display())
                })?;
            }
            Err(error) => {
                return Err(format!(
                    "Failed to inspect '{}': {error}",
                    current.display()
                ))
            }
        }
    }
    let canonical = fs::canonicalize(&current)
        .map_err(|error| format!("Failed to resolve '{}': {error}", current.display()))?;
    if !canonical.starts_with(root) {
        return Err("The path resolves outside the granted folder".to_string());
    }
    Ok(json!({ "ok": true }))
}

fn rename_op(root: &Path, from: &str, to: &str) -> Result<Value, String> {
    let from_segments = relative_segments(from, false)?;
    let to_segments = relative_segments(to, false)?;
    let source = resolve_existing(root, &from_segments)?
        .ok_or_else(|| "The source path does not exist".to_string())?;
    let target = resolve_write_target(root, &to_segments)?;
    if fs::symlink_metadata(&target).is_ok() {
        return Err("The target path already exists".to_string());
    }
    fs::rename(&source, &target)
        .map_err(|error| format!("Failed to rename the path: {error}"))?;
    Ok(json!({ "ok": true }))
}

fn remove_op(
    grant: &ExtensionFsGrant,
    root: &Path,
    request: &ExtensionFsRequest,
) -> Result<Value, String> {
    if grant.kind == "file" {
        if !request.rel_path.is_empty() {
            return Err("A file grant only accepts an empty relPath".to_string());
        }
        match fs::remove_file(root) {
            Ok(()) => return Ok(json!({ "deleted": true })),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(json!({ "deleted": false }))
            }
            Err(error) => {
                return Err(format!("Failed to delete '{}': {error}", root.display()))
            }
        }
    }
    let segments = relative_segments(&request.rel_path, false)?;
    let Some(target) = resolve_existing(root, &segments)? else {
        return Ok(json!({ "deleted": false }));
    };
    let metadata = fs::symlink_metadata(&target)
        .map_err(|error| format!("Failed to inspect '{}': {error}", target.display()))?;
    if metadata.is_dir() {
        if !request.recursive {
            return Err("Deleting a folder requires recursive: true".to_string());
        }
        fs::remove_dir_all(&target)
            .map_err(|error| format!("Failed to delete '{}': {error}", target.display()))?;
    } else {
        fs::remove_file(&target)
            .map_err(|error| format!("Failed to delete '{}': {error}", target.display()))?;
    }
    Ok(json!({ "deleted": true }))
}

// ---- SQLite bridge ----------------------------------------------------------

/// One `sqlite.*` request from a plugin tab.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtensionSqliteRequest {
    /// `tables` | `schema` | `query`.
    pub op: String,
    pub grant_id: String,
    pub rel_path: String,
    #[serde(default)]
    pub table: Option<String>,
    #[serde(default)]
    pub sql: Option<String>,
    #[serde(default)]
    pub params: Vec<Value>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Read-only SQLite access inside one approved grant.
///
/// The target must be an existing regular file inside the grant; the query
/// engine itself (`sqlite_read`) enforces read-only SQL, parameter binding and
/// bounded replies.
pub fn sqlite_op(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
    request: &ExtensionSqliteRequest,
) -> Result<Value, String> {
    let record = require_enabled_plugin(db, plugin_id)?;
    require_permission(&record, SQLITE_READ_PERMISSION)?;
    let grant = find_grant(paths, plugin_id, &request.grant_id)?;
    let target = resolve_grant_file(&grant, &request.rel_path)?;
    let timeout_ms = request
        .timeout_ms
        .unwrap_or(sqlite_read::DEFAULT_TIMEOUT_MS);
    match request.op.trim() {
        "tables" => serde_json::to_value(sqlite_read::list_tables(&target, timeout_ms)?)
            .map_err(|error| format!("Failed to encode tables: {error}")),
        "schema" => {
            let table = request
                .table
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "A table name is required".to_string())?;
            serde_json::to_value(sqlite_read::table_schema(&target, table, timeout_ms)?)
                .map_err(|error| format!("Failed to encode the table schema: {error}"))
        }
        "query" => {
            let sql = request
                .sql
                .as_deref()
                .ok_or_else(|| "A SQL statement is required".to_string())?;
            let options = SqliteQueryOptions {
                limit: request.limit.unwrap_or(sqlite_read::DEFAULT_LIMIT),
                timeout_ms,
                ..SqliteQueryOptions::default()
            };
            serde_json::to_value(sqlite_read::query_rows(
                &target,
                sql,
                &request.params,
                &options,
            )?)
            .map_err(|error| format!("Failed to encode the query result: {error}"))
        }
        other => Err(format!("Unknown SQLite operation '{other}'")),
    }
}

/// Resolve the `.db` file a SQLite request points at.
///
/// A directory grant takes a relative path; a file grant only accepts the empty
/// string and points straight at the granted file. The result must be a
/// regular file inside the canonical grant root.
pub(crate) fn resolve_grant_file(
    grant: &ExtensionFsGrant,
    rel_path: &str,
) -> Result<PathBuf, String> {
    let Some(target) = resolve_grant_existing(grant, rel_path, false)? else {
        return Err("The database file does not exist".to_string());
    };
    let metadata = fs::metadata(&target)
        .map_err(|error| format!("Failed to read '{}': {error}", target.display()))?;
    if !metadata.is_file() {
        return Err("The path is not a file".to_string());
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::types::{PluginDeclaredFsRoot, PluginKind};
    use serde_json::json;

    struct Fixture {
        _root: tempfile::TempDir,
        db: SqliteDbState,
        paths: PluginPaths,
        plugin_dir: PathBuf,
        outside_dir: PathBuf,
    }

    fn fixture(permissions: &[&str], roots: Vec<PluginDeclaredFsRoot>, enabled: bool) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let plugin_dir = root.path().join("workspace");
        fs::create_dir_all(&plugin_dir).unwrap();
        let outside_dir = root.path().join("outside");
        fs::create_dir_all(&outside_dir).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "ext-demo".to_string(),
                package_name: "ext-demo".to_string(),
                display_name: "Extension Demo".to_string(),
                kind: PluginKind::Extension,
                enabled,
                source_type: "local".to_string(),
                permissions: permissions.iter().map(|value| value.to_string()).collect(),
                fs_roots: roots,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        Fixture {
            _root: root,
            db,
            paths,
            plugin_dir,
            outside_dir,
        }
    }

    fn declared(id: &str, path: &Path, kind: &str, mode: &str) -> PluginDeclaredFsRoot {
        PluginDeclaredFsRoot {
            id: id.to_string(),
            path: path.to_string_lossy().to_string(),
            kind: kind.to_string(),
            mode: mode.to_string(),
            label: format!("Label {id}"),
            ..PluginDeclaredFsRoot::default()
        }
    }

    fn approved_dir_fixture(permissions: &[&str], mode: &str) -> (Fixture, ExtensionFsGrant) {
        let fixture = fixture(permissions, Vec::new(), true);
        let grant = register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &fixture.plugin_dir.to_string_lossy(),
            "dir",
            mode,
            "Workspace",
        )
        .unwrap();
        (fixture, grant)
    }

    #[test]
    fn declared_roots_are_approved_canonicalized_and_listed_with_status() {
        let fixture = fixture(
            &[FS_READ_PERMISSION],
            vec![declared("notes", &PathBuf::from("/nonexistent"), "dir", "read")],
            true,
        );
        // Point the declaration at the real temporary folder before approving.
        store::upsert_installed_plugin(
            &fixture.db,
            &InstalledPluginRecord {
                id: "ext-demo".to_string(),
                package_name: "ext-demo".to_string(),
                display_name: "Extension Demo".to_string(),
                kind: PluginKind::Extension,
                enabled: true,
                source_type: "local".to_string(),
                permissions: vec![FS_READ_PERMISSION.to_string()],
                fs_roots: vec![declared("notes", &fixture.plugin_dir, "dir", "read")],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let status = list_declared_roots_status(&fixture.db, &fixture.paths, "ext-demo").unwrap();
        assert_eq!(status.len(), 1);
        assert!(status[0].exists);
        assert!(!status[0].approved);
        assert_eq!(
            status[0].path,
            fixture.plugin_dir.to_string_lossy().to_string()
        );

        let grant =
            approve_declared_root(&fixture.db, &fixture.paths, "ext-demo", "notes").unwrap();
        assert_eq!(grant.id, "declared:notes");
        assert_eq!(grant.source, "declared");
        assert_eq!(grant.declared_id.as_deref(), Some("notes"));
        assert_eq!(grant.label, "Label notes");
        assert_eq!(
            PathBuf::from(&grant.path),
            fs::canonicalize(&fixture.plugin_dir).unwrap()
        );

        let status = list_declared_roots_status(&fixture.db, &fixture.paths, "ext-demo").unwrap();
        assert!(status[0].approved);
        assert_eq!(status[0].grant_id.as_deref(), Some("declared:notes"));
        assert_eq!(
            list_grants(&fixture.db, &fixture.paths, "ext-demo")
                .unwrap()
                .len(),
            1
        );

        // Approving again replaces the same grant instead of duplicating it.
        approve_declared_root(&fixture.db, &fixture.paths, "ext-demo", "notes").unwrap();
        assert_eq!(
            list_grants(&fixture.db, &fixture.paths, "ext-demo")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn declared_kind_mismatch_is_refused() {
        let fixture = fixture(
            &[FS_READ_PERMISSION],
            vec![declared("notes", &PathBuf::from("/nonexistent"), "file", "read")],
            true,
        );
        store::upsert_installed_plugin(
            &fixture.db,
            &InstalledPluginRecord {
                id: "ext-demo".to_string(),
                package_name: "ext-demo".to_string(),
                display_name: "Extension Demo".to_string(),
                kind: PluginKind::Extension,
                enabled: true,
                source_type: "local".to_string(),
                permissions: vec![FS_READ_PERMISSION.to_string()],
                fs_roots: vec![declared("notes", &fixture.plugin_dir, "file", "read")],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        let error = approve_declared_root(&fixture.db, &fixture.paths, "ext-demo", "notes")
            .unwrap_err();
        assert!(error.contains("not a file"), "{error}");
    }

    #[test]
    fn picked_grants_dedupe_and_only_upgrade_their_mode() {
        let fixture = fixture(&[FS_READ_PERMISSION], Vec::new(), true);
        let path = fixture.plugin_dir.to_string_lossy().to_string();

        let read = register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &path,
            "dir",
            "read",
            "First",
        )
        .unwrap();
        assert!(read.id.starts_with("pick-"));
        assert_eq!(read.mode, "read");

        let upgraded = register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &path,
            "dir",
            "readwrite",
            "Second",
        )
        .unwrap();
        assert_eq!(upgraded.id, read.id);
        assert_eq!(upgraded.mode, "readwrite");
        assert_eq!(upgraded.label, "Second");

        // Asking for `read` afterwards must not downgrade the live grant.
        let kept = register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &path,
            "dir",
            "read",
            "Third",
        )
        .unwrap();
        assert_eq!(kept.id, read.id);
        assert_eq!(kept.mode, "readwrite");
        assert_eq!(
            list_grants(&fixture.db, &fixture.paths, "ext-demo")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn fs_operations_require_the_declared_permission_and_an_enabled_plugin() {
        let (fixture, grant) = approved_dir_fixture(&[], "read");
        let error = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "list".to_string(),
                grant_id: grant.id.clone(),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("does not declare"), "{error}");

        store::set_plugin_enabled(&fixture.db, "ext-demo", false).unwrap();
        let error = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "list".to_string(),
                grant_id: grant.id,
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("disabled"), "{error}");
    }

    #[test]
    fn directory_grants_read_write_list_and_reject_traversal() {
        let (fixture, grant) = approved_dir_fixture(
            &[FS_READ_PERMISSION, FS_WRITE_PERMISSION],
            "readwrite",
        );
        fs::write(fixture.outside_dir.join("secret.txt"), "secret").unwrap();

        let written = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "writeText".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "notes/hello.txt".to_string(),
                content: Some("hello world".to_string()),
                ..ExtensionFsRequest::default()
            },
        );
        // The parent folder must already exist; create it first.
        assert!(written.is_err());
        fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "mkdir".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "notes".to_string(),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        let written = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "writeText".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "notes/hello.txt".to_string(),
                content: Some("hello world".to_string()),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert_eq!(written["size"], json!(11));

        let read = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "readText".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "notes/hello.txt".to_string(),
                offset: Some(6),
                max_bytes: Some(5),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert_eq!(read["content"], "world");
        assert_eq!(read["offset"], json!(6));
        assert_eq!(read["bytesRead"], json!(5));
        assert_eq!(read["eof"], true);

        let listed = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "list".to_string(),
                grant_id: grant.id.clone(),
                recursive: true,
                limit: Some(1),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert_eq!(listed["entries"].as_array().unwrap().len(), 1);
        assert_eq!(listed["truncated"], true);
        assert_eq!(listed["nextCursor"], json!(1));

        let renamed = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "rename".to_string(),
                grant_id: grant.id.clone(),
                from: Some("notes/hello.txt".to_string()),
                to: Some("notes/renamed.txt".to_string()),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert_eq!(renamed["ok"], true);
        assert!(fixture.plugin_dir.join("notes/renamed.txt").is_file());

        for rel_path in [
            "../outside/secret.txt",
            "notes/../../outside/secret.txt",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "notes\\hello.txt",
            "notes/nul.txt",
            "CON",
            "notes/hello\0.txt",
        ] {
            let error = fs_op(
                &fixture.db,
                &fixture.paths,
                "ext-demo",
                &ExtensionFsRequest {
                    op: "readText".to_string(),
                    grant_id: grant.id.clone(),
                    rel_path: rel_path.to_string(),
                    ..ExtensionFsRequest::default()
                },
            )
            .unwrap_err();
            assert!(!error.is_empty(), "{rel_path}");
        }
        assert_eq!(
            fs::read_to_string(fixture.outside_dir.join("secret.txt")).unwrap(),
            "secret"
        );

        let removed = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "remove".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "notes".to_string(),
                recursive: true,
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert_eq!(removed["deleted"], true);
        assert!(!fixture.plugin_dir.join("notes").exists());
    }

    #[test]
    fn read_text_slices_multibyte_characters_safely() {
        let (fixture, grant) = approved_dir_fixture(&[FS_READ_PERMISSION], "read");
        fs::write(fixture.plugin_dir.join("cn.txt"), "你好世界").unwrap();

        // Offset 1 lands inside the first character; it must advance to the
        // next character boundary, and the 4-byte window must trim the partial
        // character at its end instead of returning broken UTF-8.
        let result = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "readText".to_string(),
                grant_id: grant.id,
                rel_path: "cn.txt".to_string(),
                offset: Some(1),
                max_bytes: Some(4),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert_eq!(result["content"], "好");
        assert_eq!(result["offset"], json!(3));
        assert_eq!(result["bytesRead"], json!(3));
        assert_eq!(result["nextOffset"], json!(6));
        assert_eq!(result["totalSize"], json!(12));
        assert_eq!(result["eof"], false);
        assert_eq!(result["truncated"], true);
    }

    #[test]
    fn read_only_grants_refuse_writes_and_keep_the_file() {
        let (fixture, grant) = approved_dir_fixture(&[FS_READ_PERMISSION], "read");
        fs::write(fixture.plugin_dir.join("keep.txt"), "keep").unwrap();
        let error = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "writeText".to_string(),
                grant_id: grant.id,
                rel_path: "keep.txt".to_string(),
                content: Some("overwrite".to_string()),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("fs:write"), "{error}");
        assert_eq!(
            fs::read_to_string(fixture.plugin_dir.join("keep.txt")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn file_grants_only_accept_an_empty_rel_path() {
        let fixture = fixture(&[FS_READ_PERMISSION, FS_WRITE_PERMISSION], Vec::new(), true);
        let file = fixture.plugin_dir.join("single.txt");
        fs::write(&file, "single").unwrap();
        let grant = register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &file.to_string_lossy(),
            "file",
            "readwrite",
            "Single",
        )
        .unwrap();

        let read = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "readText".to_string(),
                grant_id: grant.id.clone(),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert_eq!(read["content"], "single");

        let error = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "readText".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "single.txt".to_string(),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("empty relPath"), "{error}");

        fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "writeText".to_string(),
                grant_id: grant.id.clone(),
                content: Some("updated".to_string()),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "updated");

        let error = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "rename".to_string(),
                grant_id: grant.id,
                from: Some("".to_string()),
                to: Some("other.txt".to_string()),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("directory grants"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn directory_grants_refuse_symlink_escapes() {
        let (fixture, grant) = approved_dir_fixture(&[FS_READ_PERMISSION], "read");
        std::os::unix::fs::symlink(&fixture.outside_dir, fixture.plugin_dir.join("link"))
            .unwrap();
        fs::write(fixture.outside_dir.join("secret.txt"), "secret").unwrap();

        let error = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "readText".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "link/secret.txt".to_string(),
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("Symbolic links"), "{error}");

        let listed = fs_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionFsRequest {
                op: "list".to_string(),
                grant_id: grant.id,
                recursive: true,
                ..ExtensionFsRequest::default()
            },
        )
        .unwrap();
        assert!(listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["name"] != "link"));
    }

    #[test]
    fn revoke_and_purge_remove_persisted_grants() {
        let fixture = fixture(&[FS_READ_PERMISSION], Vec::new(), true);
        let one = register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &fixture.plugin_dir.to_string_lossy(),
            "dir",
            "read",
            "One",
        )
        .unwrap();
        let two = register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &fixture.outside_dir.to_string_lossy(),
            "dir",
            "read",
            "Two",
        )
        .unwrap();
        assert_eq!(
            load_grants(&fixture.paths).unwrap().len(),
            2,
            "other plugins must not be involved"
        );

        assert!(revoke_grant(&fixture.paths, "ext-demo", &one.id).unwrap());
        assert!(!revoke_grant(&fixture.paths, "ext-demo", &one.id).unwrap());
        assert_eq!(
            list_grants(&fixture.db, &fixture.paths, "ext-demo").unwrap(),
            vec![two]
        );

        purge_plugin_grants(&fixture.paths, "ext-demo").unwrap();
        assert!(list_grants(&fixture.db, &fixture.paths, "ext-demo")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn sqlite_reads_require_permission_and_stay_inside_the_grant() {
        let (fixture, grant) = approved_dir_fixture(&[SQLITE_READ_PERMISSION], "read");
        let db_path = fixture.plugin_dir.join("data.db");
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);
                 INSERT INTO items (name) VALUES ('alpha'), ('beta');",
            )
            .unwrap();
        drop(connection);

        let tables = sqlite_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionSqliteRequest {
                op: "tables".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "data.db".to_string(),
                ..ExtensionSqliteRequest::default()
            },
        )
        .unwrap();
        assert_eq!(tables[0]["name"], "items");

        let rows = sqlite_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionSqliteRequest {
                op: "query".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "data.db".to_string(),
                sql: Some("SELECT name FROM items WHERE id > ?1 ORDER BY id".to_string()),
                params: vec![json!(0)],
                ..ExtensionSqliteRequest::default()
            },
        )
        .unwrap();
        assert_eq!(rows["columns"], json!(["name"]));
        assert_eq!(rows["rows"], json!([["alpha"], ["beta"]]));

        let error = sqlite_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionSqliteRequest {
                op: "query".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "data.db".to_string(),
                sql: Some("DELETE FROM items".to_string()),
                ..ExtensionSqliteRequest::default()
            },
        )
        .unwrap_err();
        assert!(
            error.contains("SELECT") || error.contains("must not contain"),
            "{error}"
        );

        let error = sqlite_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionSqliteRequest {
                op: "tables".to_string(),
                grant_id: grant.id.clone(),
                rel_path: "../outside.db".to_string(),
                ..ExtensionSqliteRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("stay inside") || error.contains(".."), "{error}");

        // A plugin without `sqlite:read` is refused before any file access.
        store::upsert_installed_plugin(
            &fixture.db,
            &InstalledPluginRecord {
                id: "ext-demo".to_string(),
                package_name: "ext-demo".to_string(),
                display_name: "Extension Demo".to_string(),
                kind: PluginKind::Extension,
                enabled: true,
                source_type: "local".to_string(),
                permissions: vec![FS_READ_PERMISSION.to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        let error = sqlite_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionSqliteRequest {
                op: "tables".to_string(),
                grant_id: grant.id,
                rel_path: "data.db".to_string(),
                ..ExtensionSqliteRequest::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("sqlite:read"), "{error}");
    }

    #[test]
    fn sqlite_file_grants_point_straight_at_the_database() {
        let fixture = fixture(&[SQLITE_READ_PERMISSION], Vec::new(), true);
        let db_path = fixture.plugin_dir.join("single.db");
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        connection
            .execute_batch("CREATE TABLE only_one (id INTEGER);")
            .unwrap();
        drop(connection);
        let grant = register_picked_grant(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &db_path.to_string_lossy(),
            "file",
            "read",
            "DB",
        )
        .unwrap();

        let tables = sqlite_op(
            &fixture.db,
            &fixture.paths,
            "ext-demo",
            &ExtensionSqliteRequest {
                op: "tables".to_string(),
                grant_id: grant.id,
                rel_path: String::new(),
                ..ExtensionSqliteRequest::default()
            },
        )
        .unwrap();
        assert_eq!(tables[0]["name"], "only_one");
    }
}
