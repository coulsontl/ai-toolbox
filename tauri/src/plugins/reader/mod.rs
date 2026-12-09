//! Read-only source reader plugin engine.
//!
//! A reader package declares `aiToolbox.readers` entries and runs in a
//! short-lived sidecar worker. The host talks to the worker over a line-delimited
//! JSON protocol on stdin/stdout: one request id is active at a time, and the OS
//! pipe provides natural backpressure. The worker never receives a shell, a
//! credential environment or an escape hatch to the host process.
//!
//! Phase 1 provides the protocol engine, a native (host-process) session for
//! trusted built-in paths, and `ReaderManager`, which owns the worker lifecycle
//! and exposes the Tauri commands in `plugins::commands`.

pub mod native;
pub mod protocol;
pub mod worker;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::io::{BufRead, Read};
use std::path::PathBuf;

use crate::db::SqliteDbState;
use crate::plugins::store;

pub use native::NativeSourceReader;
pub use protocol::{
    validate_rel_path, DEFAULT_MAX_FILE_BYTES, DISCOVER_PAGE_LIMIT, MAX_CHUNK_BYTES,
    MAX_STDERR_BYTES, MAX_WIRE_LINE_BYTES, PROTOCOL_VERSION, UNLIMITED_WIRE_MAX_FILE_BYTES,
};
pub use worker::{PluginSourceReader, ReaderManager, ReaderResolvedRuntime, ReaderTimeouts};

/// One reader that currently owns a `(toolKey, sourceKind)` target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivePluginReader {
    pub plugin_id: String,
    pub plugin_name: String,
    pub plugin_version: String,
    pub reader_id: String,
}

/// Resolve every automatically active reader target.
///
/// The plugin switch is the single source of truth: an enabled plugin owns the
/// exact targets its readers declare, and the first enabled plugin in the
/// persisted order wins a contested target. Wildcard declarations (`*`,
/// `agent:*`) and empty `tools` lists never auto-activate, so installing a
/// generic reader cannot hijack an unrelated CLI.
pub fn resolve_active_readers(
    db: &SqliteDbState,
) -> Result<HashMap<(String, String), ActivePluginReader>, String> {
    let records = store::list_installed_plugins(db)?;
    let mut active: HashMap<(String, String), ActivePluginReader> = HashMap::new();
    for record in records.into_iter().filter(|record| record.enabled) {
        for reader in &record.readers {
            for (tool_key, source_kind) in reader.declared_exact_targets() {
                active
                    .entry((tool_key, source_kind))
                    .or_insert_with(|| ActivePluginReader {
                        plugin_id: record.id.clone(),
                        plugin_name: record.display_name.clone(),
                        plugin_version: record.version.clone(),
                        reader_id: reader.id.clone(),
                    });
            }
        }
    }
    Ok(active)
}

/// The active reader of one target, if any enabled plugin claims it exactly.
pub fn resolve_active_reader(
    db: &SqliteDbState,
    tool_key: &str,
    source_kind: &str,
) -> Result<Option<ActivePluginReader>, String> {
    let key = (
        tool_key.trim().to_ascii_lowercase(),
        source_kind.trim().to_ascii_lowercase(),
    );
    if key.0.is_empty() || key.1.is_empty() {
        return Ok(None);
    }
    Ok(resolve_active_readers(db)?.remove(&key))
}

/// Source-selector validation shared by the probe and target normalization.
///
/// Tool keys and source kinds are stored lower-case and must match
/// `^[a-z0-9][a-z0-9_-]{0,39}$`.
pub fn normalize_selector(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let bytes = value.as_bytes();
    (!bytes.is_empty()
        && bytes.len() <= 40
        && bytes[0].is_ascii_alphanumeric()
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(*byte, b'_' | b'-')
        }))
    .then_some(value)
}

/// Selector validation for `toolKey`.
///
/// Besides the built-in CLI shape accepted by [`normalize_selector`], the
/// dynamic agent targets `agent:<id>` are valid tool keys. The host resolves
/// them through the active plugin-agent list, so they are persisted verbatim
/// (lower-case) and matched against `AgentManifest::cli_key()`.
pub fn normalize_tool_key_selector(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    if let Some(agent_id) = value.strip_prefix("agent:") {
        return crate::plugins::agent_rt::is_valid_agent_id(agent_id).then_some(value);
    }
    normalize_selector(&value)
}

/// Stable, protocol-wide error codes plus a human-readable message.
///
/// Codes are part of the reader protocol and the probe DTO; they must not
/// change once shipped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReaderError {
    code: &'static str,
    message: String,
}

impl ReaderError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::new("permission_denied", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }

    pub fn invalid_path(message: impl Into<String>) -> Self {
        Self::new("invalid_path", message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new("unsupported", message)
    }

    pub fn protocol_error(message: impl Into<String>) -> Self {
        Self::new("protocol_error", message)
    }

    pub fn resource_limit(message: impl Into<String>) -> Self {
        Self::new("resource_limit", message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new("timeout", message)
    }

    pub fn cancelled() -> Self {
        Self::new("cancelled", "The reader job was cancelled")
    }

    pub fn runtime_missing(message: impl Into<String>) -> Self {
        Self::new("runtime_missing", message)
    }

    pub fn worker_crashed(message: impl Into<String>) -> Self {
        Self::new("worker_crashed", message)
    }

    pub fn source_truncated(message: impl Into<String>) -> Self {
        Self::new("source_truncated", message)
    }

    /// Map an OS error while touching a declared source path.
    pub fn from_io(context: &str, error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => {
                Self::not_found(format!("{context}: {error}"))
            }
            std::io::ErrorKind::PermissionDenied => {
                Self::permission_denied(format!("{context}: {error}"))
            }
            _ => Self::invalid_path(format!("{context}: {error}")),
        }
    }

    /// Convert a worker `error.code` into a host error. Known codes pass
    /// through; unknown codes are a protocol violation.
    pub fn from_wire(code: &str, message: &str) -> Self {
        match code {
            "permission_denied" => Self::permission_denied(message),
            "not_found" => Self::not_found(message),
            "invalid_path" => Self::invalid_path(message),
            "unsupported" => Self::unsupported(message),
            "protocol_error" => Self::protocol_error(message),
            "resource_limit" => Self::resource_limit(message),
            "timeout" => Self::timeout(message),
            "cancelled" => Self::new("cancelled", message),
            "runtime_missing" => Self::runtime_missing(message),
            "worker_crashed" => Self::worker_crashed(message),
            "source_truncated" => Self::source_truncated(message),
            _ => Self::protocol_error(format!(
                "worker reported unknown error code '{code}': {message}"
            )),
        }
    }
}

impl fmt::Display for ReaderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ReaderError {}

/// Whether a declared root is a directory tree or one file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReaderRootMode {
    Dir,
    File,
}

/// One read-only root handed to a reader session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReaderRootSpec {
    pub root_id: String,
    pub path: PathBuf,
    pub mode: ReaderRootMode,
}

/// Stable metadata of one file.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FileMeta {
    pub size: u64,
    pub modified_nanos: u64,
    pub file_id: Option<String>,
}

/// One file returned by `discover`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredFile {
    pub root_id: String,
    /// POSIX-style path relative to the root (`a/b/c.jsonl`).
    pub rel_path: String,
    /// `root.path.join(rel_path)` with the platform separator.
    pub logical_path: PathBuf,
    pub size: u64,
    pub modified_nanos: u64,
    pub file_id: Option<String>,
}

/// An opened file plus the metadata observed when it was opened.
pub struct ReaderStream {
    pub meta: FileMeta,
    pub reader: Box<dyn BufRead + Send>,
}

impl std::fmt::Debug for ReaderStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReaderStream")
            .field("meta", &self.meta)
            .finish_non_exhaustive()
    }
}

impl ReaderStream {
    pub fn meta(&self) -> &FileMeta {
        &self.meta
    }

    pub fn into_buf_read(self) -> Box<dyn BufRead + Send> {
        self.reader
    }
}

impl Read for ReaderStream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.reader.read(buffer)
    }
}

impl BufRead for ReaderStream {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.reader.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.reader.consume(amount);
    }
}

/// A stream opened at an offset, plus the offset it actually starts at.
///
/// Sessions that support ranged reads return `stream_offset == requested` and
/// the file's full size in `total_size`; legacy sessions fall back to a
/// whole-file stream (`stream_offset == 0`, `total_size == meta.size`), and the
/// caller skips the prefix itself.
pub struct ReaderRangeStream {
    pub stream: ReaderStream,
    pub stream_offset: u64,
    pub total_size: u64,
}

/// One initialized reader session.
///
/// The session is single-job and owned by one caller at a time. After
/// `open_read` returns, the underlying worker belongs to the returned
/// `ReaderStream` until that stream is read to its verified end; only then can
/// the session serve the next request. An abandoned or truncated stream ends
/// the session (later calls report `worker_crashed`).
pub trait SourceReaderSession: Send {
    fn discover(
        &mut self,
        root_id: &str,
        extensions: &[&str],
    ) -> Result<Vec<DiscoveredFile>, ReaderError>;

    fn stat(&mut self, root_id: &str, rel_path: &str) -> Result<FileMeta, ReaderError>;

    fn open_read(
        &mut self,
        root_id: &str,
        rel_path: &str,
    ) -> Result<ReaderStream, ReaderError>;

    /// Open a stream that starts at `offset`.
    ///
    /// The default keeps protocol-v1 compatibility: it opens the whole file
    /// and reports `stream_offset = 0`, so the caller skips the prefix. Worker
    /// sessions that advertised the `range_read` capability override this and
    /// ask the worker for the exact segment.
    fn open_read_range(
        &mut self,
        root_id: &str,
        rel_path: &str,
        offset: u64,
        max_bytes: Option<u64>,
    ) -> Result<ReaderRangeStream, ReaderError> {
        // Legacy sessions open the whole file; the caller skips the prefix.
        let _ = (offset, max_bytes);
        let stream = self.open_read(root_id, rel_path)?;
        let total_size = stream.meta.size;
        Ok(ReaderRangeStream {
            stream,
            stream_offset: 0,
            total_size,
        })
    }

    /// Bound the next operation by the caller's remaining budget.
    ///
    /// The host installs a deadline before entering a host primitive and
    /// clears it on the way out. Worker-backed sessions apply it to every
    /// blocking receive; in-process sessions may ignore it.
    fn set_operation_deadline(&mut self, _deadline: Option<std::time::Instant>) {}

    /// Release the underlying worker after the session is no longer needed.
    ///
    /// In-process sessions have nothing to release and keep the default
    /// no-op. Worker-backed sessions send the protocol `shutdown` frame and
    /// kill the sidecar even when the acknowledgement never arrives.
    fn shutdown(&mut self) -> Result<(), ReaderError> {
        Ok(())
    }
}
