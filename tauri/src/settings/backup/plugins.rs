//! Plugin content backup and restore.
//!
//! The plugin system keeps most of its state outside SQLite:
//! `plugins/packages` (the Bun workspace), `plugin-auth.json`, private plugin
//! data, encrypted task storage and the task/notification secrets keys. A
//! database-only backup would restore records that point at missing plugin
//! files, so archives carry an extra `plugins/` tree described by
//! `plugins/manifest.json`.
//!
//! Restore adds two safety layers on top of the plain file copy:
//! - a read-only conflict preflight compares local plugin content with the
//!   archive and lets the caller ask, keep the newer local copy or overwrite;
//! - before `overwrite_with_backup` writes anything it snapshots the local
//!   plugin content into `plugin-restore-backups/` (outside `plugins/`, so the
//!   snapshot can never package itself) and rotates that directory to five
//!   files. A failed snapshot aborts the restore before SQLite or any plugin
//!   file is touched.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::db::SqliteDbState;
use crate::plugins::paths::{plugin_hash_prefix, PluginPaths};
use crate::plugins::store as plugin_store;
use crate::plugins::types::InstalledPluginRecord;

use super::utils::{
    expand_custom_backup_path, harden_restored_sensitive_file,
    normalize_backup_custom_entry_path_string, normalize_restore_entry_name, RestoreResult,
};

pub const PLUGINS_MANIFEST_ZIP_PATH: &str = "plugins/manifest.json";
pub const PLUGINS_KEYS_PREFIX: &str = "plugins/keys/";
pub const PLUGINS_AUTH_ZIP_PATH: &str = "plugins/auth/plugin-auth.json";
pub const PLUGINS_PACKAGES_PREFIX: &str = "plugins/packages/";
pub const PLUGINS_GIT_PLUGINS_PREFIX: &str = "plugins/git-plugins/";
pub const PLUGINS_DATA_PREFIX: &str = "plugins/data/";
pub const PLUGINS_TASK_STORAGE_PREFIX: &str = "plugins/task-storage/";
pub const PLUGINS_LOCAL_PREFIX: &str = "plugins/local/";
pub const PLUGINS_REFRESH_REQUIRED_FLAG_FILENAME: &str = ".refresh_plugins_required";
const PRE_RESTORE_BACKUP_DIR_NAME: &str = "plugin-restore-backups";
const PRE_RESTORE_BACKUP_PREFIX: &str = "plugins-pre-restore-";
const PRE_RESTORE_BACKUP_MANIFEST_PATH: &str = "manifest.json";
const TASK_SECRETS_KEY_FILE: &str = "task-secrets.key";
const ACCOUNT_REF_KEY_FILE: &str = "account-ref.key";
const PLUGINS_MANIFEST_VERSION: u32 = 1;
pub const MTIME_TOLERANCE_MS: i64 = 2_000;
pub const PLUGIN_PRE_RESTORE_BACKUP_MAX_KEEP: usize = 5;

/// What to do when local plugin content is newer than the archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginConflictPolicy {
    /// Abort with a structured `pluginConflict` error; nothing is written.
    Ask,
    /// Restore everything except the conflicting items and refresh the plugin
    /// list on next startup.
    KeepLocalNewer,
    /// Snapshot local plugin content, then overwrite it with the archive.
    OverwriteWithBackup,
}

impl PluginConflictPolicy {
    /// Parse the optional command argument. Unknown values fall back to `Ask`,
    /// the only policy that cannot destroy data.
    pub fn from_option(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("keep_local_newer") => Self::KeepLocalNewer,
            Some("overwrite_with_backup") => Self::OverwriteWithBackup,
            Some("ask") | Some("") | None => Self::Ask,
            Some(other) => {
                log::warn!("Unknown plugin conflict policy '{other}', falling back to 'ask'");
                Self::Ask
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackedUpManagedPlugin {
    pub id: String,
    pub package_name: String,
    pub display_name: String,
    pub source_type: String,
    pub version: String,
    pub content_hash: String,
    pub latest_mtime_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackedUpLocalPlugin {
    pub id: String,
    /// Filesystem-safe directory name inside `plugins/local/`.
    pub slot_id: String,
    pub display_name: String,
    /// `"file"` or `"directory"`.
    pub entry_type: String,
    pub file_name: String,
    /// Portable path (`~/...` / `%APPDATA%/...`) used for cross-machine restore.
    pub portable_path: String,
    pub original_path: String,
    pub version: String,
    pub content_hash: String,
    pub latest_mtime_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackedUpSectionFingerprint {
    pub content_hash: String,
    pub latest_mtime_ms: i64,
    pub file_count: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PluginsBackupSections {
    #[serde(default)]
    pub auth: Option<BackedUpSectionFingerprint>,
    #[serde(default)]
    pub data: Option<BackedUpSectionFingerprint>,
    #[serde(default)]
    pub task_storage: Option<BackedUpSectionFingerprint>,
    #[serde(default)]
    pub packages: Option<BackedUpSectionFingerprint>,
    #[serde(default)]
    pub git_plugins: Option<BackedUpSectionFingerprint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PluginsBackupManifest {
    pub version: u32,
    pub created_at_ms: i64,
    pub plugins_content_included: bool,
    #[serde(default)]
    pub managed_plugins: Vec<BackedUpManagedPlugin>,
    #[serde(default)]
    pub local_plugins: Vec<BackedUpLocalPlugin>,
    #[serde(default)]
    pub sections: PluginsBackupSections,
}

impl Default for PluginsBackupManifest {
    fn default() -> Self {
        Self {
            version: PLUGINS_MANIFEST_VERSION,
            created_at_ms: 0,
            plugins_content_included: false,
            managed_plugins: Vec::new(),
            local_plugins: Vec::new(),
            sections: PluginsBackupSections::default(),
        }
    }
}

/// One conflicting local item reported by the read-only preflight.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PluginConflictItem {
    /// `"managed_plugin"` | `"local_plugin"` | `"plugin_auth"` |
    /// `"plugin_data"` | `"task_storage"`.
    pub kind: String,
    pub id: String,
    pub name: String,
    /// `"npm"` | `"github"` | `"git"` | `"local"` | `"data"`.
    pub source_type: String,
    pub local_version: Option<String>,
    pub backup_version: Option<String>,
    pub local_modified_ms: Option<i64>,
    pub backup_modified_ms: Option<i64>,
    pub target_path: Option<String>,
}

/// Result of the read-only plugin preflight, consumed by the shared restore
/// pipeline.
#[derive(Debug, Clone, Default)]
pub(crate) struct PluginRestorePlan {
    /// The pre-restore `backup_plugins_enabled` setting. When false, only the
    /// secrets keys are restored.
    pub(crate) pre_restore_enabled: bool,
    pub(crate) plugins_content_included: bool,
    pub(crate) manifest: Option<PluginsBackupManifest>,
    pub(crate) conflicts: Vec<PluginConflictItem>,
}

impl PluginRestorePlan {
    /// Whether the archive carries restorable plugin content and the user had
    /// plugin backup enabled before the restore.
    pub(crate) fn restores_content(&self) -> bool {
        self.pre_restore_enabled && self.plugins_content_included
    }
}

// ---------------------------------------------------------------------------
// Packaging
// ---------------------------------------------------------------------------

/// Write `plugins/` content into an open backup zip.
///
/// `include_plugins_content == false` still packages `plugins/keys/*` and a
/// manifest with `pluginsContentIncluded: false`: the SQLite snapshot already
/// contains task/notification ciphertexts, and those must stay decryptable
/// after a cross-machine restore.
pub fn write_plugins_to_backup_zip<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    paths: &PluginPaths,
    db: &SqliteDbState,
    include_plugins_content: bool,
    options: SimpleFileOptions,
    added_zip_directories: &mut HashSet<String>,
) -> Result<(), String> {
    let mut manifest = PluginsBackupManifest {
        version: PLUGINS_MANIFEST_VERSION,
        created_at_ms: now_ms(),
        plugins_content_included: include_plugins_content,
        ..Default::default()
    };

    // Secrets keys travel with every backup, independent of the content switch.
    for (source_path, file_name) in [
        (paths.task_secrets_key_path(), TASK_SECRETS_KEY_FILE),
        (paths.account_ref_key_path(), ACCOUNT_REF_KEY_FILE),
    ] {
        if source_path.is_file() {
            let zip_path = format!("{PLUGINS_KEYS_PREFIX}{file_name}");
            add_file_to_backup_zip(zip, &source_path, &zip_path, options, added_zip_directories)?;
        }
    }

    if include_plugins_content {
        // plugin-auth.json is only readable through the shared writer lock.
        // The fingerprint must be computed inside the same critical section as
        // the archived bytes, otherwise the manifest can describe a different
        // revision than the one stored in the zip.
        if paths.auth_path().is_file() {
            let auth_lock = plugin_store::acquire_auth_file_lock(paths)?;
            let result = add_file_to_backup_zip(
                zip,
                &paths.auth_path(),
                PLUGINS_AUTH_ZIP_PATH,
                options,
                added_zip_directories,
            );
            manifest.sections.auth = fingerprint_single_file(&paths.auth_path())?;
            drop(auth_lock);
            result?;
        }

        let package_files = collect_files(
            &paths.packages_dir(),
            &paths.packages_dir(),
            packages_walk_policy(),
        )?;
        write_files_to_backup_zip(
            zip,
            &package_files,
            PLUGINS_PACKAGES_PREFIX,
            options,
            added_zip_directories,
        )?;
        manifest.sections.packages = section_fingerprint(&package_files)?;
        manifest.managed_plugins = collect_managed_plugins(db, paths)?;

        let git_plugin_files = collect_files(
            &paths.git_plugins_dir(),
            &paths.git_plugins_dir(),
            git_plugins_walk_policy(),
        )?;
        write_files_to_backup_zip(
            zip,
            &git_plugin_files,
            PLUGINS_GIT_PLUGINS_PREFIX,
            options,
            added_zip_directories,
        )?;
        manifest.sections.git_plugins = section_fingerprint(&git_plugin_files)?;

        let data_files = collect_files(&paths.data_dir(), &paths.data_dir(), data_walk_policy())?;
        write_files_to_backup_zip(
            zip,
            &data_files,
            PLUGINS_DATA_PREFIX,
            options,
            added_zip_directories,
        )?;
        manifest.sections.data = section_fingerprint(&data_files)?;

        let task_storage_files = collect_files(
            &paths.task_storage_dir(),
            &paths.task_storage_dir(),
            task_storage_walk_policy(),
        )?;
        write_files_to_backup_zip(
            zip,
            &task_storage_files,
            PLUGINS_TASK_STORAGE_PREFIX,
            options,
            added_zip_directories,
        )?;
        manifest.sections.task_storage = section_fingerprint(&task_storage_files)?;

        let local_plugins = collect_local_plugin_sources(db)?;
        for local in &local_plugins {
            let slot_prefix = format!("{PLUGINS_LOCAL_PREFIX}{}/", local.manifest.slot_id);
            write_files_to_backup_zip(
                zip,
                &local.files,
                &slot_prefix,
                options,
                added_zip_directories,
            )?;
        }
        manifest.local_plugins = local_plugins
            .into_iter()
            .map(|local| local.manifest)
            .collect();
    }

    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|error| format!("Failed to serialize the plugin backup manifest: {error}"))?;
    add_bytes_to_backup_zip(
        zip,
        PLUGINS_MANIFEST_ZIP_PATH,
        manifest_json.as_bytes(),
        options,
        added_zip_directories,
    )
}

struct LocalPluginSource {
    manifest: BackedUpLocalPlugin,
    files: Vec<CollectedFile>,
}

fn collect_managed_plugins(
    db: &SqliteDbState,
    paths: &PluginPaths,
) -> Result<Vec<BackedUpManagedPlugin>, String> {
    let records = plugin_store::list_installed_plugins(db)?;
    let mut managed = Vec::new();
    for record in records {
        if !matches!(record.source_type.as_str(), "npm" | "github" | "git")
            || record.package_name.trim().is_empty()
        {
            continue;
        }
        let Some(package_dir) =
            managed_plugin_dir(paths, &record.source_type, &record.package_name)
        else {
            log::warn!(
                "Skipped managed plugin '{}' in the backup: unsafe package name '{}'",
                record.id,
                record.package_name
            );
            continue;
        };
        if !package_dir.is_dir() {
            continue;
        }
        let files = collect_managed_plugin_files(paths, &record.source_type, &package_dir)?;
        let (content_hash, latest_mtime_ms) = fingerprint_files(&files)?;
        let version = read_package_json_version(&package_dir.join("package.json"))
            .filter(|version| !version.is_empty())
            .unwrap_or_else(|| record.version.clone());
        managed.push(BackedUpManagedPlugin {
            id: record.id,
            package_name: record.package_name,
            display_name: record.display_name,
            source_type: record.source_type,
            version,
            content_hash,
            latest_mtime_ms,
        });
    }
    Ok(managed)
}

fn collect_local_plugin_sources(db: &SqliteDbState) -> Result<Vec<LocalPluginSource>, String> {
    let records = plugin_store::list_installed_plugins(db)?;
    let local_records: Vec<InstalledPluginRecord> = records
        .into_iter()
        .filter(|record| record.source_type == "local")
        .collect();

    let mut sources = Vec::new();
    for (index, record) in local_records.into_iter().enumerate() {
        let trimmed_path = record.local_path.trim();
        if trimmed_path.is_empty() {
            continue;
        }
        let target = PathBuf::from(trimmed_path);
        if !target.exists() {
            log::warn!(
                "Skipped local plugin '{}' in the backup: {} does not exist",
                record.id,
                target.display()
            );
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(&target) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            log::warn!(
                "Skipped local plugin '{}' in the backup: {} is a symlink",
                record.id,
                target.display()
            );
            continue;
        }
        let slot_id = format!("local-{index:02}-{}", plugin_hash_prefix(&record.id));
        let file_name = target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| record.id.clone());
        let portable_path = normalize_backup_custom_entry_path_string(&target);

        let (manifest, files) = if target.is_dir() {
            let files = collect_files(&target, &target, local_plugin_walk_policy())?;
            let (content_hash, latest_mtime_ms) = fingerprint_files(&files)?;
            let version = read_package_json_version(&target.join("package.json"))
                .filter(|version| !version.is_empty())
                .unwrap_or_else(|| record.version.clone());
            (
                BackedUpLocalPlugin {
                    id: record.id,
                    slot_id,
                    display_name: record.display_name,
                    entry_type: "directory".to_string(),
                    file_name,
                    portable_path,
                    original_path: record.local_path,
                    version,
                    content_hash,
                    latest_mtime_ms,
                },
                files,
            )
        } else if target.is_file() {
            let bytes = fs::read(&target).map_err(|error| {
                format!(
                    "Failed to read local plugin file {}: {error}",
                    target.display()
                )
            })?;
            let mtime_ms = file_mtime_ms(&target).unwrap_or(0);
            (
                BackedUpLocalPlugin {
                    id: record.id,
                    slot_id,
                    display_name: record.display_name,
                    entry_type: "file".to_string(),
                    file_name: file_name.clone(),
                    portable_path,
                    original_path: record.local_path,
                    version: record.version,
                    content_hash: sha256_bytes(&bytes),
                    latest_mtime_ms: mtime_ms,
                },
                vec![CollectedFile {
                    relative_path: file_name,
                    source_path: target,
                    size: bytes.len() as u64,
                    mtime_ms,
                }],
            )
        } else {
            log::warn!(
                "Skipped local plugin '{}' in the backup: {} is neither a file nor a directory",
                record.id,
                target.display()
            );
            continue;
        };

        sources.push(LocalPluginSource { manifest, files });
    }
    Ok(sources)
}

// ---------------------------------------------------------------------------
// Conflict preflight
// ---------------------------------------------------------------------------

pub(crate) fn read_plugins_manifest_from_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<Option<PluginsBackupManifest>, String> {
    let mut entry = match archive.by_name(PLUGINS_MANIFEST_ZIP_PATH) {
        Ok(entry) => entry,
        Err(_) => return Ok(None),
    };
    let mut content = String::new();
    entry
        .read_to_string(&mut content)
        .map_err(|error| format!("Failed to read the plugin backup manifest: {error}"))?;
    serde_json::from_str(&content)
        .map(Some)
        .map_err(|error| format!("Failed to parse the plugin backup manifest: {error}"))
}

pub(crate) fn plan_plugin_restore<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    paths: &PluginPaths,
    db: &SqliteDbState,
    pre_restore_enabled: bool,
) -> Result<PluginRestorePlan, String> {
    let manifest = read_plugins_manifest_from_archive(archive)?;
    let plugins_content_included = manifest
        .as_ref()
        .is_some_and(|manifest| manifest.plugins_content_included);
    let conflicts = match (&manifest, pre_restore_enabled, plugins_content_included) {
        (Some(manifest), true, true) => inspect_plugin_restore_conflicts(paths, db, manifest)?,
        _ => Vec::new(),
    };
    Ok(PluginRestorePlan {
        pre_restore_enabled,
        plugins_content_included,
        manifest,
        conflicts,
    })
}

/// Zero-write comparison of local plugin content with the archive manifest.
///
/// Content that is byte-identical never conflicts. Version comparison decides
/// first for both managed packages and local path plugins; mtime (with a two
/// second tolerance) only breaks ties. A managed plugin that exists locally
/// but not in the backup is reported when it was installed after the backup.
pub(crate) fn inspect_plugin_restore_conflicts(
    paths: &PluginPaths,
    db: &SqliteDbState,
    manifest: &PluginsBackupManifest,
) -> Result<Vec<PluginConflictItem>, String> {
    let installed = plugin_store::list_installed_plugins(db)?;
    let installed_by_id: HashMap<&str, &InstalledPluginRecord> = installed
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect();
    let backed_up_keys: HashSet<(&str, &str)> = manifest
        .managed_plugins
        .iter()
        .map(|plugin| (plugin.source_type.as_str(), plugin.package_name.as_str()))
        .collect();
    let mut conflicts = Vec::new();

    for backed_up in &manifest.managed_plugins {
        let Some(package_dir) =
            managed_plugin_dir(paths, &backed_up.source_type, &backed_up.package_name)
        else {
            continue;
        };
        if !package_dir.is_dir() {
            continue;
        }
        let files = collect_managed_plugin_files(paths, &backed_up.source_type, &package_dir)?;
        let (local_hash, local_mtime_ms) = fingerprint_files(&files)?;
        if local_hash == backed_up.content_hash {
            continue;
        }
        let local_version = read_package_json_version(&package_dir.join("package.json"))
            .or_else(|| {
                installed_by_id
                    .get(backed_up.id.as_str())
                    .map(|record| record.version.clone())
            })
            .filter(|version| !version.is_empty());
        if local_item_is_newer(
            local_version.as_deref(),
            Some(backed_up.version.as_str()),
            local_mtime_ms,
            backed_up.latest_mtime_ms,
        ) {
            conflicts.push(PluginConflictItem {
                kind: "managed_plugin".to_string(),
                id: backed_up.id.clone(),
                name: backed_up.display_name.clone(),
                source_type: backed_up.source_type.clone(),
                local_version,
                backup_version: Some(backed_up.version.clone()),
                local_modified_ms: Some(local_mtime_ms),
                backup_modified_ms: Some(backed_up.latest_mtime_ms),
                target_path: Some(package_dir.to_string_lossy().to_string()),
            });
        }
    }

    // Installed after the backup and therefore absent from its manifest.
    for record in installed
        .iter()
        .filter(|record| matches!(record.source_type.as_str(), "npm" | "github" | "git"))
    {
        if record.package_name.trim().is_empty()
            || backed_up_keys.contains(&(record.source_type.as_str(), record.package_name.as_str()))
        {
            continue;
        }
        let Some(package_dir) =
            managed_plugin_dir(paths, &record.source_type, &record.package_name)
        else {
            continue;
        };
        if !package_dir.is_dir() {
            continue;
        }
        let files = collect_managed_plugin_files(paths, &record.source_type, &package_dir)?;
        let (_, local_mtime_ms) = fingerprint_files(&files)?;
        if local_mtime_ms > manifest.created_at_ms + MTIME_TOLERANCE_MS {
            conflicts.push(PluginConflictItem {
                kind: "managed_plugin".to_string(),
                id: record.id.clone(),
                name: record.display_name.clone(),
                source_type: record.source_type.clone(),
                local_version: Some(record.version.clone()).filter(|version| !version.is_empty()),
                backup_version: None,
                local_modified_ms: Some(local_mtime_ms),
                backup_modified_ms: Some(manifest.created_at_ms),
                target_path: Some(package_dir.to_string_lossy().to_string()),
            });
        }
    }

    for local in &manifest.local_plugins {
        let target = match resolve_local_plugin_target(local) {
            Ok(target) => target,
            Err(_) => continue,
        };
        if !target.exists() || path_contains_symlink(&target) {
            continue;
        }
        let (local_hash, local_mtime_ms, local_version) = if target.is_dir() {
            let files = collect_files(&target, &target, local_plugin_walk_policy())?;
            let (hash, mtime_ms) = fingerprint_files(&files)?;
            (
                hash,
                mtime_ms,
                read_package_json_version(&target.join("package.json")),
            )
        } else {
            let bytes = fs::read(&target).map_err(|error| {
                format!(
                    "Failed to read local plugin {} for conflict detection: {error}",
                    target.display()
                )
            })?;
            (
                sha256_bytes(&bytes),
                file_mtime_ms(&target).unwrap_or(0),
                None,
            )
        };
        if local_hash == local.content_hash {
            continue;
        }
        let local_version = local_version
            .or_else(|| {
                installed_by_id
                    .get(local.id.as_str())
                    .map(|record| record.version.clone())
            })
            .filter(|version| !version.is_empty());
        if local_item_is_newer(
            local_version.as_deref(),
            Some(local.version.as_str()),
            local_mtime_ms,
            local.latest_mtime_ms,
        ) {
            conflicts.push(PluginConflictItem {
                kind: "local_plugin".to_string(),
                id: local.id.clone(),
                name: local.display_name.clone(),
                source_type: "local".to_string(),
                local_version,
                backup_version: Some(local.version.clone()).filter(|version| !version.is_empty()),
                local_modified_ms: Some(local_mtime_ms),
                backup_modified_ms: Some(local.latest_mtime_ms),
                target_path: Some(target.to_string_lossy().to_string()),
            });
        }
    }

    if let Some(backed_up) = &manifest.sections.auth {
        if let Some(local) = fingerprint_single_file(&paths.auth_path())? {
            if section_is_newer(&local, backed_up) {
                conflicts.push(section_conflict(
                    "plugin_auth",
                    "plugin-auth",
                    "Plugin sign-in data",
                    paths.auth_path(),
                    &local,
                    backed_up,
                ));
            }
        }
    }
    if let Some(backed_up) = &manifest.sections.data {
        let files = collect_files(&paths.data_dir(), &paths.data_dir(), data_walk_policy())?;
        if let Some(local) = section_fingerprint(&files)? {
            if section_is_newer(&local, backed_up) {
                conflicts.push(section_conflict(
                    "plugin_data",
                    "plugin-data",
                    "Plugin private data",
                    paths.data_dir(),
                    &local,
                    backed_up,
                ));
            }
        }
    }
    if let Some(backed_up) = &manifest.sections.task_storage {
        let files = collect_files(
            &paths.task_storage_dir(),
            &paths.task_storage_dir(),
            task_storage_walk_policy(),
        )?;
        if let Some(local) = section_fingerprint(&files)? {
            if section_is_newer(&local, backed_up) {
                conflicts.push(section_conflict(
                    "task_storage",
                    "task-storage",
                    "Scheduled-task storage",
                    paths.task_storage_dir(),
                    &local,
                    backed_up,
                ));
            }
        }
    }

    Ok(conflicts)
}

fn section_conflict(
    kind: &str,
    id: &str,
    name: &str,
    path: PathBuf,
    local: &BackedUpSectionFingerprint,
    backed_up: &BackedUpSectionFingerprint,
) -> PluginConflictItem {
    PluginConflictItem {
        kind: kind.to_string(),
        id: id.to_string(),
        name: name.to_string(),
        source_type: "data".to_string(),
        local_version: None,
        backup_version: None,
        local_modified_ms: Some(local.latest_mtime_ms),
        backup_modified_ms: Some(backed_up.latest_mtime_ms),
        target_path: Some(path.to_string_lossy().to_string()),
    }
}

fn section_is_newer(
    local: &BackedUpSectionFingerprint,
    backed_up: &BackedUpSectionFingerprint,
) -> bool {
    local.content_hash != backed_up.content_hash
        && local.latest_mtime_ms > backed_up.latest_mtime_ms + MTIME_TOLERANCE_MS
}

/// Whether local content should win. Version comparison decides first, mtime
/// breaks ties; unparseable versions fall back to mtime only.
fn local_item_is_newer(
    local_version: Option<&str>,
    backup_version: Option<&str>,
    local_mtime_ms: i64,
    backup_mtime_ms: i64,
) -> bool {
    if let (Some(local), Some(backup)) = (
        local_version.and_then(parse_version_triplet),
        backup_version.and_then(parse_version_triplet),
    ) {
        return match local.cmp(&backup) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => local_mtime_ms > backup_mtime_ms + MTIME_TOLERANCE_MS,
        };
    }
    local_mtime_ms > backup_mtime_ms + MTIME_TOLERANCE_MS
}

/// Parse `major.minor.patch`, tolerating a leading `v` and prerelease/build
/// suffixes. Missing minor/patch segments count as zero.
fn parse_version_triplet(version: &str) -> Option<(u64, u64, u64)> {
    let trimmed = version.trim();
    let trimmed = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = trimmed.split(['-', '+']).next().unwrap_or(trimmed);
    if core.is_empty() {
        return None;
    }
    let mut segments = core.split('.');
    let major = segments.next()?.parse().ok()?;
    let minor = match segments.next() {
        Some(value) => value.parse().ok()?,
        None => 0,
    };
    let patch = match segments.next() {
        Some(value) => value.parse().ok()?,
        None => 0,
    };
    if segments.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

// ---------------------------------------------------------------------------
// Pre-overwrite backup + rotation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreRestoreBackupManifest {
    version: u32,
    created_at_ms: i64,
    entries: Vec<PreRestoreBackupEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreRestoreBackupEntry {
    zip_path: String,
    source_path: String,
}

pub(crate) fn pre_restore_backup_dir(paths: &PluginPaths) -> PathBuf {
    paths.app_data_dir().join(PRE_RESTORE_BACKUP_DIR_NAME)
}

/// Snapshot every local plugin file that `overwrite_with_backup` is about to
/// replace. Returns the finished zip path.
///
/// The archive is written to `<name>.part` first and renamed, so a crash never
/// leaves a truncated file that looks like a valid backup. A failure here is
/// returned as `Err` and the caller **must** abort the whole restore.
pub(crate) fn create_pre_restore_plugin_backup<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    paths: &PluginPaths,
    plan: &PluginRestorePlan,
) -> Result<PathBuf, String> {
    let backup_dir = pre_restore_backup_dir(paths);
    fs::create_dir_all(&backup_dir).map_err(|error| {
        format!(
            "Failed to create the plugin pre-restore backup directory {}: {error}",
            backup_dir.display()
        )
    })?;

    let file_name = format!(
        "{}{}-{}.zip",
        PRE_RESTORE_BACKUP_PREFIX,
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        random_hex(4)?
    );
    let final_path = backup_dir.join(&file_name);
    let part_path = backup_dir.join(format!("{file_name}.part"));
    let mut entries = Vec::new();

    let build_result = (|| -> Result<(), String> {
        let part_file = File::create(&part_path).map_err(|error| {
            format!(
                "Failed to create the plugin pre-restore backup {}: {error}",
                part_path.display()
            )
        })?;
        let mut zip = ZipWriter::new(part_file);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut added = HashSet::new();

        let package_files = collect_files(
            &paths.packages_dir(),
            &paths.packages_dir(),
            packages_walk_policy(),
        )?;
        write_files_to_backup_zip(
            &mut zip,
            &package_files,
            PLUGINS_PACKAGES_PREFIX,
            options,
            &mut added,
        )?;
        record_backup_entries(&mut entries, &package_files, PLUGINS_PACKAGES_PREFIX);

        let git_plugin_files = collect_files(
            &paths.git_plugins_dir(),
            &paths.git_plugins_dir(),
            git_plugins_walk_policy(),
        )?;
        write_files_to_backup_zip(
            &mut zip,
            &git_plugin_files,
            PLUGINS_GIT_PLUGINS_PREFIX,
            options,
            &mut added,
        )?;
        record_backup_entries(&mut entries, &git_plugin_files, PLUGINS_GIT_PLUGINS_PREFIX);

        let data_files = collect_files(&paths.data_dir(), &paths.data_dir(), data_walk_policy())?;
        write_files_to_backup_zip(
            &mut zip,
            &data_files,
            PLUGINS_DATA_PREFIX,
            options,
            &mut added,
        )?;
        record_backup_entries(&mut entries, &data_files, PLUGINS_DATA_PREFIX);

        let task_files = collect_files(
            &paths.task_storage_dir(),
            &paths.task_storage_dir(),
            task_storage_walk_policy(),
        )?;
        write_files_to_backup_zip(
            &mut zip,
            &task_files,
            PLUGINS_TASK_STORAGE_PREFIX,
            options,
            &mut added,
        )?;
        record_backup_entries(&mut entries, &task_files, PLUGINS_TASK_STORAGE_PREFIX);

        if paths.auth_path().is_file() {
            add_file_to_backup_zip(
                &mut zip,
                &paths.auth_path(),
                PLUGINS_AUTH_ZIP_PATH,
                options,
                &mut added,
            )?;
            entries.push(PreRestoreBackupEntry {
                zip_path: PLUGINS_AUTH_ZIP_PATH.to_string(),
                source_path: paths.auth_path().to_string_lossy().to_string(),
            });
        }

        for (source_path, zip_key) in [
            (paths.task_secrets_key_path(), TASK_SECRETS_KEY_FILE),
            (paths.account_ref_key_path(), ACCOUNT_REF_KEY_FILE),
        ] {
            if !source_path.is_file() {
                continue;
            }
            let backup_key = format!("{PLUGINS_KEYS_PREFIX}{zip_key}");
            if zip_entry_matches_file(archive, &backup_key, &source_path) {
                continue;
            }
            add_file_to_backup_zip(&mut zip, &source_path, &backup_key, options, &mut added)?;
            entries.push(PreRestoreBackupEntry {
                zip_path: backup_key,
                source_path: source_path.to_string_lossy().to_string(),
            });
        }

        if let Some(manifest) = plan.manifest.as_ref() {
            for local in &manifest.local_plugins {
                let Ok(target) = resolve_local_plugin_target(local) else {
                    continue;
                };
                let slot_prefix = format!("{PLUGINS_LOCAL_PREFIX}{}/", local.slot_id);
                if target.is_dir() {
                    let files = collect_files(&target, &target, local_plugin_walk_policy())?;
                    write_files_to_backup_zip(&mut zip, &files, &slot_prefix, options, &mut added)?;
                    record_backup_entries(&mut entries, &files, &slot_prefix);
                } else if target.is_file() {
                    let zip_path = format!("{slot_prefix}{}", local.file_name);
                    add_file_to_backup_zip(&mut zip, &target, &zip_path, options, &mut added)?;
                    entries.push(PreRestoreBackupEntry {
                        zip_path,
                        source_path: target.to_string_lossy().to_string(),
                    });
                }
            }
        }

        let manifest = PreRestoreBackupManifest {
            version: 1,
            created_at_ms: now_ms(),
            entries,
        };
        let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|error| {
            format!("Failed to serialize the plugin pre-restore backup manifest: {error}")
        })?;
        add_bytes_to_backup_zip(
            &mut zip,
            PRE_RESTORE_BACKUP_MANIFEST_PATH,
            manifest_json.as_bytes(),
            options,
            &mut added,
        )?;
        zip.finish()
            .map_err(|error| format!("Failed to finish the plugin pre-restore backup: {error}"))?;
        Ok(())
    })();

    if let Err(error) = build_result {
        let _ = fs::remove_file(&part_path);
        return Err(error);
    }
    if let Err(error) = fs::rename(&part_path, &final_path) {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "Failed to finalize the plugin pre-restore backup {}: {error}",
            final_path.display()
        ));
    }
    if let Err(error) = harden_restored_sensitive_file(&final_path) {
        let _ = fs::remove_file(&final_path);
        return Err(error);
    }
    Ok(final_path)
}

fn record_backup_entries(
    entries: &mut Vec<PreRestoreBackupEntry>,
    files: &[CollectedFile],
    zip_prefix: &str,
) {
    for file in files {
        entries.push(PreRestoreBackupEntry {
            zip_path: format!("{zip_prefix}{}", file.relative_path),
            source_path: file.source_path.to_string_lossy().to_string(),
        });
    }
}

/// Keep the newest [`PLUGIN_PRE_RESTORE_BACKUP_MAX_KEEP`] snapshots. Cleanup
/// failures are caller-visible warnings, never restore failures.
pub(crate) fn rotate_pre_restore_plugin_backups(paths: &PluginPaths) -> Result<usize, String> {
    let backup_dir = pre_restore_backup_dir(paths);
    if !backup_dir.is_dir() {
        return Ok(0);
    }

    let mut candidates: Vec<(i64, String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(&backup_dir).map_err(|error| {
        format!(
            "Failed to list the plugin pre-restore backup directory {}: {error}",
            backup_dir.display()
        )
    })? {
        let entry = entry.map_err(|error| {
            format!(
                "Failed to read the plugin pre-restore backup directory {}: {error}",
                backup_dir.display()
            )
        })?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(PRE_RESTORE_BACKUP_PREFIX) || !name.ends_with(".zip") {
            continue;
        }
        let mtime_ms = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map(system_time_to_ms)
            .unwrap_or(0);
        candidates.push((mtime_ms, name, entry.path()));
    }
    candidates.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));

    let mut removed = 0usize;
    for (_, _, path) in candidates
        .into_iter()
        .skip(PLUGIN_PRE_RESTORE_BACKUP_MAX_KEEP)
    {
        fs::remove_file(&path).map_err(|error| {
            format!(
                "Failed to remove old plugin pre-restore backup {}: {error}",
                path.display()
            )
        })?;
        removed += 1;
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------

/// Restore plugin entries from the archive.
///
/// The secrets keys always land. Other plugin content only restores when plugin
/// backup was enabled before the restore; `KeepLocalNewer` additionally skips
/// every conflicting item and asks the next startup to refresh plugin metadata
/// from disk.
pub(crate) fn restore_plugin_entries<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    paths: &PluginPaths,
    plan: &PluginRestorePlan,
    policy: PluginConflictPolicy,
    restore_result: &mut RestoreResult,
) -> Result<(), String> {
    restore_plugin_keys(archive, paths)?;
    if !plan.restores_content() {
        return Ok(());
    }
    let Some(manifest) = plan.manifest.as_ref() else {
        return Ok(());
    };

    let keep_local = policy == PluginConflictPolicy::KeepLocalNewer;
    let conflict_ids: HashSet<&str> = if keep_local {
        plan.conflicts
            .iter()
            .filter(|conflict| conflict.kind == "managed_plugin" || conflict.kind == "local_plugin")
            .map(|conflict| conflict.id.as_str())
            .collect()
    } else {
        HashSet::new()
    };
    // Only npm/GitHub packages live in `plugins/packages`, so only their
    // conflicts may hold back `package.json` / `bun.lock`. A conflicting Git
    // subdirectory plugin is isolated in its own `git-plugins/` directory and
    // must not block restoring the Bun workspace files.
    let mut conflict_packages: Vec<&str> = Vec::new();
    let mut conflict_git_dirs: HashSet<String> = HashSet::new();
    if keep_local {
        for plugin in &manifest.managed_plugins {
            if !conflict_ids.contains(plugin.id.as_str()) {
                continue;
            }
            if plugin.source_type == "git" {
                if let Some(dir_name) = paths
                    .git_plugin_dir(&plugin.package_name)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                {
                    conflict_git_dirs.insert(dir_name);
                }
            } else if matches!(plugin.source_type.as_str(), "npm" | "github") {
                conflict_packages.push(plugin.package_name.as_str());
            }
        }
    }
    // A managed plugin installed after the backup is not in the manifest, so it
    // never contributes to `conflict_packages`. The local workspace files must
    // still be preserved in that case, otherwise the restore overwrites the
    // dependency entry of the newly installed plugin with the older backup.
    let has_packages_conflict = keep_local
        && plan.conflicts.iter().any(|conflict| {
            conflict.kind == "managed_plugin"
                && matches!(conflict.source_type.as_str(), "npm" | "github")
        });
    let skip_auth = keep_local
        && plan
            .conflicts
            .iter()
            .any(|conflict| conflict.kind == "plugin_auth");
    let skip_data = keep_local
        && plan
            .conflicts
            .iter()
            .any(|conflict| conflict.kind == "plugin_data");
    let skip_task_storage = keep_local
        && plan
            .conflicts
            .iter()
            .any(|conflict| conflict.kind == "task_storage");

    let mut warned_slots: HashSet<String> = HashSet::new();

    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("Failed to read plugin zip entry: {error}"))?;
        let name = normalize_restore_entry_name(entry.name());
        if name == PLUGINS_MANIFEST_ZIP_PATH || entry.is_dir() {
            continue;
        }

        if let Some(relative_path) = name.strip_prefix(PLUGINS_PACKAGES_PREFIX) {
            if relative_path.is_empty() {
                continue;
            }
            let relative_path = relative_path.to_string();
            if relative_path == "package.json" {
                if has_packages_conflict {
                    merge_non_conflicting_package_json(
                        &mut entry,
                        paths,
                        &conflict_packages,
                        restore_result,
                    )?;
                } else {
                    write_plugin_entry_to_root(
                        &mut entry,
                        &paths.packages_dir(),
                        &relative_path,
                        restore_result,
                    )?;
                }
                continue;
            }
            if has_packages_conflict && relative_path == "bun.lock" {
                continue;
            }
            if keep_local && package_path_belongs_to_conflict(&relative_path, &conflict_packages) {
                continue;
            }
            write_plugin_entry_to_root(
                &mut entry,
                &paths.packages_dir(),
                &relative_path,
                restore_result,
            )?;
        } else if let Some(relative_path) = name.strip_prefix(PLUGINS_GIT_PLUGINS_PREFIX) {
            if relative_path.is_empty() {
                continue;
            }
            // Git plugin directories are top-level `<slug>-<hash8>` entries;
            // installer temp dirs (`.staging-*` / `.old-*`) are never restored
            // even if a backup carries them.
            let top_dir = relative_path
                .split_once('/')
                .map(|(dir, _)| dir)
                .unwrap_or(relative_path);
            if is_git_plugin_temp_dir_name(top_dir) {
                continue;
            }
            if keep_local && conflict_git_dirs.contains(top_dir) {
                continue;
            }
            write_plugin_entry_to_root(
                &mut entry,
                &paths.git_plugins_dir(),
                relative_path,
                restore_result,
            )?;
        } else if name == PLUGINS_AUTH_ZIP_PATH {
            if skip_auth {
                continue;
            }
            let auth_lock = plugin_store::acquire_auth_file_lock(paths)?;
            let result = write_plugin_entry_atomically(&mut entry, &paths.auth_path());
            drop(auth_lock);
            result?;
            harden_restored_sensitive_file(&paths.auth_path())?;
        } else if let Some(relative_path) = name.strip_prefix(PLUGINS_DATA_PREFIX) {
            if skip_data || relative_path.is_empty() {
                continue;
            }
            write_plugin_entry_to_root(
                &mut entry,
                &paths.data_dir(),
                relative_path,
                restore_result,
            )?;
        } else if let Some(relative_path) = name.strip_prefix(PLUGINS_TASK_STORAGE_PREFIX) {
            if skip_task_storage || relative_path.is_empty() {
                continue;
            }
            write_plugin_entry_to_root(
                &mut entry,
                &paths.task_storage_dir(),
                relative_path,
                restore_result,
            )?;
        } else if let Some(relative_path) = name.strip_prefix(PLUGINS_LOCAL_PREFIX) {
            let Some((slot_id, remainder)) = relative_path.split_once('/') else {
                continue;
            };
            let Some(local) = manifest
                .local_plugins
                .iter()
                .find(|plugin| plugin.slot_id == slot_id)
            else {
                log::warn!(
                    "Skipped plugin archive entry '{}' with an unknown local slot",
                    name
                );
                continue;
            };
            if keep_local && conflict_ids.contains(local.id.as_str()) {
                continue;
            }
            match resolve_local_plugin_target(local) {
                Ok(target) if local.entry_type == "file" => {
                    if write_plugin_entry_atomically(&mut entry, &target).is_err()
                        && warned_slots.insert(slot_id.to_string())
                    {
                        push_plugin_warning(
                            restore_result,
                            format!(
                                "Skipped local plugin '{}': the restore target {} is not writable",
                                local.display_name,
                                target.display()
                            ),
                        );
                    }
                }
                Ok(target) => {
                    if remainder.is_empty() || warned_slots.contains(slot_id) {
                        continue;
                    }
                    match write_plugin_entry_to_root(&mut entry, &target, remainder, restore_result)
                    {
                        Ok(true) => {}
                        // The first skipped file already explained the failure;
                        // skip the rest of this slot instead of emitting one
                        // near-identical warning per file.
                        Ok(false) => {
                            warned_slots.insert(slot_id.to_string());
                        }
                        Err(error) => return Err(error),
                    }
                }
                Err(reason) => {
                    if warned_slots.insert(slot_id.to_string()) {
                        push_plugin_warning(
                            restore_result,
                            format!(
                                "Skipped local plugin '{}' ({}): {}",
                                local.display_name, local.original_path, reason
                            ),
                        );
                    }
                }
            }
        }
    }

    // Whether or not any file was written, the restored SQLite snapshot may
    // describe older plugin versions/manifests than the kept local content.
    // Any skipped conflict therefore requires a metadata refresh on startup.
    if keep_local && !plan.conflicts.is_empty() {
        let flag_path = paths
            .app_data_dir()
            .join(PLUGINS_REFRESH_REQUIRED_FLAG_FILENAME);
        fs::write(&flag_path, b"1").map_err(|error| {
            format!(
                "Failed to write the plugin refresh flag {}: {error}",
                flag_path.display()
            )
        })?;
    }

    Ok(())
}

fn restore_plugin_keys<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    paths: &PluginPaths,
) -> Result<(), String> {
    for (zip_name, target) in [
        (
            format!("{PLUGINS_KEYS_PREFIX}{TASK_SECRETS_KEY_FILE}"),
            paths.task_secrets_key_path(),
        ),
        (
            format!("{PLUGINS_KEYS_PREFIX}{ACCOUNT_REF_KEY_FILE}"),
            paths.account_ref_key_path(),
        ),
    ] {
        let Ok(mut entry) = archive.by_name(&zip_name) else {
            continue;
        };
        write_plugin_entry_atomically(&mut entry, &target)?;
        harden_restored_sensitive_file(&target)?;
    }
    Ok(())
}

fn write_plugin_entry_to_root<R: Read>(
    entry: &mut R,
    root: &Path,
    relative_path: &str,
    restore_result: &mut RestoreResult,
) -> Result<bool, String> {
    let validated = match validate_plugin_relative_path(relative_path) {
        Ok(validated) => validated,
        Err(reason) => {
            push_plugin_warning(
                restore_result,
                format!("Skipped unsafe plugin archive entry '{relative_path}': {reason}"),
            );
            return Ok(false);
        }
    };
    let outpath = root.join(PathBuf::from(&validated));
    if let Err(error) = ensure_safe_parent(&outpath) {
        push_plugin_warning(
            restore_result,
            format!("Skipped plugin file {}: {error}", outpath.display()),
        );
        return Ok(false);
    }
    if path_is_symlink(&outpath) {
        push_plugin_warning(
            restore_result,
            format!(
                "Skipped plugin file {}: the target is a symlink",
                outpath.display()
            ),
        );
        return Ok(false);
    }
    write_entry_streaming(entry, &outpath)?;
    Ok(true)
}

/// Atomic single-file write used for keys, auth state and local plugin files.
fn write_plugin_entry_atomically<R: Read>(entry: &mut R, target: &Path) -> Result<(), String> {
    ensure_safe_parent(target)?;
    if target.exists() && path_is_symlink(target) {
        return Err(format!(
            "Refusing to overwrite a symlink at {}",
            target.display()
        ));
    }
    let parent = target
        .parent()
        .ok_or_else(|| format!("Plugin target {} has no parent directory", target.display()))?;
    let temp_path = parent.join(format!(
        ".ai-toolbox-plugin-restore-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| -> Result<(), String> {
        let mut outfile = File::create(&temp_path).map_err(|error| {
            format!(
                "Failed to create {} while restoring a plugin file: {error}",
                temp_path.display()
            )
        })?;
        std::io::copy(entry, &mut outfile)
            .map_err(|error| format!("Failed to extract a plugin file: {error}"))?;
        outfile
            .sync_all()
            .map_err(|error| format!("Failed to flush restored plugin file: {error}"))?;
        drop(outfile);
        fs::rename(&temp_path, target).map_err(|error| {
            format!(
                "Failed to move restored plugin file into {}: {error}",
                target.display()
            )
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn write_entry_streaming<R: Read>(entry: &mut R, target: &Path) -> Result<(), String> {
    let mut outfile = File::create(target)
        .map_err(|error| format!("Failed to create {}: {error}", target.display()))?;
    std::io::copy(entry, &mut outfile)
        .map_err(|error| format!("Failed to extract {}: {error}", target.display()))?;
    Ok(())
}

fn merge_non_conflicting_package_json<R: Read>(
    entry: &mut R,
    paths: &PluginPaths,
    conflict_packages: &[&str],
    restore_result: &mut RestoreResult,
) -> Result<bool, String> {
    let package_json_path = paths.packages_dir().join("package.json");
    let Ok(local_text) = fs::read_to_string(&package_json_path) else {
        push_plugin_warning(
            restore_result,
            "Kept the local plugin workspace package.json but could not read it; dependency declarations were left untouched"
                .to_string(),
        );
        return Ok(false);
    };
    let Ok(mut local_package) = serde_json::from_str::<serde_json::Value>(&local_text) else {
        push_plugin_warning(
            restore_result,
            "Kept the local plugin workspace package.json because it is not valid JSON".to_string(),
        );
        return Ok(false);
    };
    let mut backup_bytes = Vec::new();
    entry
        .read_to_end(&mut backup_bytes)
        .map_err(|error| format!("Failed to read the backed-up packages/package.json: {error}"))?;
    let Ok(backup_package) = serde_json::from_slice::<serde_json::Value>(&backup_bytes) else {
        push_plugin_warning(
            restore_result,
            "Kept the local plugin workspace package.json because the backup copy is not valid JSON"
                .to_string(),
        );
        return Ok(false);
    };

    let Some(backup_dependencies) = backup_package
        .get("dependencies")
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(false);
    };
    let Some(local_object) = local_package.as_object_mut() else {
        return Ok(false);
    };
    let dependencies = local_object
        .entry("dependencies")
        .or_insert_with(|| serde_json::json!({}));
    let Some(local_dependencies) = dependencies.as_object_mut() else {
        push_plugin_warning(
            restore_result,
            "Kept the local plugin workspace package.json because its dependencies field is not an object"
                .to_string(),
        );
        return Ok(false);
    };
    for (package_name, requirement) in backup_dependencies {
        if conflict_packages
            .iter()
            .any(|conflicting| *conflicting == package_name)
        {
            continue;
        }
        local_dependencies.insert(package_name.clone(), requirement.clone());
    }

    let serialized = serde_json::to_string_pretty(&local_package)
        .map_err(|error| format!("Failed to serialize the merged package.json: {error}"))?;
    write_bytes_atomically(&package_json_path, serialized.as_bytes())?;
    Ok(true)
}

fn write_bytes_atomically(target: &Path, bytes: &[u8]) -> Result<(), String> {
    ensure_safe_parent(target)?;
    let parent = target
        .parent()
        .ok_or_else(|| format!("Plugin target {} has no parent directory", target.display()))?;
    let temp_path = parent.join(format!(
        ".ai-toolbox-plugin-restore-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| -> Result<(), String> {
        fs::write(&temp_path, bytes).map_err(|error| {
            format!(
                "Failed to write {} while restoring plugin data: {error}",
                temp_path.display()
            )
        })?;
        fs::rename(&temp_path, target).map_err(|error| {
            format!(
                "Failed to move restored plugin data into {}: {error}",
                target.display()
            )
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn push_plugin_warning(restore_result: &mut RestoreResult, warning: String) {
    log::warn!("{warning}");
    if !restore_result
        .plugin_warnings
        .iter()
        .any(|item| item == &warning)
    {
        restore_result.plugin_warnings.push(warning);
    }
}

// ---------------------------------------------------------------------------
// Path safety
// ---------------------------------------------------------------------------

fn package_node_modules_dir(paths: &PluginPaths, package_name: &str) -> Option<PathBuf> {
    let mut path = paths.packages_dir().join("node_modules");
    for segment in package_name.split('/') {
        let segment = segment.trim();
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains('\\')
            || segment.contains(':')
            || segment.chars().any(char::is_control)
        {
            return None;
        }
        path.push(segment);
    }
    Some(path)
}

/// Where a managed plugin's content lives on disk, by source type.
///
/// npm/GitHub packages live in `plugins/packages/node_modules/<name>`; Git
/// monorepo subdirectory plugins live in `plugins/git-plugins/<slug>-<hash8>`.
/// Local path plugins, built-in plugins and unknown source types are not
/// managed here and return `None`.
fn managed_plugin_dir(
    paths: &PluginPaths,
    source_type: &str,
    package_name: &str,
) -> Option<PathBuf> {
    match source_type {
        "git" => {
            if package_name.trim().is_empty() {
                return None;
            }
            let directory = paths.git_plugin_dir(package_name);
            if directory.parent() == Some(paths.git_plugins_dir().as_path()) {
                Some(directory)
            } else {
                None
            }
        }
        "npm" | "github" => package_node_modules_dir(paths, package_name),
        _ => None,
    }
}

/// Collect the files of one managed plugin with the same root and walk policy
/// used by both packaging and conflict preflight, so fingerprints always match.
fn collect_managed_plugin_files(
    paths: &PluginPaths,
    source_type: &str,
    package_dir: &Path,
) -> Result<Vec<CollectedFile>, String> {
    if source_type == "git" {
        // `.staging-*` / `.old-*` are installer temp dirs only at the top level
        // of `git-plugins/`. Inside one plugin's root they are normal package
        // content and must stay part of its fingerprint, matching the full
        // `git-plugins/` tree walk.
        let mut policy = git_plugins_walk_policy();
        policy.skip_root_dir = |_| false;
        collect_files(package_dir, &paths.git_plugins_dir(), policy)
    } else {
        collect_files(package_dir, &paths.packages_dir(), packages_walk_policy())
    }
}

fn is_git_plugin_temp_dir_name(name: &str) -> bool {
    name.starts_with(".staging-") || name.starts_with(".old-")
}

fn package_path_belongs_to_conflict(relative_path: &str, conflict_packages: &[&str]) -> bool {
    conflict_packages.iter().any(|package_name| {
        let prefix = format!("node_modules/{package_name}");
        relative_path == prefix || relative_path.starts_with(&format!("{prefix}/"))
    })
}

/// Validate a `/`-separated archive-relative path. Rejects absolute paths,
/// traversal, drive/alternate-stream prefixes and control characters.
fn validate_plugin_relative_path(raw: &str) -> Result<String, String> {
    let normalized = normalize_restore_entry_name(raw);
    if normalized.is_empty() {
        return Err("empty path".to_string());
    }
    if normalized.starts_with('/') {
        return Err("absolute paths are not allowed".to_string());
    }
    let mut segments = Vec::new();
    for raw_segment in normalized.split('/') {
        let segment = raw_segment.trim();
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err("path traversal is not allowed".to_string());
        }
        if segment.contains(':') {
            return Err("drive or alternate-stream prefixes are not allowed".to_string());
        }
        if segment.chars().any(char::is_control) {
            return Err("control characters are not allowed".to_string());
        }
        segments.push(segment.to_string());
    }
    if segments.is_empty() {
        return Err("empty path".to_string());
    }
    Ok(segments.join("/"))
}

fn ensure_safe_parent(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Path {} has no parent directory", path.display()))?;
    ensure_no_symlink_components(parent)?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    Ok(())
}

fn ensure_no_symlink_components(path: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!("path contains a symlink: {}", current.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("Failed to inspect {}: {error}", current.display()));
            }
        }
    }
    Ok(())
}

fn path_contains_symlink(path: &Path) -> bool {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if path_is_symlink(&current) {
            return true;
        }
    }
    false
}

fn path_is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

/// Resolve the restore target of a local path plugin. The portable path wins;
/// the original absolute path is a same-machine fallback. A path that cannot
/// exist on the current OS (e.g. a `C:\...` path on Unix) is rejected.
fn resolve_local_plugin_target(local: &BackedUpLocalPlugin) -> Result<PathBuf, String> {
    let mut last_error = String::new();
    for candidate in [&local.portable_path, &local.original_path] {
        if candidate.trim().is_empty() {
            continue;
        }
        let Some(path) = expand_custom_backup_path(candidate)? else {
            continue;
        };
        if !path_is_reachable_on_current_os(&path) {
            last_error = format!(
                "path '{}' is not reachable on this OS",
                path.to_string_lossy()
            );
            continue;
        }
        return Ok(path);
    }
    if last_error.is_empty() {
        last_error = "the manifest has no usable local path".to_string();
    }
    Err(last_error)
}

fn path_is_reachable_on_current_os(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Filesystem walking / hashing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CollectedFile {
    relative_path: String,
    source_path: PathBuf,
    size: u64,
    mtime_ms: i64,
}

#[derive(Clone, Copy)]
struct WalkPolicy<'a> {
    skip_dir_names: &'a [&'a str],
    /// Skip direct children of the walk root by name (tmp/staging dirs).
    skip_root_dir: fn(&str) -> bool,
    skip_file: fn(&Path) -> bool,
    follow_symlinks: bool,
}

fn packages_walk_policy() -> WalkPolicy<'static> {
    WalkPolicy {
        skip_dir_names: &[".git", ".cache", "cache"],
        skip_root_dir: |_| false,
        skip_file: is_package_skipped_file,
        follow_symlinks: true,
    }
}

/// Git subdirectory plugins are materialised without symlinks, so links are
/// never followed. Installer temp dirs at the top level and `.git` are skipped.
fn git_plugins_walk_policy() -> WalkPolicy<'static> {
    WalkPolicy {
        skip_dir_names: &[".git"],
        skip_root_dir: is_git_plugin_temp_dir_name,
        skip_file: is_plugin_junk_file,
        follow_symlinks: false,
    }
}

fn data_walk_policy() -> WalkPolicy<'static> {
    WalkPolicy {
        skip_dir_names: &[],
        skip_root_dir: |_| false,
        skip_file: is_plugin_junk_file,
        follow_symlinks: false,
    }
}

fn task_storage_walk_policy() -> WalkPolicy<'static> {
    WalkPolicy {
        skip_dir_names: &[],
        skip_root_dir: |_| false,
        skip_file: is_plugin_junk_file,
        follow_symlinks: false,
    }
}

fn local_plugin_walk_policy() -> WalkPolicy<'static> {
    WalkPolicy {
        skip_dir_names: &[".git", "node_modules", ".cache", "cache", "target"],
        skip_root_dir: |_| false,
        skip_file: is_plugin_junk_file,
        follow_symlinks: false,
    }
}

fn is_plugin_junk_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name == ".DS_Store" || name.starts_with("._") || name.ends_with(".tmp")
}

fn is_package_skipped_file(path: &Path) -> bool {
    is_plugin_junk_file(path)
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".broken"))
}

/// Walk `root`, mirroring what the plugin system treats as restorable files.
///
/// Symlinks are followed only in `packages/`, and only when their canonical
/// target stays inside `containment_root` (the archive root for that section).
/// Cycle detection uses the canonical path of the *current ancestor chain*, not
/// a global visited set: Bun's layout stores the real package under
/// `node_modules/.bun/<pkg>@<ver>/node_modules/<pkg>` and links
/// `node_modules/<pkg>` to it, so the same canonical directory is legitimately
/// reachable through several paths and must be archived at each of them.
/// Outside/broken links are skipped with a warning.
fn collect_files(
    root: &Path,
    containment_root: &Path,
    policy: WalkPolicy<'_>,
) -> Result<Vec<CollectedFile>, String> {
    let mut files = Vec::new();
    if !root.is_dir() {
        return Ok(files);
    }
    let canonical_root =
        fs::canonicalize(containment_root).unwrap_or_else(|_| containment_root.to_path_buf());
    let mut ancestors = Vec::new();
    if let Ok(canonical_self) = fs::canonicalize(root) {
        ancestors.push(canonical_self);
    }
    walk_collect(
        root,
        "",
        &canonical_root,
        policy,
        &mut ancestors,
        &mut files,
    )?;
    files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(files)
}

fn walk_collect(
    directory: &Path,
    relative_prefix: &str,
    canonical_root: &Path,
    policy: WalkPolicy<'_>,
    ancestors: &mut Vec<PathBuf>,
    files: &mut Vec<CollectedFile>,
) -> Result<(), String> {
    let read_dir = match fs::read_dir(directory) {
        Ok(read_dir) => read_dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Failed to read plugin directory {}: {error}",
                directory.display()
            ))
        }
    };
    let mut entries: Vec<fs::DirEntry> = Vec::new();
    for entry in read_dir {
        match entry {
            Ok(entry) => entries.push(entry),
            Err(error) => log::warn!(
                "Skipped unreadable entry in plugin directory {}: {error}",
                directory.display()
            ),
        }
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                log::warn!("Skipped plugin entry {}: {error}", path.display());
                continue;
            }
        };

        if file_type.is_symlink() {
            if !policy.follow_symlinks {
                continue;
            }
            let canonical = match fs::canonicalize(&path) {
                Ok(canonical) => canonical,
                Err(error) => {
                    log::warn!("Skipped broken plugin symlink {}: {error}", path.display());
                    continue;
                }
            };
            if !canonical.starts_with(canonical_root) {
                log::warn!(
                    "Skipped plugin symlink {} pointing outside {}",
                    path.display(),
                    canonical_root.display()
                );
                continue;
            }
            if canonical.is_dir() {
                if ancestors.iter().any(|ancestor| ancestor == &canonical) {
                    log::warn!("Skipped plugin symlink cycle at {}", path.display());
                    continue;
                }
                let relative = join_relative_path(relative_prefix, &file_name_string(&path));
                ancestors.push(canonical);
                let result =
                    walk_collect(&path, &relative, canonical_root, policy, ancestors, files);
                ancestors.pop();
                result?;
            } else if canonical.is_file() {
                push_collected_file(&path, relative_prefix, files)?;
            }
            continue;
        }

        if file_type.is_dir() {
            let name = file_name_string(&path);
            if policy.skip_dir_names.contains(&name.as_str()) {
                continue;
            }
            if relative_prefix.is_empty() && (policy.skip_root_dir)(&name) {
                continue;
            }
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if ancestors.iter().any(|ancestor| ancestor == &canonical) {
                continue;
            }
            let relative = join_relative_path(relative_prefix, &name);
            ancestors.push(canonical);
            let result = walk_collect(&path, &relative, canonical_root, policy, ancestors, files);
            ancestors.pop();
            result?;
        } else if file_type.is_file() {
            if (policy.skip_file)(&path) {
                continue;
            }
            push_collected_file(&path, relative_prefix, files)?;
        }
    }
    Ok(())
}

fn push_collected_file(
    path: &Path,
    relative_prefix: &str,
    files: &mut Vec<CollectedFile>,
) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Failed to inspect plugin file {}: {error}", path.display()))?;
    files.push(CollectedFile {
        relative_path: join_relative_path(relative_prefix, &file_name_string(path)),
        source_path: path.to_path_buf(),
        size: metadata.len(),
        mtime_ms: metadata.modified().ok().map(system_time_to_ms).unwrap_or(0),
    });
    Ok(())
}

fn join_relative_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

fn file_name_string(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn fingerprint_files(files: &[CollectedFile]) -> Result<(String, i64), String> {
    let mut hasher = Sha256::new();
    let mut latest_mtime_ms = 0i64;
    let mut buffer = vec![0u8; 64 * 1024];
    for file in files {
        hasher.update(file.relative_path.as_bytes());
        hasher.update([0u8]);
        hasher.update(file.size.to_le_bytes());
        let mut source = File::open(&file.source_path).map_err(|error| {
            format!(
                "Failed to read plugin file {} for hashing: {error}",
                file.source_path.display()
            )
        })?;
        loop {
            let read = source.read(&mut buffer).map_err(|error| {
                format!(
                    "Failed to read plugin file {} for hashing: {error}",
                    file.source_path.display()
                )
            })?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        latest_mtime_ms = latest_mtime_ms.max(file.mtime_ms);
    }
    Ok((hex::encode(hasher.finalize()), latest_mtime_ms))
}

fn section_fingerprint(
    files: &[CollectedFile],
) -> Result<Option<BackedUpSectionFingerprint>, String> {
    if files.is_empty() {
        return Ok(None);
    }
    let (content_hash, latest_mtime_ms) = fingerprint_files(files)?;
    Ok(Some(BackedUpSectionFingerprint {
        content_hash,
        latest_mtime_ms,
        file_count: files.len() as u64,
        total_bytes: files.iter().map(|file| file.size).sum(),
    }))
}

fn fingerprint_single_file(path: &Path) -> Result<Option<BackedUpSectionFingerprint>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(path)
        .map_err(|error| format!("Failed to read {} for hashing: {error}", path.display()))?;
    Ok(Some(BackedUpSectionFingerprint {
        content_hash: sha256_bytes(&bytes),
        latest_mtime_ms: file_mtime_ms(path).unwrap_or(0),
        file_count: 1,
        total_bytes: bytes.len() as u64,
    }))
}

fn read_package_json_version(package_json_path: &Path) -> Option<String> {
    let text = fs::read_to_string(package_json_path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .map(str::to_string)
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn file_mtime_ms(path: &Path) -> Option<i64> {
    fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .map(system_time_to_ms)
}

fn system_time_to_ms(time: std::time::SystemTime) -> i64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn random_hex(byte_count: usize) -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut bytes = vec![0u8; byte_count];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Secure random generation failed".to_string())?;
    Ok(hex::encode(bytes))
}

// ---------------------------------------------------------------------------
// Zip helpers
// ---------------------------------------------------------------------------

fn add_file_to_backup_zip<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    source_path: &Path,
    zip_path: &str,
    options: SimpleFileOptions,
    added_zip_directories: &mut HashSet<String>,
) -> Result<(), String> {
    let mut source = File::open(source_path)
        .map_err(|error| format!("Failed to open {}: {error}", source_path.display()))?;
    add_entry_to_zip(zip, zip_path, &mut source, options, added_zip_directories)
}

fn add_bytes_to_backup_zip<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    zip_path: &str,
    bytes: &[u8],
    options: SimpleFileOptions,
    added_zip_directories: &mut HashSet<String>,
) -> Result<(), String> {
    let mut cursor = std::io::Cursor::new(bytes);
    add_entry_to_zip(zip, zip_path, &mut cursor, options, added_zip_directories)
}

fn add_entry_to_zip<W: Write + Seek, R: Read>(
    zip: &mut ZipWriter<W>,
    zip_path: &str,
    source: &mut R,
    options: SimpleFileOptions,
    added_zip_directories: &mut HashSet<String>,
) -> Result<(), String> {
    if let Some(parent) = zip_path.rsplit_once('/').map(|(parent, _)| parent) {
        add_directory_entry_once(zip, added_zip_directories, parent, options)?;
    }
    zip.start_file(zip_path, options)
        .map_err(|error| format!("Failed to start {zip_path} in the backup zip: {error}"))?;
    std::io::copy(source, zip)
        .map_err(|error| format!("Failed to write {zip_path} to the backup zip: {error}"))?;
    Ok(())
}

fn write_files_to_backup_zip<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    files: &[CollectedFile],
    zip_prefix: &str,
    options: SimpleFileOptions,
    added_zip_directories: &mut HashSet<String>,
) -> Result<(), String> {
    if files.is_empty() {
        return Ok(());
    }
    let normalized_prefix = zip_prefix.trim_end_matches('/');
    add_directory_entry_once(zip, added_zip_directories, normalized_prefix, options)?;
    for file in files {
        let zip_path = format!("{normalized_prefix}/{}", file.relative_path);
        let mut source = File::open(&file.source_path).map_err(|error| {
            format!(
                "Failed to open plugin file {}: {error}",
                file.source_path.display()
            )
        })?;
        zip.start_file(&zip_path, options)
            .map_err(|error| format!("Failed to start {zip_path} in the backup zip: {error}"))?;
        std::io::copy(&mut source, zip)
            .map_err(|error| format!("Failed to write {zip_path} to the backup zip: {error}"))?;
    }
    Ok(())
}

fn add_directory_entry_once<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    added_zip_directories: &mut HashSet<String>,
    zip_path: &str,
    options: SimpleFileOptions,
) -> Result<(), String> {
    let normalized = format!("{}/", zip_path.trim_end_matches('/'));
    if !added_zip_directories.insert(normalized.clone()) {
        return Ok(());
    }
    zip.add_directory(normalized, options)
        .map_err(|error| format!("Failed to add plugin directory {zip_path}: {error}"))
}

fn read_entry_bytes<R: Read>(entry: &mut R, context: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    entry
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Failed to read {context}: {error}"))?;
    Ok(bytes)
}

fn zip_entry_matches_file<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    zip_path: &str,
    local_path: &Path,
) -> bool {
    let Ok(mut entry) = archive.by_name(zip_path) else {
        return false;
    };
    let Ok(backup_bytes) = read_entry_bytes(&mut entry, zip_path) else {
        return false;
    };
    let Ok(local_bytes) = fs::read(local_path) else {
        return false;
    };
    backup_bytes == local_bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::Duration;
    use zip::{ZipArchive, ZipWriter};

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn set_file_mtime(path: &Path, millis: i64) {
        let time = std::time::UNIX_EPOCH + Duration::from_millis(millis.max(0) as u64);
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn installed_plugin(
        id: &str,
        package_name: &str,
        source_type: &str,
        local_path: &str,
    ) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: id.to_string(),
            spec: package_name.to_string(),
            package_name: package_name.to_string(),
            display_name: format!("{id} display"),
            version: "1.0.0".to_string(),
            enabled: true,
            source_type: source_type.to_string(),
            local_path: local_path.to_string(),
            ..Default::default()
        }
    }

    fn seed_plugin_record(db: &SqliteDbState, record: &InstalledPluginRecord) {
        plugin_store::upsert_installed_plugin(db, record).unwrap();
    }

    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut buffer);
            let options = SimpleFileOptions::default();
            for (name, bytes) in entries {
                zip.start_file(*name, options).unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
        }
        buffer.into_inner()
    }

    fn zip_file_names(bytes: &[u8]) -> Vec<String> {
        let archive = ZipArchive::new(Cursor::new(bytes.to_vec())).unwrap();
        archive
            .file_names()
            .filter(|name| !name.ends_with('/'))
            .map(str::to_string)
            .collect()
    }

    fn build_plugins_zip(
        paths: &PluginPaths,
        db: &SqliteDbState,
        include_plugins_content: bool,
    ) -> (Vec<u8>, PluginsBackupManifest) {
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut buffer);
            let options = SimpleFileOptions::default();
            let mut added_directories = HashSet::new();
            write_plugins_to_backup_zip(
                &mut zip,
                paths,
                db,
                include_plugins_content,
                options,
                &mut added_directories,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let bytes = buffer.into_inner();
        let mut archive = ZipArchive::new(Cursor::new(bytes.clone())).unwrap();
        let manifest = read_plugins_manifest_from_archive(&mut archive)
            .unwrap()
            .expect("manifest is always written");
        (bytes, manifest)
    }

    fn local_plugin_source(root: &Path) -> PathBuf {
        let source = root.join("local-plugin");
        write_file(
            &source.join("package.json"),
            br#"{"name":"local-demo","version":"3.1.0"}"#,
        );
        write_file(
            &source.join("src").join("index.ts"),
            b"export const demo = 1;",
        );
        write_file(
            &source.join("dist").join("out.js"),
            b"console.log('built');",
        );
        write_file(
            &source.join("node_modules").join("dep").join("index.js"),
            b"dep",
        );
        write_file(&source.join(".git").join("HEAD"), b"ref: refs/heads/main");
        write_file(&source.join("target").join("blob.bin"), b"target");
        write_file(&source.join(".DS_Store"), b"junk");
        source
    }

    #[test]
    fn packaging_with_plugins_enabled_carries_content_and_skips_runtime_caches() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        write_file(&paths.task_secrets_key_path(), b"task-secrets-key");
        write_file(&paths.account_ref_key_path(), b"account-ref-key");
        write_file(&paths.auth_path(), br#"{"demo":{}}"#);
        write_file(
            &paths.packages_dir().join("package.json"),
            br#"{"dependencies":{"@scope/demo":"1.2.3"}}"#,
        );
        write_file(&paths.packages_dir().join("bun.lock"), b"lock");
        write_file(
            &paths
                .packages_dir()
                .join("node_modules")
                .join("@scope")
                .join("demo")
                .join("package.json"),
            br#"{"name":"@scope/demo","version":"1.2.3"}"#,
        );
        write_file(
            &paths
                .packages_dir()
                .join("node_modules")
                .join("@scope")
                .join("demo")
                .join("index.js"),
            b"module.exports = 1;",
        );
        write_file(
            &paths
                .packages_dir()
                .join("node_modules")
                .join("@scope")
                .join("demo")
                .join(".cache")
                .join("skip.bin"),
            b"cache",
        );
        write_file(
            &paths
                .packages_dir()
                .join("node_modules")
                .join("@scope")
                .join("demo")
                .join("junk.tmp"),
            b"tmp",
        );
        write_file(&paths.packages_dir().join(".git").join("config"), b"git");
        write_file(&paths.packages_dir().join("cache").join("data"), b"cache");
        write_file(&paths.data_dir().join("kv.json"), b"{}");
        write_file(&paths.data_dir().join("._junk"), b"junk");
        write_file(&paths.data_dir().join("sub").join("file.txt"), b"data");
        write_file(&paths.task_storage_dir().join("a.enc"), b"enc");
        write_file(&paths.task_storage_dir().join("b.tmp"), b"tmp");
        write_file(&paths.task_storage_dir().join(".DS_Store"), b"junk");

        // Runtime state that must never be packaged.
        for relative in [
            "runtimes/bun/bun.exe",
            "runtime-host/host.js",
            "cache/npm-meta.json",
            "test-runs/2026-01-01.jsonl",
            "checkin-runs/2026-01-01.jsonl",
            "task-runs/abc.jsonl",
            "webview-profiles/x/data",
            "antigravity-login-stash.json",
            "plugin-auth.json.lock",
            "extension-grants.json",
            "extension-process-grants.json",
        ] {
            write_file(&paths.root().join(relative), b"runtime");
        }

        let local_source = local_plugin_source(root.path());
        seed_plugin_record(&db, &installed_plugin("demo", "@scope/demo", "npm", ""));
        seed_plugin_record(
            &db,
            &installed_plugin(
                "local-demo",
                "local-demo",
                "local",
                &local_source.to_string_lossy(),
            ),
        );

        let (bytes, manifest) = build_plugins_zip(&paths, &db, true);
        let names = zip_file_names(&bytes);

        for expected in [
            "plugins/keys/task-secrets.key",
            "plugins/keys/account-ref.key",
            "plugins/auth/plugin-auth.json",
            "plugins/packages/package.json",
            "plugins/packages/bun.lock",
            "plugins/packages/node_modules/@scope/demo/package.json",
            "plugins/packages/node_modules/@scope/demo/index.js",
            "plugins/data/kv.json",
            "plugins/data/sub/file.txt",
            "plugins/task-storage/a.enc",
            "plugins/manifest.json",
        ] {
            assert!(
                names.iter().any(|name| name == expected),
                "missing {expected} in {names:?}"
            );
        }
        let local_prefix = "plugins/local/";
        assert!(
            names
                .iter()
                .any(|name| name.starts_with(local_prefix) && name.ends_with("package.json")),
            "local plugin manifest missing in {names:?}"
        );
        assert!(names.iter().any(|name| name.ends_with("/src/index.ts")));
        assert!(names.iter().any(|name| name.ends_with("/dist/out.js")));

        for excluded in [
            ".cache",
            ".git",
            "cache/",
            "junk.tmp",
            "b.tmp",
            ".DS_Store",
            "runtimes/bun",
            "runtime-host",
            "test-runs",
            "checkin-runs",
            "task-runs",
            "webview-profiles",
            "antigravity-login-stash.json",
            "plugin-auth.json.lock",
            "extension-grants.json",
            "extension-process-grants.json",
            "node_modules/dep",
            "/target/",
        ] {
            assert!(
                !names.iter().any(|name| name.contains(excluded)),
                "unexpected {excluded} in {names:?}"
            );
        }

        assert!(manifest.plugins_content_included);
        assert_eq!(manifest.managed_plugins.len(), 1);
        assert_eq!(manifest.managed_plugins[0].package_name, "@scope/demo");
        assert_eq!(manifest.managed_plugins[0].version, "1.2.3");
        assert_eq!(manifest.managed_plugins[0].content_hash.len(), 64);
        assert_eq!(manifest.local_plugins.len(), 1);
        let local = &manifest.local_plugins[0];
        assert_eq!(local.entry_type, "directory");
        assert_eq!(local.version, "3.1.0");
        assert_eq!(local.content_hash.len(), 64);
        assert!(!local.portable_path.is_empty());
        assert_eq!(local.original_path, local_source.to_string_lossy());
        assert!(manifest.sections.auth.is_some());
        assert!(manifest.sections.packages.is_some());
        assert!(manifest.sections.data.is_some());
        assert!(manifest.sections.task_storage.is_some());
    }

    #[test]
    fn packaging_with_plugins_disabled_writes_only_keys_and_manifest() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        write_file(&paths.task_secrets_key_path(), b"task-secrets-key");
        write_file(&paths.account_ref_key_path(), b"account-ref-key");
        write_file(&paths.auth_path(), br#"{"demo":{}}"#);
        write_file(&paths.packages_dir().join("package.json"), b"{}");
        write_file(&paths.data_dir().join("kv.json"), b"{}");
        write_file(&paths.task_storage_dir().join("a.enc"), b"enc");

        let (bytes, manifest) = build_plugins_zip(&paths, &db, false);
        let mut names = zip_file_names(&bytes);
        names.sort();

        let mut expected = vec![
            "plugins/keys/task-secrets.key".to_string(),
            "plugins/keys/account-ref.key".to_string(),
            "plugins/manifest.json".to_string(),
        ];
        expected.sort();
        assert_eq!(names, expected);
        assert!(!manifest.plugins_content_included);
        assert!(manifest.managed_plugins.is_empty());
        assert!(manifest.local_plugins.is_empty());
        assert_eq!(manifest.sections, PluginsBackupSections::default());
    }

    #[test]
    fn conflict_detection_uses_content_version_and_mtime() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        let packages_dir = paths.packages_dir().join("node_modules");
        let package = |name: &str, version: &str| -> PathBuf {
            let dir = packages_dir.join(name);
            write_file(
                &dir.join("package.json"),
                format!(r#"{{"name":"{name}","version":"{version}"}}"#).as_bytes(),
            );
            write_file(&dir.join("index.js"), b"content");
            dir
        };
        let identical_dir = package("pkg-identical", "1.0.0");
        let _version_dir = package("pkg-version", "2.0.0");
        let mtime_dir = package("pkg-mtime", "1.0.0");
        let _older_dir = package("pkg-older", "1.0.0");
        let _extra_dir = package("pkg-extra", "1.0.0");
        write_file(&paths.data_dir().join("state.bin"), b"local-data");

        let local_source = root.path().join("local-source");
        write_file(
            &local_source.join("package.json"),
            br#"{"name":"local-demo","version":"2.0.0"}"#,
        );
        write_file(&local_source.join("index.ts"), b"local");

        let identical_files = collect_files(
            &identical_dir,
            &paths.packages_dir(),
            packages_walk_policy(),
        )
        .unwrap();
        let (identical_hash, identical_mtime) = fingerprint_files(&identical_files).unwrap();
        let mut mtime_manifest_files =
            collect_files(&mtime_dir, &paths.packages_dir(), packages_walk_policy()).unwrap();
        set_file_mtime(&mtime_dir.join("index.js"), 2_000_000_000_000);
        for file in mtime_manifest_files.iter_mut() {
            if file.relative_path == "index.js" {
                file.mtime_ms = 2_000_000_000_000;
            }
        }
        let (_, mtime_local_mtime) = fingerprint_files(&mtime_manifest_files).unwrap();

        let manifest = PluginsBackupManifest {
            version: 1,
            created_at_ms: 1_000,
            plugins_content_included: true,
            managed_plugins: vec![
                BackedUpManagedPlugin {
                    id: "pkg-identical".into(),
                    package_name: "pkg-identical".into(),
                    display_name: "Identical".into(),
                    source_type: "npm".into(),
                    version: "1.0.0".into(),
                    content_hash: identical_hash,
                    latest_mtime_ms: identical_mtime,
                },
                BackedUpManagedPlugin {
                    id: "pkg-version".into(),
                    package_name: "pkg-version".into(),
                    display_name: "Version".into(),
                    source_type: "npm".into(),
                    version: "1.0.0".into(),
                    content_hash: "stale".into(),
                    latest_mtime_ms: 1_000,
                },
                BackedUpManagedPlugin {
                    id: "pkg-mtime".into(),
                    package_name: "pkg-mtime".into(),
                    display_name: "Mtime".into(),
                    source_type: "npm".into(),
                    version: "1.0.0".into(),
                    content_hash: "stale".into(),
                    latest_mtime_ms: 1_000,
                },
                BackedUpManagedPlugin {
                    id: "pkg-older".into(),
                    package_name: "pkg-older".into(),
                    display_name: "Older".into(),
                    source_type: "npm".into(),
                    version: "2.0.0".into(),
                    content_hash: "stale".into(),
                    latest_mtime_ms: 1_000,
                },
            ],
            local_plugins: vec![BackedUpLocalPlugin {
                id: "local-source".into(),
                slot_id: "local-00-aaaaaaaa".into(),
                display_name: "Local source".into(),
                entry_type: "directory".into(),
                file_name: "local-source".into(),
                portable_path: normalize_backup_custom_entry_path_string(&local_source),
                original_path: local_source.to_string_lossy().to_string(),
                version: "1.0.0".into(),
                content_hash: "stale".into(),
                latest_mtime_ms: 1_000,
            }],
            sections: PluginsBackupSections {
                data: Some(BackedUpSectionFingerprint {
                    content_hash: "stale".into(),
                    latest_mtime_ms: 1_000,
                    file_count: 1,
                    total_bytes: 1,
                }),
                ..Default::default()
            },
        };

        for (id, package_name) in [
            ("pkg-identical", "pkg-identical"),
            ("pkg-version", "pkg-version"),
            ("pkg-mtime", "pkg-mtime"),
            ("pkg-older", "pkg-older"),
        ] {
            seed_plugin_record(&db, &installed_plugin(id, package_name, "npm", ""));
        }
        seed_plugin_record(&db, &installed_plugin("pkg-extra", "pkg-extra", "npm", ""));

        let conflicts = inspect_plugin_restore_conflicts(&paths, &db, &manifest).unwrap();
        let ids: Vec<&str> = conflicts.iter().map(|item| item.id.as_str()).collect();
        assert!(ids.contains(&"pkg-version"), "{ids:?}");
        assert!(ids.contains(&"pkg-mtime"), "{ids:?}");
        assert!(ids.contains(&"pkg-extra"), "{ids:?}");
        assert!(ids.contains(&"local-source"), "{ids:?}");
        assert!(ids.contains(&"plugin-data"), "{ids:?}");
        assert!(!ids.contains(&"pkg-identical"), "{ids:?}");
        assert!(!ids.contains(&"pkg-older"), "{ids:?}");

        let version_conflict = conflicts
            .iter()
            .find(|item| item.id == "pkg-version")
            .unwrap();
        assert_eq!(version_conflict.kind, "managed_plugin");
        assert_eq!(version_conflict.local_version.as_deref(), Some("2.0.0"));
        assert_eq!(version_conflict.backup_version.as_deref(), Some("1.0.0"));
        let extra_conflict = conflicts
            .iter()
            .find(|item| item.id == "pkg-extra")
            .unwrap();
        assert!(extra_conflict.backup_version.is_none());
        assert_eq!(
            extra_conflict.backup_modified_ms,
            Some(manifest.created_at_ms)
        );
        let mtime_conflict = conflicts
            .iter()
            .find(|item| item.id == "pkg-mtime")
            .unwrap();
        assert_eq!(mtime_conflict.local_modified_ms, Some(mtime_local_mtime));
    }

    #[test]
    fn keep_local_newer_skips_conflicts_and_marks_plugins_for_refresh() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let local_target = root.path().join("local-target");
        write_file(&local_target.join("index.ts"), b"local-source");

        write_file(
            &paths
                .packages_dir()
                .join("node_modules")
                .join("conflict-plugin")
                .join("index.js"),
            b"local-conflict",
        );
        write_file(
            &paths.packages_dir().join("package.json"),
            br#"{"dependencies":{"conflict-plugin":"9.0.0"}}"#,
        );
        write_file(&paths.packages_dir().join("bun.lock"), b"local-lock");
        write_file(&paths.data_dir().join("state.txt"), b"local-data");

        let manifest = PluginsBackupManifest {
            version: 1,
            created_at_ms: 1_000,
            plugins_content_included: true,
            managed_plugins: vec![
                BackedUpManagedPlugin {
                    id: "conflict-id".into(),
                    package_name: "conflict-plugin".into(),
                    display_name: "Conflict".into(),
                    source_type: "npm".into(),
                    version: "1.0.0".into(),
                    content_hash: "stale".into(),
                    latest_mtime_ms: 1_000,
                },
                BackedUpManagedPlugin {
                    id: "new-id".into(),
                    package_name: "new-plugin".into(),
                    display_name: "New".into(),
                    source_type: "npm".into(),
                    version: "1.0.0".into(),
                    content_hash: "anything".into(),
                    latest_mtime_ms: 1_000,
                },
            ],
            local_plugins: vec![BackedUpLocalPlugin {
                id: "local-id".into(),
                slot_id: "local-00-bbbbbbbb".into(),
                display_name: "Local".into(),
                entry_type: "directory".into(),
                file_name: "local-target".into(),
                portable_path: normalize_backup_custom_entry_path_string(&local_target),
                original_path: local_target.to_string_lossy().to_string(),
                version: "1.0.0".into(),
                content_hash: "stale".into(),
                latest_mtime_ms: 1_000,
            }],
            sections: PluginsBackupSections::default(),
        };
        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(manifest),
            conflicts: vec![
                PluginConflictItem {
                    kind: "managed_plugin".into(),
                    id: "conflict-id".into(),
                    name: "Conflict".into(),
                    source_type: "npm".into(),
                    local_version: Some("9.0.0".into()),
                    backup_version: Some("1.0.0".into()),
                    local_modified_ms: Some(2_000),
                    backup_modified_ms: Some(1_000),
                    target_path: None,
                },
                PluginConflictItem {
                    kind: "local_plugin".into(),
                    id: "local-id".into(),
                    name: "Local".into(),
                    source_type: "local".into(),
                    local_version: Some("2.0.0".into()),
                    backup_version: Some("1.0.0".into()),
                    local_modified_ms: Some(2_000),
                    backup_modified_ms: Some(1_000),
                    target_path: None,
                },
                PluginConflictItem {
                    kind: "plugin_data".into(),
                    id: "plugin-data".into(),
                    name: "Plugin private data".into(),
                    source_type: "data".into(),
                    local_version: None,
                    backup_version: None,
                    local_modified_ms: Some(2_000),
                    backup_modified_ms: Some(1_000),
                    target_path: None,
                },
            ],
        };
        let bytes = build_zip(&[
            (
                "plugins/packages/node_modules/conflict-plugin/index.js",
                b"backup-conflict",
            ),
            (
                "plugins/packages/node_modules/new-plugin/index.js",
                b"backup-new",
            ),
            (
                "plugins/packages/package.json",
                br#"{"dependencies":{"conflict-plugin":"1.0.0","new-plugin":"1.0.0"}}"#,
            ),
            ("plugins/packages/bun.lock", b"backup-lock"),
            ("plugins/data/state.txt", b"backup-data"),
            ("plugins/local/local-00-bbbbbbbb/index.ts", b"backup-local"),
        ]);
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut result = RestoreResult::default();

        restore_plugin_entries(
            &mut archive,
            &paths,
            &plan,
            PluginConflictPolicy::KeepLocalNewer,
            &mut result,
        )
        .unwrap();

        assert_eq!(
            fs::read_to_string(
                paths
                    .packages_dir()
                    .join("node_modules")
                    .join("conflict-plugin")
                    .join("index.js")
            )
            .unwrap(),
            "local-conflict"
        );
        assert_eq!(
            fs::read_to_string(
                paths
                    .packages_dir()
                    .join("node_modules")
                    .join("new-plugin")
                    .join("index.js")
            )
            .unwrap(),
            "backup-new"
        );
        let package_json: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(paths.packages_dir().join("package.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(package_json["dependencies"]["conflict-plugin"], "9.0.0");
        assert_eq!(package_json["dependencies"]["new-plugin"], "1.0.0");
        assert_eq!(
            fs::read_to_string(paths.packages_dir().join("bun.lock")).unwrap(),
            "local-lock"
        );
        assert_eq!(
            fs::read_to_string(paths.data_dir().join("state.txt")).unwrap(),
            "local-data"
        );
        assert_eq!(
            fs::read_to_string(local_target.join("index.ts")).unwrap(),
            "local-source"
        );
        assert!(paths
            .app_data_dir()
            .join(PLUGINS_REFRESH_REQUIRED_FLAG_FILENAME)
            .exists());
        assert!(
            result.plugin_warnings.is_empty(),
            "{:?}",
            result.plugin_warnings
        );
    }

    #[test]
    fn keep_local_newer_with_only_skipped_conflicts_still_writes_refresh_flag() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        write_file(
            &paths
                .packages_dir()
                .join("node_modules")
                .join("conflict-plugin")
                .join("index.js"),
            b"local-conflict",
        );

        let manifest = PluginsBackupManifest {
            version: 1,
            created_at_ms: 1_000,
            plugins_content_included: true,
            managed_plugins: vec![BackedUpManagedPlugin {
                id: "conflict-id".into(),
                package_name: "conflict-plugin".into(),
                display_name: "Conflict".into(),
                source_type: "npm".into(),
                version: "1.0.0".into(),
                content_hash: "stale".into(),
                latest_mtime_ms: 1_000,
            }],
            ..Default::default()
        };
        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(manifest),
            conflicts: vec![PluginConflictItem {
                kind: "managed_plugin".into(),
                id: "conflict-id".into(),
                name: "Conflict".into(),
                source_type: "npm".into(),
                local_version: Some("9.0.0".into()),
                backup_version: Some("1.0.0".into()),
                local_modified_ms: Some(2_000),
                backup_modified_ms: Some(1_000),
                target_path: None,
            }],
        };
        let bytes = build_zip(&[(
            "plugins/packages/node_modules/conflict-plugin/index.js",
            b"backup-conflict",
        )]);
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut result = RestoreResult::default();

        restore_plugin_entries(
            &mut archive,
            &paths,
            &plan,
            PluginConflictPolicy::KeepLocalNewer,
            &mut result,
        )
        .unwrap();

        // The whole archive belonged to the skipped conflict, so nothing was
        // written; the restored SQLite snapshot still needs a refresh.
        assert_eq!(
            fs::read_to_string(
                paths
                    .packages_dir()
                    .join("node_modules")
                    .join("conflict-plugin")
                    .join("index.js")
            )
            .unwrap(),
            "local-conflict"
        );
        assert!(paths
            .app_data_dir()
            .join(PLUGINS_REFRESH_REQUIRED_FLAG_FILENAME)
            .exists());
    }

    #[test]
    fn keep_local_newer_preserves_workspace_files_for_locally_installed_extra_plugin() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        write_file(
            &paths
                .packages_dir()
                .join("node_modules")
                .join("extra-plugin")
                .join("index.js"),
            b"local-extra",
        );
        write_file(
            &paths.packages_dir().join("package.json"),
            br#"{"dependencies":{"extra-plugin":"9.0.0","keep-me":"2.0.0"}}"#,
        );
        write_file(&paths.packages_dir().join("bun.lock"), b"local-lock");

        // The backup predates `extra-plugin`, so neither its manifest nor its
        // workspace files mention it.
        let manifest = PluginsBackupManifest {
            version: 1,
            created_at_ms: 1_000,
            plugins_content_included: true,
            managed_plugins: vec![BackedUpManagedPlugin {
                id: "old-id".into(),
                package_name: "old-plugin".into(),
                display_name: "Old".into(),
                source_type: "npm".into(),
                version: "1.0.0".into(),
                content_hash: "anything".into(),
                latest_mtime_ms: 1_000,
            }],
            ..Default::default()
        };
        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(manifest),
            conflicts: vec![PluginConflictItem {
                kind: "managed_plugin".into(),
                id: "extra-id".into(),
                name: "Extra".into(),
                source_type: "npm".into(),
                local_version: Some("9.0.0".into()),
                backup_version: None,
                local_modified_ms: Some(2_000),
                backup_modified_ms: Some(1_000),
                target_path: None,
            }],
        };
        let bytes = build_zip(&[
            (
                "plugins/packages/node_modules/old-plugin/index.js",
                b"backup-old",
            ),
            (
                "plugins/packages/package.json",
                br#"{"dependencies":{"old-plugin":"1.0.0"}}"#,
            ),
            ("plugins/packages/bun.lock", b"backup-lock"),
        ]);
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut result = RestoreResult::default();

        restore_plugin_entries(
            &mut archive,
            &paths,
            &plan,
            PluginConflictPolicy::KeepLocalNewer,
            &mut result,
        )
        .unwrap();

        let package_json: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(paths.packages_dir().join("package.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(package_json["dependencies"]["extra-plugin"], "9.0.0");
        assert_eq!(package_json["dependencies"]["keep-me"], "2.0.0");
        assert_eq!(package_json["dependencies"]["old-plugin"], "1.0.0");
        assert_eq!(
            fs::read_to_string(
                paths
                    .packages_dir()
                    .join("node_modules")
                    .join("extra-plugin")
                    .join("index.js")
            )
            .unwrap(),
            "local-extra"
        );
        assert_eq!(
            fs::read_to_string(paths.packages_dir().join("bun.lock")).unwrap(),
            "local-lock"
        );
        assert_eq!(
            fs::read_to_string(
                paths
                    .packages_dir()
                    .join("node_modules")
                    .join("old-plugin")
                    .join("index.js")
            )
            .unwrap(),
            "backup-old"
        );
        assert!(paths
            .app_data_dir()
            .join(PLUGINS_REFRESH_REQUIRED_FLAG_FILENAME)
            .exists());
    }

    fn git_plugin_fixture_files(directory: &Path, version: &str, index_content: &str) {
        write_file(
            &directory.join("package.json"),
            format!(r#"{{"name":"git-demo","version":"{version}"}}"#).as_bytes(),
        );
        write_file(
            &directory.join("src").join("index.ts"),
            index_content.as_bytes(),
        );
        write_file(
            &directory.join(".ai-toolbox-git.json"),
            br#"{"commitSha":"0123456789abcdef","treeSha":"fedcba9876543210","spec":"https://example.com/repo#:packages/demo","subdir":"packages/demo","installedAt":"2026-12-01T00:00:00Z"}"#,
        );
    }

    fn directory_name(path: &Path) -> String {
        path.file_name().unwrap().to_string_lossy().to_string()
    }

    #[test]
    fn git_plugin_packaging_and_restore_roundtrip_skips_installer_temp_dirs() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path().join("source-appdata"));
        paths.ensure_dirs().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        let git_dir = paths.git_plugin_dir("git-demo");
        git_plugin_fixture_files(&git_dir, "1.2.3", "export const demo = 1;");
        write_file(
            &paths
                .git_plugins_dir()
                .join(".staging-deadbeef")
                .join("package.json"),
            b"staging",
        );
        write_file(
            &paths
                .git_plugins_dir()
                .join(".old-deadbeef")
                .join("package.json"),
            b"old",
        );
        seed_plugin_record(&db, &installed_plugin("git-demo", "git-demo", "git", ""));

        let (bytes, manifest) = build_plugins_zip(&paths, &db, true);
        let names = zip_file_names(&bytes);
        let dir_name = directory_name(&git_dir);

        for expected in [
            format!("plugins/git-plugins/{dir_name}/package.json"),
            format!("plugins/git-plugins/{dir_name}/src/index.ts"),
            format!("plugins/git-plugins/{dir_name}/.ai-toolbox-git.json"),
        ] {
            assert!(
                names.iter().any(|name| name == &expected),
                "missing {expected} in {names:?}"
            );
        }
        assert!(
            !names
                .iter()
                .any(|name| name.contains(".staging-") || name.contains(".old-")),
            "installer temp dirs must not be packaged: {names:?}"
        );
        let git_section = manifest
            .sections
            .git_plugins
            .as_ref()
            .expect("git plugins section fingerprint");
        assert_eq!(git_section.file_count, 3);
        let backed_up_git = manifest
            .managed_plugins
            .iter()
            .find(|plugin| plugin.package_name == "git-demo")
            .expect("git plugin must be recorded as a managed plugin");
        assert_eq!(backed_up_git.source_type, "git");
        assert_eq!(backed_up_git.version, "1.2.3");

        // Restore into a clean app data directory.
        let restored_root = tempfile::tempdir().unwrap();
        let restored_paths = PluginPaths::new(restored_root.path());
        restored_paths.ensure_dirs().unwrap();
        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(manifest),
            conflicts: Vec::new(),
        };
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut result = RestoreResult::default();
        restore_plugin_entries(
            &mut archive,
            &restored_paths,
            &plan,
            PluginConflictPolicy::OverwriteWithBackup,
            &mut result,
        )
        .unwrap();

        let restored_dir = restored_paths.git_plugin_dir("git-demo");
        assert_eq!(
            restored_dir,
            restored_paths.git_plugins_dir().join(&dir_name)
        );
        assert_eq!(
            fs::read_to_string(restored_dir.join("src").join("index.ts")).unwrap(),
            "export const demo = 1;"
        );
        assert!(restored_dir.join("package.json").is_file());
        assert!(restored_dir.join(".ai-toolbox-git.json").is_file());
        assert!(!restored_paths
            .git_plugins_dir()
            .join(".staging-deadbeef")
            .exists());
        assert!(!restored_paths
            .git_plugins_dir()
            .join(".old-deadbeef")
            .exists());
        assert!(
            result.plugin_warnings.is_empty(),
            "{:?}",
            result.plugin_warnings
        );
    }

    #[test]
    fn single_git_plugin_fingerprint_includes_temp_like_dirs_inside_plugin_root() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path().join("source-appdata"));
        paths.ensure_dirs().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        let git_dir = paths.git_plugin_dir("git-demo");
        git_plugin_fixture_files(&git_dir, "1.2.3", "export const demo = 1;");
        write_file(
            &git_dir.join(".staging-inside").join("keep.txt"),
            b"keep-staging",
        );
        write_file(&git_dir.join(".old-inside").join("keep.txt"), b"keep-old");
        seed_plugin_record(&db, &installed_plugin("git-demo", "git-demo", "git", ""));

        let single_files = collect_managed_plugin_files(&paths, "git", &git_dir).unwrap();
        let single_names: Vec<&str> = single_files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        assert_eq!(single_files.len(), 5, "{single_names:?}");
        assert!(
            single_names.contains(&".staging-inside/keep.txt"),
            "{single_names:?}"
        );
        assert!(
            single_names.contains(&".old-inside/keep.txt"),
            "{single_names:?}"
        );
        let (single_hash, _) = fingerprint_files(&single_files).unwrap();

        let (bytes, manifest) = build_plugins_zip(&paths, &db, true);
        let names = zip_file_names(&bytes);
        let dir_name = directory_name(&git_dir);
        for expected in [
            format!("plugins/git-plugins/{dir_name}/.staging-inside/keep.txt"),
            format!("plugins/git-plugins/{dir_name}/.old-inside/keep.txt"),
        ] {
            assert!(
                names.iter().any(|name| name == &expected),
                "missing {expected} in {names:?}"
            );
        }
        let backed_up_git = manifest
            .managed_plugins
            .iter()
            .find(|plugin| plugin.package_name == "git-demo")
            .expect("git plugin must be recorded as a managed plugin");
        assert_eq!(backed_up_git.content_hash, single_hash);
        assert_eq!(
            manifest
                .sections
                .git_plugins
                .as_ref()
                .expect("git plugins section fingerprint")
                .file_count,
            5
        );
    }

    #[test]
    fn keep_local_newer_preserves_newer_git_plugin_and_still_restores_packages() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        let local_git_dir = paths.git_plugin_dir("git-demo");
        git_plugin_fixture_files(&local_git_dir, "2.0.0", "export const demo = 2;");
        seed_plugin_record(&db, &installed_plugin("git-demo", "git-demo", "git", ""));

        write_file(
            &paths.packages_dir().join("package.json"),
            br#"{"dependencies":{"local-only":"1.0.0"}}"#,
        );
        write_file(&paths.packages_dir().join("bun.lock"), b"local-lock");

        let manifest = PluginsBackupManifest {
            version: 1,
            created_at_ms: 1_000,
            plugins_content_included: true,
            managed_plugins: vec![
                BackedUpManagedPlugin {
                    id: "git-demo".into(),
                    package_name: "git-demo".into(),
                    display_name: "Git demo".into(),
                    source_type: "git".into(),
                    version: "1.0.0".into(),
                    content_hash: "stale".into(),
                    latest_mtime_ms: 1_000,
                },
                BackedUpManagedPlugin {
                    id: "git-other".into(),
                    package_name: "git-other".into(),
                    display_name: "Git other".into(),
                    source_type: "git".into(),
                    version: "1.0.0".into(),
                    content_hash: "anything".into(),
                    latest_mtime_ms: 1_000,
                },
            ],
            ..Default::default()
        };

        let conflicts = inspect_plugin_restore_conflicts(&paths, &db, &manifest).unwrap();
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        let git_conflict = &conflicts[0];
        assert_eq!(git_conflict.kind, "managed_plugin");
        assert_eq!(git_conflict.id, "git-demo");
        assert_eq!(git_conflict.source_type, "git");
        assert_eq!(git_conflict.local_version.as_deref(), Some("2.0.0"));
        assert_eq!(git_conflict.backup_version.as_deref(), Some("1.0.0"));

        let demo_dir_name = directory_name(&paths.git_plugin_dir("git-demo"));
        let other_dir_name = directory_name(&paths.git_plugin_dir("git-other"));
        let backup_package_json = r#"{"dependencies":{"git-unrelated":"1.0.0"}}"#;
        let demo_package_entry = format!("plugins/git-plugins/{demo_dir_name}/package.json");
        let demo_index_entry = format!("plugins/git-plugins/{demo_dir_name}/src/index.ts");
        let other_package_entry = format!("plugins/git-plugins/{other_dir_name}/package.json");
        let other_index_entry = format!("plugins/git-plugins/{other_dir_name}/src/index.ts");
        let bytes = build_zip(&[
            (
                &demo_package_entry,
                br#"{"name":"git-demo","version":"1.0.0"}"#,
            ),
            (&demo_index_entry, b"export const demo = 1;"),
            (
                &other_package_entry,
                br#"{"name":"git-other","version":"1.0.0"}"#,
            ),
            (&other_index_entry, b"export const other = 1;"),
            (
                "plugins/packages/package.json",
                backup_package_json.as_bytes(),
            ),
            ("plugins/packages/bun.lock", b"backup-lock"),
        ]);
        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(manifest),
            conflicts,
        };
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut result = RestoreResult::default();

        restore_plugin_entries(
            &mut archive,
            &paths,
            &plan,
            PluginConflictPolicy::KeepLocalNewer,
            &mut result,
        )
        .unwrap();

        assert_eq!(
            fs::read_to_string(local_git_dir.join("src").join("index.ts")).unwrap(),
            "export const demo = 2;"
        );
        assert_eq!(
            fs::read_to_string(
                paths
                    .git_plugin_dir("git-other")
                    .join("src")
                    .join("index.ts")
            )
            .unwrap(),
            "export const other = 1;"
        );
        assert_eq!(
            fs::read_to_string(paths.git_plugin_dir("git-other").join("package.json")).unwrap(),
            r#"{"name":"git-other","version":"1.0.0"}"#
        );
        // A conflicting Git plugin must not hold back the Bun workspace files.
        assert_eq!(
            fs::read_to_string(paths.packages_dir().join("package.json")).unwrap(),
            backup_package_json
        );
        assert_eq!(
            fs::read_to_string(paths.packages_dir().join("bun.lock")).unwrap(),
            "backup-lock"
        );
        assert!(paths
            .app_data_dir()
            .join(PLUGINS_REFRESH_REQUIRED_FLAG_FILENAME)
            .exists());
        assert!(
            result.plugin_warnings.is_empty(),
            "{:?}",
            result.plugin_warnings
        );
    }

    #[test]
    fn newly_installed_git_plugin_is_reported_as_managed_conflict() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        let late_git_dir = paths.git_plugin_dir("late-git");
        write_file(
            &late_git_dir.join("package.json"),
            br#"{"name":"late-git","version":"1.0.0"}"#,
        );
        set_file_mtime(&late_git_dir.join("package.json"), 2_000_000_000_000);
        seed_plugin_record(&db, &installed_plugin("late-git", "late-git", "git", ""));

        let manifest = PluginsBackupManifest {
            version: 1,
            created_at_ms: 1_000,
            plugins_content_included: true,
            managed_plugins: vec![BackedUpManagedPlugin {
                id: "existing-git".into(),
                package_name: "existing-git".into(),
                display_name: "Existing".into(),
                source_type: "git".into(),
                version: "1.0.0".into(),
                content_hash: "anything".into(),
                latest_mtime_ms: 1_000,
            }],
            ..Default::default()
        };

        let conflicts = inspect_plugin_restore_conflicts(&paths, &db, &manifest).unwrap();
        let late_conflict = conflicts
            .iter()
            .find(|item| item.id == "late-git")
            .expect("newly installed git plugin must be reported");
        assert_eq!(late_conflict.kind, "managed_plugin");
        assert_eq!(late_conflict.source_type, "git");
        assert!(late_conflict.backup_version.is_none());
        assert_eq!(late_conflict.backup_modified_ms, Some(1_000));
        assert_eq!(
            late_conflict.target_path.as_deref(),
            Some(late_git_dir.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn pre_restore_backup_snapshots_git_plugin_directories() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();

        let git_dir = paths.git_plugin_dir("git-demo");
        git_plugin_fixture_files(&git_dir, "1.2.3", "export const demo = 1;");
        write_file(
            &paths
                .git_plugins_dir()
                .join(".staging-temp")
                .join("package.json"),
            b"staging",
        );

        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(PluginsBackupManifest::default()),
            conflicts: Vec::new(),
        };
        let mut archive = ZipArchive::new(Cursor::new(build_zip(&[(
            "plugins/packages/package.json",
            b"backup",
        )])))
        .unwrap();

        let backup_path = create_pre_restore_plugin_backup(&mut archive, &paths, &plan).unwrap();
        let backup_bytes = fs::read(&backup_path).unwrap();
        let names = zip_file_names(&backup_bytes);
        let dir_name = directory_name(&git_dir);

        for expected in [
            format!("plugins/git-plugins/{dir_name}/package.json"),
            format!("plugins/git-plugins/{dir_name}/src/index.ts"),
            format!("plugins/git-plugins/{dir_name}/.ai-toolbox-git.json"),
        ] {
            assert!(
                names.iter().any(|name| name == &expected),
                "missing {expected} in {names:?}"
            );
        }
        assert!(
            !names.iter().any(|name| name.contains(".staging-")),
            "{names:?}"
        );

        let mut pre_restore_archive = ZipArchive::new(Cursor::new(backup_bytes)).unwrap();
        let mut manifest_entry = pre_restore_archive
            .by_name(PRE_RESTORE_BACKUP_MANIFEST_PATH)
            .unwrap();
        let mut manifest_text = String::new();
        manifest_entry.read_to_string(&mut manifest_text).unwrap();
        let manifest: PreRestoreBackupManifest = serde_json::from_str(&manifest_text).unwrap();
        assert!(manifest.entries.iter().any(|entry| {
            entry.zip_path.starts_with("plugins/git-plugins/")
                && entry.source_path.ends_with("package.json")
        }));
    }

    #[test]
    fn legacy_manifest_without_git_plugins_field_still_plans_and_restores() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();

        let old_manifest_json = r#"{
            "version": 1,
            "createdAtMs": 1000,
            "pluginsContentIncluded": true,
            "managedPlugins": [],
            "localPlugins": [],
            "sections": {
                "packages": {
                    "contentHash": "legacy",
                    "latestMtimeMs": 1000,
                    "fileCount": 1,
                    "totalBytes": 1
                }
            }
        }"#;
        let manifest: PluginsBackupManifest = serde_json::from_str(old_manifest_json).unwrap();
        assert!(manifest.sections.git_plugins.is_none());
        assert!(manifest.sections.packages.is_some());

        let bytes = build_zip(&[
            ("plugins/manifest.json", old_manifest_json.as_bytes()),
            ("plugins/packages/package.json", b"{\"dependencies\":{}}"),
        ]);
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let plan = plan_plugin_restore(&mut archive, &paths, &db, true).unwrap();
        assert!(plan.restores_content());
        assert!(plan.conflicts.is_empty());
        assert!(plan
            .manifest
            .as_ref()
            .unwrap()
            .sections
            .git_plugins
            .is_none());

        let mut result = RestoreResult::default();
        restore_plugin_entries(
            &mut archive,
            &paths,
            &plan,
            PluginConflictPolicy::OverwriteWithBackup,
            &mut result,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(paths.packages_dir().join("package.json")).unwrap(),
            "{\"dependencies\":{}}"
        );
        assert!(
            result.plugin_warnings.is_empty(),
            "{:?}",
            result.plugin_warnings
        );
    }

    #[test]
    fn overwrite_backup_contains_local_content_and_rotates_to_five_files() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        write_file(&paths.task_secrets_key_path(), b"local-task-key");
        write_file(&paths.account_ref_key_path(), b"local-account-key");
        write_file(&paths.auth_path(), br#"{"local":true}"#);
        write_file(
            &paths.packages_dir().join("package.json"),
            b"{\"local\":true}",
        );
        write_file(&paths.data_dir().join("kv.json"), b"{\"kv\":1}");
        write_file(&paths.task_storage_dir().join("a.enc"), b"encrypted");
        let local_target = root.path().join("local-overwrite");
        write_file(&local_target.join("index.ts"), b"local-source");

        let manifest = PluginsBackupManifest {
            version: 1,
            created_at_ms: 1_000,
            plugins_content_included: true,
            local_plugins: vec![BackedUpLocalPlugin {
                id: "local-id".into(),
                slot_id: "local-00-cccccccc".into(),
                display_name: "Local".into(),
                entry_type: "directory".into(),
                file_name: "local-overwrite".into(),
                portable_path: normalize_backup_custom_entry_path_string(&local_target),
                original_path: local_target.to_string_lossy().to_string(),
                version: "1.0.0".into(),
                content_hash: "stale".into(),
                latest_mtime_ms: 1_000,
            }],
            ..Default::default()
        };
        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(manifest),
            conflicts: Vec::new(),
        };
        let backup_bytes = build_zip(&[
            ("plugins/keys/task-secrets.key", b"backup-task-key"),
            ("plugins/packages/node_modules/demo/index.js", b"backup"),
        ]);
        let mut archive = ZipArchive::new(Cursor::new(backup_bytes)).unwrap();

        let first_backup = create_pre_restore_plugin_backup(&mut archive, &paths, &plan).unwrap();
        assert!(first_backup.exists());
        let backup_names = zip_file_names(&fs::read(&first_backup).unwrap());
        for expected in [
            "manifest.json",
            "plugins/packages/package.json",
            "plugins/data/kv.json",
            "plugins/task-storage/a.enc",
            "plugins/auth/plugin-auth.json",
            "plugins/keys/task-secrets.key",
            "plugins/keys/account-ref.key",
            "plugins/local/local-00-cccccccc/index.ts",
        ] {
            assert!(
                backup_names.iter().any(|name| name == expected),
                "missing {expected} in {backup_names:?}"
            );
        }
        let mut pre_restore_archive =
            ZipArchive::new(Cursor::new(fs::read(&first_backup).unwrap())).unwrap();
        let mut manifest_entry = pre_restore_archive
            .by_name(PRE_RESTORE_BACKUP_MANIFEST_PATH)
            .unwrap();
        let mut manifest_text = String::new();
        manifest_entry.read_to_string(&mut manifest_text).unwrap();
        let manifest: PreRestoreBackupManifest = serde_json::from_str(&manifest_text).unwrap();
        assert!(!manifest.entries.is_empty());
        assert!(manifest.entries.iter().any(|entry| {
            entry.source_path.ends_with("index.ts") && entry.zip_path.contains("plugins/local/")
        }));
        drop(manifest_entry);
        drop(pre_restore_archive);

        // Seven consecutive overwrites keep the newest five snapshots. The
        // restore pipeline rotates right after creating each snapshot.
        rotate_pre_restore_plugin_backups(&paths).unwrap();
        for _ in 0..6 {
            create_pre_restore_plugin_backup(&mut archive, &paths, &plan).unwrap();
            rotate_pre_restore_plugin_backups(&paths).unwrap();
        }
        let backup_count = fs::read_dir(pre_restore_backup_dir(&paths))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                name.starts_with(PRE_RESTORE_BACKUP_PREFIX) && name.ends_with(".zip")
            })
            .count();
        assert_eq!(backup_count, PLUGIN_PRE_RESTORE_BACKUP_MAX_KEEP);
    }

    #[test]
    fn pre_restore_backup_failure_aborts_before_writing_anything() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        write_file(&paths.packages_dir().join("package.json"), b"local-content");
        // Block the backup directory with a plain file so directory creation fails.
        write_file(&pre_restore_backup_dir(&paths), b"not a directory");

        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(PluginsBackupManifest::default()),
            conflicts: Vec::new(),
        };
        let mut archive = ZipArchive::new(Cursor::new(build_zip(&[(
            "plugins/packages/package.json",
            b"backup",
        )])))
        .unwrap();

        let error = create_pre_restore_plugin_backup(&mut archive, &paths, &plan)
            .expect_err("a failed pre-restore backup must abort");
        assert!(error.contains("pre-restore backup directory"), "{error}");
        assert_eq!(
            fs::read_to_string(paths.packages_dir().join("package.json")).unwrap(),
            "local-content"
        );
    }

    #[test]
    fn plugin_restore_always_writes_keys_even_when_content_is_disabled() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let plan = PluginRestorePlan {
            pre_restore_enabled: false,
            plugins_content_included: true,
            manifest: Some(PluginsBackupManifest::default()),
            conflicts: Vec::new(),
        };
        let bytes = build_zip(&[
            ("plugins/keys/task-secrets.key", b"backup-task-key"),
            ("plugins/keys/account-ref.key", b"backup-account-key"),
            ("plugins/packages/package.json", b"backup"),
            ("plugins/data/kv.json", b"backup"),
        ]);
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut result = RestoreResult::default();

        restore_plugin_entries(
            &mut archive,
            &paths,
            &plan,
            PluginConflictPolicy::OverwriteWithBackup,
            &mut result,
        )
        .unwrap();

        assert_eq!(
            fs::read(paths.task_secrets_key_path()).unwrap(),
            b"backup-task-key"
        );
        assert_eq!(
            fs::read(paths.account_ref_key_path()).unwrap(),
            b"backup-account-key"
        );
        assert!(!paths.packages_dir().join("package.json").exists());
        assert!(!paths.data_dir().join("kv.json").exists());
    }

    #[test]
    fn unsafe_archive_paths_are_skipped_with_warnings() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(PluginsBackupManifest::default()),
            conflicts: Vec::new(),
        };
        let bytes = build_zip(&[
            ("plugins/data/../escape.txt", b"escape"),
            ("plugins/data/ok.txt", b"ok"),
        ]);
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut result = RestoreResult::default();

        restore_plugin_entries(
            &mut archive,
            &paths,
            &plan,
            PluginConflictPolicy::OverwriteWithBackup,
            &mut result,
        )
        .unwrap();

        assert!(paths.data_dir().join("ok.txt").exists());
        assert!(!paths.root().join("escape.txt").exists());
        assert!(!root.path().join("escape.txt").exists());
        assert!(!result.plugin_warnings.is_empty());
    }

    #[test]
    fn local_plugin_with_blocked_parent_is_skipped_with_warning() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let blocked = root.path().join("blocked");
        write_file(&blocked, b"a plain file");
        let target = blocked.join("plugin-target");
        let manifest = PluginsBackupManifest {
            version: 1,
            created_at_ms: 1_000,
            plugins_content_included: true,
            local_plugins: vec![BackedUpLocalPlugin {
                id: "local-id".into(),
                slot_id: "local-00-dddddddd".into(),
                display_name: "Blocked local".into(),
                entry_type: "directory".into(),
                file_name: "plugin-target".into(),
                portable_path: target.to_string_lossy().to_string(),
                original_path: target.to_string_lossy().to_string(),
                version: "1.0.0".into(),
                content_hash: "stale".into(),
                latest_mtime_ms: 1_000,
            }],
            ..Default::default()
        };
        let plan = PluginRestorePlan {
            pre_restore_enabled: true,
            plugins_content_included: true,
            manifest: Some(manifest),
            conflicts: Vec::new(),
        };
        let bytes = build_zip(&[
            ("plugins/local/local-00-dddddddd/index.ts", b"backup"),
            (
                "plugins/local/local-00-dddddddd/nested/second.ts",
                b"backup",
            ),
        ]);
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut result = RestoreResult::default();

        restore_plugin_entries(
            &mut archive,
            &paths,
            &plan,
            PluginConflictPolicy::OverwriteWithBackup,
            &mut result,
        )
        .unwrap();

        assert!(!target.exists());
        // The slot fails on the first file; the remaining files must not emit
        // one near-identical warning each.
        assert_eq!(
            result.plugin_warnings.len(),
            1,
            "{:?}",
            result.plugin_warnings
        );
    }

    #[test]
    fn relative_path_validation_rejects_traversal_and_absolute_paths() {
        for invalid in [
            "../evil",
            "a/../../evil",
            "/etc/passwd",
            "C:/Windows/system32",
            "a\0b",
            "",
        ] {
            assert!(
                validate_plugin_relative_path(invalid).is_err(),
                "{invalid} must be rejected"
            );
        }
        assert_eq!(validate_plugin_relative_path("a/b.txt").unwrap(), "a/b.txt");
        assert_eq!(
            validate_plugin_relative_path("./a//b.txt").unwrap(),
            "a/b.txt"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_components_are_rejected_and_outside_package_links_are_not_packaged() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();

        let outside = root.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        write_file(&outside.join("secret.txt"), b"secret");
        let link = paths.data_dir().join("linked");
        symlink(&outside, &link).unwrap();
        assert!(ensure_safe_parent(&link.join("evil.txt")).is_err());

        let inside_target = paths.packages_dir().join("node_modules").join("real");
        write_file(&inside_target.join("index.js"), b"real");
        let inside_link = paths.packages_dir().join("node_modules").join("linked");
        symlink(&inside_target, &inside_link).unwrap();
        let outside_link = paths.packages_dir().join("outside-link");
        symlink(&outside, &outside_link).unwrap();

        let files = collect_files(
            &paths.packages_dir(),
            &paths.packages_dir(),
            packages_walk_policy(),
        )
        .unwrap();
        assert!(files
            .iter()
            .any(|file| file.relative_path == "node_modules/linked/index.js"));
        // The symlink is visited before its target (`linked` < `real`); the
        // real directory must still be archived. A global visited set used to
        // drop it as a false cycle.
        assert!(files
            .iter()
            .any(|file| file.relative_path == "node_modules/real/index.js"));
        assert!(!files
            .iter()
            .any(|file| file.relative_path.contains("outside-link")));
    }

    #[cfg(unix)]
    #[test]
    fn bun_style_shared_symlink_target_is_archived_under_every_path() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages");
        let real_package = packages
            .join(".bun")
            .join("demo@1.0.0")
            .join("node_modules")
            .join("demo");
        write_file(&real_package.join("index.js"), b"demo");
        write_file(&real_package.join("package.json"), br#"{"name":"demo"}"#);
        fs::create_dir_all(packages.join("node_modules")).unwrap();
        // Bun's layout: the real package lives under `.bun/` and
        // `node_modules/demo` links to it. `.bun` sorts first, so the target
        // has already been walked when the alias is encountered.
        symlink(&real_package, packages.join("node_modules").join("demo")).unwrap();
        // A true cycle through a directory that is already on the ancestor
        // chain must still be skipped.
        symlink(&real_package, real_package.join("loop")).unwrap();

        let files = collect_files(&packages, &packages, packages_walk_policy()).unwrap();
        let paths: Vec<&str> = files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        assert!(
            paths.contains(&".bun/demo@1.0.0/node_modules/demo/index.js"),
            "{paths:?}"
        );
        assert!(paths.contains(&"node_modules/demo/index.js"), "{paths:?}");
        assert!(
            !paths.iter().any(|path| path.contains("/loop/")),
            "{paths:?}"
        );
    }

    #[test]
    fn plugin_conflict_policy_parses_known_values_and_defaults_to_ask() {
        assert_eq!(
            PluginConflictPolicy::from_option(None),
            PluginConflictPolicy::Ask
        );
        assert_eq!(
            PluginConflictPolicy::from_option(Some("ask")),
            PluginConflictPolicy::Ask
        );
        assert_eq!(
            PluginConflictPolicy::from_option(Some("keep_local_newer")),
            PluginConflictPolicy::KeepLocalNewer
        );
        assert_eq!(
            PluginConflictPolicy::from_option(Some("overwrite_with_backup")),
            PluginConflictPolicy::OverwriteWithBackup
        );
        assert_eq!(
            PluginConflictPolicy::from_option(Some("typo")),
            PluginConflictPolicy::Ask
        );
    }

    #[test]
    fn version_parsing_handles_prefixes_prereleases_and_partial_triplets() {
        assert_eq!(parse_version_triplet("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version_triplet("2.0.0-beta.1"), Some((2, 0, 0)));
        assert_eq!(parse_version_triplet("1"), Some((1, 0, 0)));
        assert_eq!(parse_version_triplet("1.4"), Some((1, 4, 0)));
        assert_eq!(parse_version_triplet("not-a-version"), None);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn windows_drive_paths_are_unreachable_on_unix() {
        let local = BackedUpLocalPlugin {
            portable_path: "C:/plugins/demo".into(),
            original_path: "D:/plugins/demo".into(),
            ..Default::default()
        };
        assert!(resolve_local_plugin_target(&local).is_err());
    }
}
