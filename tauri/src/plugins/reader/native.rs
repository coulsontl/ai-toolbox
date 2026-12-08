//! Host-process implementation of [`SourceReaderSession`].
//!
//! `NativeSourceReader` is for trusted built-in roots (and tests). Plugin
//! readers never run here: their code lives in a sidecar worker.
//!
//! Permission failures are never swallowed. A `Dir` root that does not exist
//! yields an empty discovery (nothing to read yet), but any `PermissionDenied`
//! while walking a directory or touching an entry is returned to the caller.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::BufReader;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use walkdir::WalkDir;

use super::protocol::validate_rel_path;
use super::{
    DiscoveredFile, FileMeta, ReaderError, ReaderRootMode, ReaderRootSpec, ReaderStream,
    SourceReaderSession,
};

/// Reads declared roots directly from the host process.
pub struct NativeSourceReader {
    roots: HashMap<String, ReaderRootSpec>,
}

impl NativeSourceReader {
    pub fn new(roots: Vec<ReaderRootSpec>) -> Result<Self, ReaderError> {
        let mut map = HashMap::new();
        for root in roots {
            if root.root_id.trim().is_empty() {
                return Err(ReaderError::invalid_path("Reader root id cannot be empty"));
            }
            if map.insert(root.root_id.clone(), root).is_some() {
                return Err(ReaderError::invalid_path(
                    "Reader root ids must be unique",
                ));
            }
        }
        Ok(Self { roots: map })
    }

    fn root(&self, root_id: &str) -> Result<&ReaderRootSpec, ReaderError> {
        self.roots
            .get(root_id)
            .ok_or_else(|| ReaderError::not_found(format!("Unknown reader root '{root_id}'")))
    }

    fn discover_dir(
        &self,
        root: &ReaderRootSpec,
        extensions: &[&str],
    ) -> Result<Vec<DiscoveredFile>, ReaderError> {
        let metadata = match fs::metadata(&root.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(ReaderError::from_io(
                    &format!("Failed to read reader root '{}'", root.path.display()),
                    &error,
                ))
            }
        };
        if !metadata.is_dir() {
            return Err(ReaderError::invalid_path(format!(
                "Reader root '{}' is not a directory",
                root.path.display()
            )));
        }

        let mut files = Vec::new();
        for entry in WalkDir::new(&root.path).follow_links(false) {
            let entry = entry.map_err(walkdir_error)?;
            let file_type = entry.file_type();
            // `follow_links(false)` reports symlinks as their own file type;
            // skipping them is the only way to guarantee a link cannot escape
            // the declared root during discovery.
            if file_type.is_symlink() || !file_type.is_file() {
                continue;
            }
            if !extension_matches(entry.path(), extensions) {
                continue;
            }
            let metadata = entry.metadata().map_err(walkdir_error)?;
            let Some(rel_path) = relative_posix_path(&root.path, entry.path()) else {
                continue;
            };
            files.push(DiscoveredFile {
                root_id: root.root_id.clone(),
                rel_path,
                logical_path: entry.path().to_path_buf(),
                size: metadata.len(),
                modified_nanos: modified_nanos(&metadata),
                file_id: file_id(&metadata),
            });
        }
        Ok(files)
    }

    fn discover_file(&self, root: &ReaderRootSpec) -> Result<Vec<DiscoveredFile>, ReaderError> {
        let metadata = match fs::metadata(&root.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(ReaderError::from_io(
                    &format!("Failed to read reader root '{}'", root.path.display()),
                    &error,
                ))
            }
        };
        if !metadata.is_file() {
            return Err(ReaderError::invalid_path(format!(
                "Reader root '{}' is not a file",
                root.path.display()
            )));
        }
        let Some(file_name) = root.path.file_name() else {
            return Err(ReaderError::invalid_path(format!(
                "Reader root '{}' has no file name",
                root.path.display()
            )));
        };
        Ok(vec![DiscoveredFile {
            root_id: root.root_id.clone(),
            rel_path: file_name.to_string_lossy().to_string(),
            logical_path: root.path.clone(),
            size: metadata.len(),
            modified_nanos: modified_nanos(&metadata),
            file_id: file_id(&metadata),
        }])
    }

    /// Resolve one `(root, rel_path)` pair to an existing regular file.
    ///
    /// Directory roots require a safe POSIX relative path and are canonicalized
    /// so a symlink cannot escape. File roots accept only `""` or their own
    /// file name.
    fn resolve_file(
        &self,
        root_id: &str,
        rel_path: &str,
    ) -> Result<(PathBuf, ReaderRootSpec), ReaderError> {
        let root = self.root(root_id)?.clone();
        let candidate = match root.mode {
            ReaderRootMode::Dir => {
                let rel_path = validate_rel_path(rel_path)?;
                let candidate = root.path.join(rel_path);
                ensure_inside_root(&root.path, &candidate)?;
                candidate
            }
            ReaderRootMode::File => {
                let file_name = root
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .ok_or_else(|| {
                        ReaderError::invalid_path("The file root has no file name")
                    })?;
                if !rel_path.is_empty() && rel_path != file_name {
                    return Err(ReaderError::not_found(format!(
                        "The file root '{}' only exposes '{}'",
                        root.root_id, file_name
                    )));
                }
                ensure_inside_root(&root.path, &root.path)?;
                root.path.clone()
            }
        };

        let metadata = fs::metadata(&candidate).map_err(|error| {
            ReaderError::from_io(
                &format!("Failed to read '{}'", candidate.display()),
                &error,
            )
        })?;
        if !metadata.is_file() {
            return Err(ReaderError::not_found(format!(
                "'{}' is not a file",
                candidate.display()
            )));
        }
        Ok((candidate, root))
    }
}

impl SourceReaderSession for NativeSourceReader {
    fn discover(
        &mut self,
        root_id: &str,
        extensions: &[&str],
    ) -> Result<Vec<DiscoveredFile>, ReaderError> {
        let root = self.root(root_id)?.clone();
        match root.mode {
            ReaderRootMode::Dir => self.discover_dir(&root, extensions),
            ReaderRootMode::File => self.discover_file(&root),
        }
    }

    fn stat(&mut self, root_id: &str, rel_path: &str) -> Result<FileMeta, ReaderError> {
        let (path, _) = self.resolve_file(root_id, rel_path)?;
        let metadata = fs::metadata(&path).map_err(|error| {
            ReaderError::from_io(&format!("Failed to stat '{}'", path.display()), &error)
        })?;
        Ok(FileMeta {
            size: metadata.len(),
            modified_nanos: modified_nanos(&metadata),
            file_id: file_id(&metadata),
        })
    }

    fn open_read(
        &mut self,
        root_id: &str,
        rel_path: &str,
    ) -> Result<ReaderStream, ReaderError> {
        let (path, _) = self.resolve_file(root_id, rel_path)?;
        let file = fs::File::open(&path).map_err(|error| {
            ReaderError::from_io(&format!("Failed to open '{}'", path.display()), &error)
        })?;
        let metadata = file.metadata().map_err(|error| {
            ReaderError::from_io(&format!("Failed to stat '{}'", path.display()), &error)
        })?;
        if !metadata.is_file() {
            return Err(ReaderError::not_found(format!(
                "'{}' is not a file",
                path.display()
            )));
        }
        Ok(ReaderStream {
            meta: FileMeta {
                size: metadata.len(),
                modified_nanos: modified_nanos(&metadata),
                file_id: file_id(&metadata),
            },
            reader: Box::new(BufReader::new(file)),
        })
    }
}

fn ensure_inside_root(root: &Path, candidate: &Path) -> Result<(), ReaderError> {
    let canonical_root = fs::canonicalize(root).map_err(|error| {
        ReaderError::from_io(
            &format!("Failed to resolve reader root '{}'", root.display()),
            &error,
        )
    })?;
    let canonical_candidate = fs::canonicalize(candidate).map_err(|error| {
        ReaderError::from_io(
            &format!("Failed to resolve '{}'", candidate.display()),
            &error,
        )
    })?;
    if !canonical_candidate.starts_with(&canonical_root) {
        return Err(ReaderError::invalid_path(format!(
            "'{}' resolves outside the reader root",
            candidate.display()
        )));
    }
    Ok(())
}

fn walkdir_error(error: walkdir::Error) -> ReaderError {
    let detail = error.to_string();
    match error.io_error().map(std::io::Error::kind) {
        Some(std::io::ErrorKind::PermissionDenied) => ReaderError::permission_denied(detail),
        Some(std::io::ErrorKind::NotFound) => ReaderError::not_found(detail),
        _ => ReaderError::invalid_path(detail),
    }
}

fn extension_matches(path: &Path, extensions: &[&str]) -> bool {
    if extensions.is_empty() {
        return true;
    }
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    extensions
        .iter()
        .any(|expected| expected.trim_start_matches('.').eq_ignore_ascii_case(extension))
}

fn relative_posix_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut segments = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(segment) => segments.push(segment.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    if segments.is_empty() {
        return None;
    }
    Some(segments.join("/"))
}

fn modified_nanos(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

#[cfg(unix)]
fn file_id(metadata: &fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    Some(format!("{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn file_id(_metadata: &fs::Metadata) -> Option<String> {
    None
}

/// Validate that a list of roots is usable before handing it to a session.
pub(crate) fn validate_roots(roots: &[ReaderRootSpec]) -> Result<(), ReaderError> {
    let mut seen = HashSet::new();
    for root in roots {
        if root.root_id.trim().is_empty() {
            return Err(ReaderError::invalid_path("Reader root id cannot be empty"));
        }
        if !seen.insert(root.root_id.as_str()) {
            return Err(ReaderError::invalid_path(
                "Reader root ids must be unique",
            ));
        }
    }
    Ok(())
}
