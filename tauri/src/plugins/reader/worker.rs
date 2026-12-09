//! Worker-backed reader sessions and the process/job manager.
//!
//! A reader worker is a short-lived, single-job sidecar. The host sends one
//! request at a time over stdin, reads one line-delimited response stream from
//! stdout, and relies on the OS pipe for backpressure. There is deliberately
//! no credit/ack multiplexing: a job is serial, so the simplest transport is
//! also the most predictable one.
//!
//! Timeouts and cancellation are implemented by waiting on a bounded channel
//! with `recv_timeout`, checking the cancellation flag between short slices.
//! Every exit path kills and reaps the child, so no zombie is left behind.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::coding::cli_resolver::{
    apply_create_no_window, apply_create_no_window_tokio, resolve_local_cli_by_name,
};
use crate::db::SqliteDbState;

use super::native::validate_roots;
use super::protocol::{
    decode_chunk, decode_response, encode_request, optional_cursor, optional_string,
    require_string, require_u64, string_array, validate_rel_path, MAX_WIRE_LINE_BYTES,
    PROTOCOL_VERSION,
};
use super::{
    DiscoveredFile, FileMeta, ReaderError, ReaderRangeStream, ReaderRootMode, ReaderRootSpec,
    ReaderStream, SourceReaderSession,
};
use crate::plugins::bun_host::redact_secrets;
use crate::plugins::bun_runtime::BunRuntime;
use crate::plugins::installer;
use crate::plugins::paths::PluginPaths;
use crate::plugins::store;
use crate::plugins::types::{
    normalize_reader_idle_timeout_secs, normalize_reader_job_timeout_secs,
    normalize_reader_max_file_size_mb, InstalledPluginRecord, PluginSettings, ReaderProbeEntry,
    ReaderProbeInput, ReaderProbeResult, ReaderRuntimePathProbe, ReaderTargetStatus,
    RegisteredPluginReader,
};

/// Where worker stderr messages go. The plugin manager wires this to
/// `BunHost::record_log` so readers show up in the same diagnostics pane.
pub type ReaderLogSink = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Environment variables the worker is allowed to inherit.
///
/// Everything else is dropped: credentials, `NODE_OPTIONS`, `LD_PRELOAD`,
/// `DYLD_*` and similar injection vectors never reach plugin code.
const PASSTHROUGH_ENV: [&str; 9] = [
    "PATH",
    "HOME",
    "USERPROFILE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "TMPDIR",
    "LANG",
    "LC_ALL",
];

/// Timeouts for one worker job.
#[derive(Clone, Copy, Debug)]
pub struct ReaderTimeouts {
    pub handshake: Duration,
    pub idle: Duration,
    /// `None` disables the total job budget. The idle timeout still reclaims a
    /// worker that stops answering, so a job can never hang forever.
    pub job: Option<Duration>,
    pub terminate: Duration,
}

impl Default for ReaderTimeouts {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(5),
            idle: Duration::from_secs(60),
            job: Some(Duration::from_secs(1800)),
            terminate: Duration::from_secs(2),
        }
    }
}

/// The effective limits of one reader session: resolved from
/// `PluginSettings` right before every launch, or pinned by a test helper.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReaderLimits {
    pub timeouts: ReaderTimeouts,
    /// `None` means "unlimited", which maps to the v1 wire sentinel.
    pub max_file_bytes: Option<u64>,
}

impl ReaderLimits {
    pub(crate) fn from_settings(settings: &PluginSettings) -> Self {
        let defaults = ReaderTimeouts::default();
        // Normalize again at the read boundary: a hand-edited or legacy row
        // must never turn the idle guard into an instant timeout.
        let job_timeout_secs = normalize_reader_job_timeout_secs(settings.reader_job_timeout_secs);
        let max_file_size_mb = normalize_reader_max_file_size_mb(settings.reader_max_file_size_mb);
        Self {
            timeouts: ReaderTimeouts {
                handshake: defaults.handshake,
                idle: Duration::from_secs(normalize_reader_idle_timeout_secs(
                    settings.reader_idle_timeout_secs,
                )),
                job: (job_timeout_secs != 0).then(|| Duration::from_secs(job_timeout_secs)),
                terminate: defaults.terminate,
            },
            max_file_bytes: (max_file_size_mb != 0)
                .then(|| max_file_size_mb.saturating_mul(1024 * 1024)),
        }
    }
}

impl Default for ReaderLimits {
    fn default() -> Self {
        Self {
            timeouts: ReaderTimeouts::default(),
            max_file_bytes: Some(super::DEFAULT_MAX_FILE_BYTES),
        }
    }
}

/// A runtime probe only prints `--version`; five seconds is ample even on a
/// cold antivirus scan while keeping the settings button responsive.
const RUNTIME_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Cap the stderr excerpt echoed to the settings strip.
const RUNTIME_PROBE_STDERR_LIMIT: usize = 300;

/// A resolved executable for a reader worker.
#[derive(Clone, Debug)]
pub struct ReaderResolvedRuntime {
    pub path: PathBuf,
    /// `manual` | `managed` | `system` | `package`.
    pub source: String,
}

/// How many times one session may replace a worker that died mid-file.
///
/// A corrupt or over-limit file is skipped by its caller; the next request
/// gets a fresh worker so one bad file cannot force the rest of the tool's
/// files onto native disk reads. The cap keeps a persistently broken reader
/// from spawning processes in a loop.
pub(crate) const MAX_SESSION_RECONNECTS: usize = 3;

/// Cancellation observed by reconnect closures. A session may only rebuild a
/// worker while no install/disable/reload cancelled its plugin afterwards.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CancelSnapshot {
    global: u64,
    plugin: u64,
}

#[derive(Clone)]
struct ActiveWorkerHandle {
    plugin_id: String,
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Child>>,
}

impl ActiveWorkerHandle {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        lock_child(&self.child).kill().ok();
    }
}

#[derive(Default)]
struct WorkerRegistry {
    workers: Mutex<HashMap<u64, ActiveWorkerHandle>>,
    /// Monotonic counters that let a reconnect closure tell whether a
    /// cancellation happened after its session was opened.
    cancel_all_seq: AtomicU64,
    plugin_cancels: Mutex<HashMap<String, u64>>,
}

impl WorkerRegistry {
    fn register(&self, job_id: u64, handle: ActiveWorkerHandle) {
        self.workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(job_id, handle);
    }

    fn unregister(&self, job_id: u64) {
        self.workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&job_id);
    }

    fn cancel_snapshot(&self, plugin_id: &str) -> CancelSnapshot {
        let plugin = self
            .plugin_cancels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(plugin_id)
            .copied()
            .unwrap_or(0);
        CancelSnapshot {
            global: self.cancel_all_seq.load(Ordering::SeqCst),
            plugin,
        }
    }

    fn cancel_for_plugin(&self, plugin_id: &str) {
        let targets = {
            let workers = self
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            workers
                .values()
                .filter(|worker| worker.plugin_id == plugin_id)
                .cloned()
                .collect::<Vec<_>>()
        };
        for target in targets {
            target.cancel();
        }
        let mut cancels = self
            .plugin_cancels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let counter = cancels.entry(plugin_id.to_string()).or_insert(0);
        *counter = counter.wrapping_add(1);
    }

    fn cancel_all(&self) {
        let targets = {
            let workers = self
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            workers.values().cloned().collect::<Vec<_>>()
        };
        for target in targets {
            target.cancel();
        }
        self.cancel_all_seq.fetch_add(1, Ordering::SeqCst);
    }

    fn wait_empty(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            if self
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()
            {
                return;
            }
            if Instant::now() >= deadline {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

}

/// Owns every active reader worker and resolves reader runtimes.
pub struct ReaderManager {
    db: SqliteDbState,
    paths: PluginPaths,
    bun: Arc<BunRuntime>,
    log_sink: ReaderLogSink,
    /// Grace period used by shutdown/drop. Tests may override it; a production
    /// instance always uses the default.
    timeouts: ReaderTimeouts,
    /// `Some` pins every session to these limits (tests). `None` re-reads
    /// `PluginSettings` before each launch so a saved change applies to the
    /// next sync/probe without restarting the app.
    limits_override: Option<ReaderLimits>,
    registry: Arc<WorkerRegistry>,
    next_job_id: Arc<AtomicU64>,
}

impl ReaderManager {
    pub fn new(
        db: SqliteDbState,
        paths: PluginPaths,
        bun: Arc<BunRuntime>,
        log_sink: ReaderLogSink,
    ) -> Self {
        Self {
            db,
            paths,
            bun,
            log_sink,
            timeouts: ReaderTimeouts::default(),
            limits_override: None,
            registry: Arc::new(WorkerRegistry::default()),
            next_job_id: Arc::new(AtomicU64::new(1)),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn new_with_timeouts(
        db: SqliteDbState,
        paths: PluginPaths,
        bun: Arc<BunRuntime>,
        log_sink: ReaderLogSink,
        timeouts: ReaderTimeouts,
    ) -> Self {
        Self::new_with_limits(
            db,
            paths,
            bun,
            log_sink,
            timeouts,
            Some(super::DEFAULT_MAX_FILE_BYTES),
        )
    }

    /// Test helper that also pins the per-file limit. `max_file_bytes: None`
    /// exercises the "unlimited" path.
    #[allow(dead_code)]
    pub(crate) fn new_with_limits(
        db: SqliteDbState,
        paths: PluginPaths,
        bun: Arc<BunRuntime>,
        log_sink: ReaderLogSink,
        timeouts: ReaderTimeouts,
        max_file_bytes: Option<u64>,
    ) -> Self {
        Self {
            db,
            paths,
            bun,
            log_sink,
            timeouts,
            limits_override: Some(ReaderLimits {
                timeouts,
                max_file_bytes,
            }),
            registry: Arc::new(WorkerRegistry::default()),
            next_job_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Resolve the limits for the next session. Production instances read the
    /// saved settings every time, so the runtime page's save button takes
    /// effect on the next sync/probe; a failed read falls back to defaults
    /// instead of blocking the sync.
    fn effective_limits(&self) -> ReaderLimits {
        if let Some(limits) = self.limits_override {
            return limits;
        }
        match store::get_plugin_settings(&self.db) {
            Ok(settings) => ReaderLimits::from_settings(&settings),
            Err(error) => {
                log::warn!(
                    "Failed to read plugin settings for reader limits; using defaults: {error}"
                );
                ReaderLimits::default()
            }
        }
    }

    /// Resolve `node` / `bun` without ever downloading anything.
    pub async fn resolve_runtime(
        &self,
        runtime: &str,
    ) -> Result<ReaderResolvedRuntime, ReaderError> {
        match runtime.trim() {
            "bun" => match self.bun.probe().await {
                Some(probe) => Ok(ReaderResolvedRuntime {
                    path: PathBuf::from(probe.path),
                    source: probe.source,
                }),
                None => Err(ReaderError::runtime_missing(
                    "Bun is not available; install Bun or configure a Bun path",
                )),
            },
            "node" => {
                let settings = store::get_plugin_settings(&self.db).map_err(|error| {
                    ReaderError::runtime_missing(format!(
                        "Failed to read plugin settings while resolving Node.js: {error}"
                    ))
                })?;
                if let Some(path) = settings.reader_runtimes.get("node") {
                    let path = PathBuf::from(path.trim());
                    if path.is_file() {
                        return Ok(ReaderResolvedRuntime {
                            path,
                            source: "manual".to_string(),
                        });
                    }
                }
                if let Some(program) = resolve_local_cli_by_name("node") {
                    if program.path.is_file() {
                        return Ok(ReaderResolvedRuntime {
                            path: program.path,
                            source: "system".to_string(),
                        });
                    }
                }
                Err(ReaderError::runtime_missing(
                    "Node.js is not available; install Node.js or set readerRuntimes.node",
                ))
            }
            "binary" => Err(ReaderError::unsupported(
                "A binary reader uses its package entry directly",
            )),
            other => Err(ReaderError::unsupported(format!(
                "Unsupported reader runtime '{other}'"
            ))),
        }
    }

    /// Probe one runtime executable for the settings page.
    ///
    /// This is deliberately independent from the persisted settings: the UI
    /// must be able to validate a path before it is saved. An empty `path`
    /// resolves what a reader would use right now — the system Node.js, or the
    /// manual/managed/system Bun chain — without downloading anything.
    pub async fn probe_runtime_path(
        &self,
        runtime: &str,
        path: &str,
    ) -> ReaderRuntimePathProbe {
        let runtime = runtime.trim().to_ascii_lowercase();
        if runtime != "node" && runtime != "bun" {
            return runtime_probe_failure(format!("Unsupported reader runtime '{runtime}'"));
        }

        let path = path.trim();
        let (resolved_path, source) = if !path.is_empty() {
            let candidate = PathBuf::from(path);
            if !candidate.is_file() {
                return runtime_probe_failure(format!(
                    "'{}' does not exist",
                    candidate.display()
                ));
            }
            (candidate, "manual".to_string())
        } else if runtime == "node" {
            match resolve_local_cli_by_name("node") {
                Some(program) if program.path.is_file() => {
                    (program.path, "system".to_string())
                }
                _ => {
                    return runtime_probe_failure(
                        "Node.js not found on PATH; enter a Node.js executable path"
                            .to_string(),
                    )
                }
            }
        } else {
            match self.resolve_runtime("bun").await {
                Ok(resolved) => (resolved.path, resolved.source),
                Err(_) => {
                    return runtime_probe_failure(
                        "Bun is not available; enter a Bun executable path".to_string(),
                    )
                }
            }
        };

        match probe_runtime_executable(&resolved_path).await {
            Ok(version) => ReaderRuntimePathProbe {
                ok: true,
                version: Some(version),
                resolved_path: Some(resolved_path.to_string_lossy().to_string()),
                source: Some(source),
                error: None,
            },
            Err(error) => runtime_probe_failure(error),
        }
    }

    /// List every reader contributed by an installed plugin.
    pub async fn list_registered_readers(
        &self,
    ) -> Result<Vec<RegisteredPluginReader>, ReaderError> {
        let records = store::list_installed_plugins(&self.db)
            .map_err(|error| ReaderError::protocol_error(error.to_string()))?;
        let active_readers =
            super::resolve_active_readers(&self.db).map_err(ReaderError::protocol_error)?;
        let mut runtime_cache: HashMap<String, Result<ReaderResolvedRuntime, ReaderError>> =
            HashMap::new();
        let mut registered = Vec::new();

        for record in records {
            for reader in &record.readers {
                let (runtime_available, runtime_path, runtime_source) =
                    if reader.runtime == "binary" {
                        match resolve_package_entry(&self.paths, &record, &reader.entry) {
                            Ok(path) => (
                                true,
                                Some(path.to_string_lossy().to_string()),
                                Some("package".to_string()),
                            ),
                            Err(_) => (false, None, None),
                        }
                    } else {
                        let resolved = if let Some(cached) = runtime_cache.get(&reader.runtime) {
                            cached.clone()
                        } else {
                            let resolved = self.resolve_runtime(&reader.runtime).await;
                            runtime_cache.insert(reader.runtime.clone(), resolved.clone());
                            resolved
                        };
                        match resolved {
                            Ok(runtime) => (
                                true,
                                Some(runtime.path.to_string_lossy().to_string()),
                                Some(runtime.source),
                            ),
                            Err(_) => (false, None, None),
                        }
                    };
                let active_targets =
                    reader_target_statuses(&record, reader, &active_readers);
                registered.push(RegisteredPluginReader {
                    plugin_id: record.id.clone(),
                    plugin_name: record.display_name.clone(),
                    package_name: record.package_name.clone(),
                    plugin_version: record.version.clone(),
                    plugin_enabled: record.enabled,
                    reader_id: reader.id.clone(),
                    protocol_version: reader.protocol_version,
                    runtime: reader.runtime.clone(),
                    entry: reader.entry.clone(),
                    capabilities: reader.capabilities.clone(),
                    supports: reader.supports.clone(),
                    runtime_available,
                    runtime_path,
                    runtime_source,
                    active_targets,
                });
            }
        }
        Ok(registered)
    }

    /// Start one reader worker, perform the initialize handshake and return
    /// the live session. The caller owns the worker until the session (or its
    /// read stream) is dropped.
    pub async fn open_plugin_session(
        &self,
        plugin_id: &str,
        reader_id: &str,
        roots: &[ReaderRootSpec],
    ) -> Result<PluginSourceReader, ReaderError> {
        validate_roots(roots)?;
        let record = store::get_installed_plugin(&self.db, plugin_id)
            .map_err(|error| ReaderError::not_found(error.to_string()))?
            .ok_or_else(|| {
                ReaderError::not_found(format!("Plugin '{plugin_id}' is not installed"))
            })?;
        if !record.enabled {
            return Err(ReaderError::unsupported(format!(
                "Plugin '{plugin_id}' is disabled"
            )));
        }
        let reader = record
            .readers
            .iter()
            .find(|reader| reader.id == reader_id)
            .ok_or_else(|| {
                ReaderError::not_found(format!(
                    "Plugin '{plugin_id}' does not provide reader '{reader_id}'"
                ))
            })?;

        let package_root = installer::plugin_target_path(&self.paths, &record);
        let entry = resolve_package_entry(&self.paths, &record, &reader.entry)?;
        let (program, source, attach_entry) = if reader.runtime == "binary" {
            (entry.clone(), "package".to_string(), false)
        } else {
            let runtime = self.resolve_runtime(&reader.runtime).await?;
            (runtime.path, runtime.source, true)
        };

        let limits = self.effective_limits();
        let operation_deadline = Arc::new(Mutex::new(None));
        let reconnect = self.make_reconnect(
            &record,
            &reader.id,
            limits.timeouts,
            Arc::clone(&operation_deadline),
        );
        let job_id = self.next_job_id.fetch_add(1, Ordering::SeqCst);
        let transport = WorkerTransport::spawn(
            job_id,
            &record.id,
            &program,
            attach_entry.then_some(entry.as_path()),
            &package_root,
            Arc::clone(&self.registry),
            Arc::clone(&self.log_sink),
            limits.timeouts,
            Arc::clone(&operation_deadline),
        )?;
        PluginSourceReader::initialize(
            transport,
            roots,
            program,
            source,
            limits.timeouts,
            limits.max_file_bytes,
            &record.id,
            &reader.id,
            Some(reconnect),
            operation_deadline,
        )
    }

    /// Synchronous variant of [`Self::open_plugin_session`] for callers that
    /// already run inside `spawn_blocking` (the session importer).
    ///
    /// Runtime resolution only inspects executables that are already on disk:
    /// it never downloads Bun and never needs a Tokio runtime, so it cannot
    /// block a Tokio worker thread the way a nested `block_on` would.
    pub fn open_plugin_session_blocking(
        &self,
        plugin_id: &str,
        reader_id: &str,
        roots: &[ReaderRootSpec],
    ) -> Result<PluginSourceReader, ReaderError> {
        validate_roots(roots)?;
        let record = store::get_installed_plugin(&self.db, plugin_id)
            .map_err(|error| ReaderError::not_found(error.to_string()))?
            .ok_or_else(|| {
                ReaderError::not_found(format!("Plugin '{plugin_id}' is not installed"))
            })?;
        if !record.enabled {
            return Err(ReaderError::unsupported(format!(
                "Plugin '{plugin_id}' is disabled"
            )));
        }
        let reader = record
            .readers
            .iter()
            .find(|reader| reader.id == reader_id)
            .ok_or_else(|| {
                ReaderError::not_found(format!(
                    "Plugin '{plugin_id}' does not provide reader '{reader_id}'"
                ))
            })?;

        let package_root = installer::plugin_target_path(&self.paths, &record);
        let entry = resolve_package_entry(&self.paths, &record, &reader.entry)?;
        let (program, source, attach_entry) = if reader.runtime == "binary" {
            (entry.clone(), "package".to_string(), false)
        } else {
            let runtime = self.resolve_runtime_blocking(&reader.runtime)?;
            (runtime.path, runtime.source, true)
        };

        let limits = self.effective_limits();
        let operation_deadline = Arc::new(Mutex::new(None));
        let reconnect = self.make_reconnect(
            &record,
            &reader.id,
            limits.timeouts,
            Arc::clone(&operation_deadline),
        );
        let job_id = self.next_job_id.fetch_add(1, Ordering::SeqCst);
        let transport = WorkerTransport::spawn(
            job_id,
            &record.id,
            &program,
            attach_entry.then_some(entry.as_path()),
            &package_root,
            Arc::clone(&self.registry),
            Arc::clone(&self.log_sink),
            limits.timeouts,
            Arc::clone(&operation_deadline),
        )?;
        PluginSourceReader::initialize(
            transport,
            roots,
            program,
            source,
            limits.timeouts,
            limits.max_file_bytes,
            &record.id,
            &reader.id,
            Some(reconnect),
            operation_deadline,
        )
    }

    /// Resolve `node` / `bun` using only paths that already exist on disk.
    fn resolve_runtime_blocking(
        &self,
        runtime: &str,
    ) -> Result<ReaderResolvedRuntime, ReaderError> {
        resolve_runtime_from_disk(&self.db, &self.bun, runtime)
    }

    /// Build the closure a session calls when it must replace a worker that
    /// died mid-file.
    ///
    /// The closure re-reads the plugin record on every attempt: a plugin that
    /// was disabled or uninstalled in the meantime (including through the
    /// reload path that cancels its workers) must stay down instead of being
    /// resurrected by a later read.
    fn make_reconnect(
        &self,
        record: &InstalledPluginRecord,
        reader_id: &str,
        timeouts: ReaderTimeouts,
        operation_deadline: Arc<Mutex<Option<Instant>>>,
    ) -> Box<dyn Fn() -> Result<WorkerTransport, ReaderError> + Send> {
        let db = self.db.clone();
        let paths = self.paths.clone();
        let bun = Arc::clone(&self.bun);
        let registry = Arc::clone(&self.registry);
        let log_sink = Arc::clone(&self.log_sink);
        let next_job_id = Arc::clone(&self.next_job_id);
        let plugin_id = record.id.clone();
        let expected_cancel = self.registry.cancel_snapshot(&plugin_id);
        let reader_id = reader_id.to_string();
        Box::new(move || {
            if registry.cancel_snapshot(&plugin_id) != expected_cancel {
                return Err(ReaderError::cancelled());
            }
            let record = store::get_installed_plugin(&db, &plugin_id)
                .map_err(|error| {
                    ReaderError::worker_crashed(format!(
                        "Failed to re-read reader plugin '{plugin_id}': {error}"
                    ))
                })?
                .ok_or_else(|| {
                    ReaderError::worker_crashed(format!(
                        "Reader plugin '{plugin_id}' is no longer installed"
                    ))
                })?;
            if !record.enabled {
                return Err(ReaderError::unsupported(format!(
                    "Plugin '{plugin_id}' is disabled"
                )));
            }
            let reader = record
                .readers
                .iter()
                .find(|reader| reader.id == reader_id)
                .ok_or_else(|| {
                    ReaderError::worker_crashed(format!(
                        "Plugin '{plugin_id}' no longer provides reader '{reader_id}'"
                    ))
                })?;
            let package_root = installer::plugin_target_path(&paths, &record);
            let entry = resolve_package_entry(&paths, &record, &reader.entry)?;
            let (program, attach_entry) = if reader.runtime == "binary" {
                (entry.clone(), false)
            } else {
                (
                    resolve_runtime_from_disk(&db, &bun, &reader.runtime)?.path,
                    true,
                )
            };
            let job_id = next_job_id.fetch_add(1, Ordering::SeqCst);
            WorkerTransport::spawn(
                job_id,
                &record.id,
                &program,
                attach_entry.then_some(entry.as_path()),
                &package_root,
                Arc::clone(&registry),
                Arc::clone(&log_sink),
                timeouts,
                Arc::clone(&operation_deadline),
            )
        })
    }

    pub fn cancel_for_plugin(&self, plugin_id: &str) {
        self.registry.cancel_for_plugin(plugin_id);
    }

    pub fn cancel_all(&self) {
        self.registry.cancel_all();
    }

    /// Kill every worker and wait for the registry to drain (bounded).
    pub fn shutdown_all(&self) {
        self.registry.cancel_all();
        self.registry.wait_empty(self.timeouts.terminate);
    }

    #[cfg(test)]
    pub(crate) fn active_job_count(&self) -> usize {
        self.registry
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Explicit, read-only probe. No database write and no usage ledger entry.
    pub async fn probe_reader(&self, input: &ReaderProbeInput) -> ReaderProbeResult {
        self.probe_reader_with_roots(input, None).await
    }

    /// [`Self::probe_reader`] with caller-resolved roots.
    ///
    /// Dynamic `agent:<id>` targets resolve their directory roots from the
    /// active agent manifest, which lives outside the reader manager. The
    /// override keeps the probe and the real session on the exact same roots,
    /// and `None` preserves the built-in `(toolKey, sourceKind)` resolver.
    pub async fn probe_reader_with_roots(
        &self,
        input: &ReaderProbeInput,
        roots_override: Option<(Vec<ReaderRootSpec>, Vec<&'static str>)>,
    ) -> ReaderProbeResult {
        let started = Instant::now();
        let mut result = ReaderProbeResult {
            stage: "plugin".to_string(),
            ..ReaderProbeResult::default()
        };
        match self
            .probe_reader_inner(input, &mut result, roots_override)
            .await
        {
            Ok(()) => {
                result.ok = true;
                result.stage = "complete".to_string();
            }
            Err(error) => {
                result.ok = false;
                result.error_code = Some(error.code().to_string());
                result.error_message = Some(error.message().to_string());
            }
        }
        result.duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        result
    }

    async fn probe_reader_inner(
        &self,
        input: &ReaderProbeInput,
        result: &mut ReaderProbeResult,
        roots_override: Option<(Vec<ReaderRootSpec>, Vec<&'static str>)>,
    ) -> Result<(), ReaderError> {
        let record = store::get_installed_plugin(&self.db, input.plugin_id.trim())
            .map_err(|error| ReaderError::not_found(error.to_string()))?
            .ok_or_else(|| {
                ReaderError::not_found(format!(
                    "Plugin '{}' is not installed",
                    input.plugin_id
                ))
            })?;
        if !record.enabled {
            return Err(ReaderError::unsupported(format!(
                "Plugin '{}' is disabled",
                input.plugin_id
            )));
        }
        let reader = record
            .readers
            .iter()
            .find(|reader| reader.id == input.reader_id)
            .ok_or_else(|| {
                ReaderError::not_found(format!(
                    "Plugin '{}' does not provide reader '{}'",
                    input.plugin_id, input.reader_id
                ))
            })?;

        result.stage = "runtime".to_string();
        let runtime_path = if reader.runtime == "binary" {
            resolve_package_entry(&self.paths, &record, &reader.entry)?
        } else {
            self.resolve_runtime(&reader.runtime).await?.path
        };
        result.runtime_path = Some(runtime_path.to_string_lossy().to_string());

        let mut roots = Vec::new();
        let mut extensions: Vec<&str> = Vec::new();
        if let Some(tool_key) = input.tool_key.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
            result.stage = "roots".to_string();
            let source_kind = input
                .source_kind
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    ReaderError::invalid_path(
                        "sourceKind is required when toolKey is provided",
                    )
                })?;
            // The plugin must declare the same exact target the host can
            // resolve; wildcard claims never auto-route, so a probe must not
            // pretend they would.
            if !reader.supports_exact_target(tool_key, source_kind) {
                return Err(ReaderError::unsupported(format!(
                    "Reader '{}/{}' does not support {}/{}",
                    record.id, reader.id, tool_key, source_kind
                )));
            }
            if let Some((override_roots, override_extensions)) = roots_override {
                // Dynamic `agent:<id>` targets resolve their roots from the
                // active agent manifest; the host matrix and the built-in
                // source resolver do not know those ids.
                roots = override_roots;
                extensions = override_extensions;
            } else {
                crate::coding::proxy_gateway::session_import::validate_reader_target(
                    tool_key, source_kind,
                )
                .map_err(ReaderError::unsupported)?;
                // One shared resolver keeps a probe and a real import from
                // disagreeing about where a CLI keeps its transcripts.
                let (resolved_roots, resolved_extensions) =
                    crate::coding::proxy_gateway::session_import::resolve_reader_roots(
                        &self.db, tool_key, source_kind,
                    )?;
                roots = resolved_roots;
                extensions = resolved_extensions;
            }
            result.root_paths = roots
                .iter()
                .map(|root| root.path.to_string_lossy().to_string())
                .collect();
        }

        result.stage = "handshake".to_string();
        let mut session = self
            .open_plugin_session(&record.id, &reader.id, &roots)
            .await?;
        result.protocol_version = Some(session.protocol_version());
        result.capabilities = session.capabilities().to_vec();

        let probe_result = async {
            if input.tool_key.is_none() {
                return Ok(());
            }
            result.stage = "discover".to_string();
            let mut discovered = Vec::new();
            for root in &roots {
                discovered.extend(session.discover(&root.root_id, &extensions)?);
            }
            result.discovered_count = discovered.len();
            let limit = input.limit.unwrap_or(20).clamp(1, 200);
            result.sample_entries = discovered
                .into_iter()
                .take(limit)
                .map(|file| ReaderProbeEntry {
                    root_id: file.root_id,
                    rel_path: file.rel_path,
                    size: file.size,
                    modified_nanos: file.modified_nanos,
                })
                .collect();
            Ok(())
        }
        .await;

        // A discover failure must keep the stage it failed in; only a probe
        // that reached shutdown may report that stage.
        let probe_stage = result.stage.clone();
        if probe_result.is_ok() {
            result.stage = "shutdown".to_string();
        }
        let shutdown = session.shutdown();
        match probe_result {
            Ok(()) => shutdown?,
            Err(error) => {
                result.stage = probe_stage;
                return Err(error);
            }
        }
        Ok(())
    }
}

impl Drop for ReaderManager {
    fn drop(&mut self) {
        self.registry.cancel_all();
        self.registry.wait_empty(Duration::from_secs(2));
    }
}

/// Resolve a reader runtime using only executables already on disk.
///
/// Reconnect closures run without a `ReaderManager` borrow, but they must keep
/// the exact same "never download anything" rule as the initial open.
fn resolve_runtime_from_disk(
    db: &SqliteDbState,
    bun: &BunRuntime,
    runtime: &str,
) -> Result<ReaderResolvedRuntime, ReaderError> {
    let load_settings = |context: &str| {
        store::get_plugin_settings(db).map_err(|error| {
            ReaderError::runtime_missing(format!(
                "Failed to read plugin settings while resolving {context}: {error}"
            ))
        })
    };
    match runtime.trim() {
        "bun" => {
            let settings = load_settings("Bun")?;
            let manual = settings.bun_manual_path.trim();
            if !manual.is_empty() {
                let path = PathBuf::from(manual);
                if path.is_file() {
                    return Ok(ReaderResolvedRuntime {
                        path,
                        source: "manual".to_string(),
                    });
                }
            }
            if let Ok(path) = bun.managed_executable_path() {
                if path.is_file() {
                    return Ok(ReaderResolvedRuntime {
                        path,
                        source: "managed".to_string(),
                    });
                }
            }
            if let Some(program) = resolve_local_cli_by_name("bun") {
                if program.path.is_file() {
                    return Ok(ReaderResolvedRuntime {
                        path: program.path,
                        source: "system".to_string(),
                    });
                }
            }
            Err(ReaderError::runtime_missing(
                "Bun is not available; install Bun or configure a Bun path",
            ))
        }
        "node" => {
            let settings = load_settings("Node.js")?;
            if let Some(path) = settings.reader_runtimes.get("node") {
                let path = PathBuf::from(path.trim());
                if path.is_file() {
                    return Ok(ReaderResolvedRuntime {
                        path,
                        source: "manual".to_string(),
                    });
                }
            }
            if let Some(program) = resolve_local_cli_by_name("node") {
                if program.path.is_file() {
                    return Ok(ReaderResolvedRuntime {
                        path: program.path,
                        source: "system".to_string(),
                    });
                }
            }
            Err(ReaderError::runtime_missing(
                "Node.js is not available; install Node.js or set readerRuntimes.node",
            ))
        }
        "binary" => Err(ReaderError::unsupported(
            "A binary reader uses its package entry directly",
        )),
        other => Err(ReaderError::unsupported(format!(
            "Unsupported reader runtime '{other}'"
        ))),
    }
}

fn resolve_package_entry(
    paths: &PluginPaths,
    record: &InstalledPluginRecord,
    entry: &str,
) -> Result<PathBuf, ReaderError> {
    let package_root = installer::plugin_target_path(paths, record);
    installer::resolve_reader_entry(&package_root, entry)
        .map_err(ReaderError::invalid_path)
}

/// Whether the host can resolve one declared target at all.
///
/// Built-in targets follow the importer's capability matrix; `agent:<id>`
/// targets only expose transcripts. Dynamic agent install state is checked by
/// the consumer that actually opens the session, so the list stays cheap.
fn reader_target_supported(tool_key: &str, source_kind: &str) -> bool {
    if let Some(agent_id) = tool_key.strip_prefix("agent:") {
        return source_kind == "transcript"
            && crate::plugins::agent_rt::is_valid_agent_id(agent_id);
    }
    crate::coding::proxy_gateway::session_import::validate_reader_target(tool_key, source_kind)
        .is_ok()
}

/// Current routing state of every exact target one reader declares.
fn reader_target_statuses(
    record: &InstalledPluginRecord,
    reader: &crate::plugins::types::PluginReaderManifest,
    active: &HashMap<(String, String), super::ActivePluginReader>,
) -> Vec<ReaderTargetStatus> {
    reader
        .declared_exact_targets()
        .into_iter()
        .map(|(tool_key, source_kind)| {
            let target = (tool_key.clone(), source_kind.clone());
            if !record.enabled {
                return ReaderTargetStatus {
                    tool_key,
                    source_kind,
                    status: "disabled".to_string(),
                    shadowed_by_plugin_id: None,
                };
            }
            if !reader_target_supported(&tool_key, &source_kind) {
                return ReaderTargetStatus {
                    tool_key,
                    source_kind,
                    status: "unsupported".to_string(),
                    shadowed_by_plugin_id: None,
                };
            }
            match active.get(&target) {
                Some(owner)
                    if owner.plugin_id == record.id && owner.reader_id == reader.id =>
                {
                    ReaderTargetStatus {
                        tool_key,
                        source_kind,
                        status: "active".to_string(),
                        shadowed_by_plugin_id: None,
                    }
                }
                Some(owner) => ReaderTargetStatus {
                    tool_key,
                    source_kind,
                    status: "shadowed".to_string(),
                    shadowed_by_plugin_id: Some(owner.plugin_id.clone()),
                },
                None => ReaderTargetStatus {
                    tool_key,
                    source_kind,
                    status: "disabled".to_string(),
                    shadowed_by_plugin_id: None,
                },
            }
        })
        .collect()
}

// ---- transport --------------------------------------------------------------

struct WorkerTransport {
    job_id: u64,
    registry: Arc<WorkerRegistry>,
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
    lines: Option<Receiver<Result<String, ReaderError>>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    timeouts: ReaderTimeouts,
    job_started: Instant,
    next_id: u64,
    /// Set by the sandbox while it runs one host primitive; every blocking
    /// receive checks it so a silent worker cannot outlive the caller budget.
    operation_deadline: Arc<Mutex<Option<Instant>>>,
}

impl WorkerTransport {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        job_id: u64,
        plugin_id: &str,
        program: &Path,
        entry: Option<&Path>,
        working_dir: &Path,
        registry: Arc<WorkerRegistry>,
        log_sink: ReaderLogSink,
        timeouts: ReaderTimeouts,
        operation_deadline: Arc<Mutex<Option<Instant>>>,
    ) -> Result<Self, ReaderError> {
        let mut command = Command::new(program);
        if let Some(entry) = entry {
            command.arg(entry);
        }
        command
            .current_dir(working_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.env_clear();
        for key in PASSTHROUGH_ENV {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        apply_create_no_window(&mut command);

        let mut child = command.spawn().map_err(|error| {
            ReaderError::runtime_missing(format!(
                "Failed to start the reader runtime '{}': {error}",
                program.display()
            ))
        })?;
        let stdin = child.stdin.take();
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                kill_and_reap(&mut child);
                return Err(ReaderError::worker_crashed(
                    "The reader worker did not expose stdout",
                ));
            }
        };
        let stderr = match child.stderr.take() {
            Some(stderr) => stderr,
            None => {
                kill_and_reap(&mut child);
                return Err(ReaderError::worker_crashed(
                    "The reader worker did not expose stderr",
                ));
            }
        };

        let (sender, receiver) = mpsc::sync_channel(4);
        let stdout_thread = spawn_stdout_reader(stdout, sender);
        let stderr_thread = spawn_stderr_reader(stderr, log_sink, plugin_id.to_string());

        let child = Arc::new(Mutex::new(child));
        let cancel = Arc::new(AtomicBool::new(false));
        registry.register(
            job_id,
            ActiveWorkerHandle {
                plugin_id: plugin_id.to_string(),
                cancelled: Arc::clone(&cancel),
                child: Arc::clone(&child),
            },
        );

        Ok(Self {
            job_id,
            registry,
            child,
            stdin,
            lines: Some(receiver),
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            cancel,
            timeouts,
            job_started: Instant::now(),
            next_id: 1,
            operation_deadline,
        })
    }

    fn check_cancelled(&self) -> Result<(), ReaderError> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(ReaderError::cancelled());
        }
        Ok(())
    }

    fn send_request(&mut self, op: &str, params: Value) -> Result<u64, ReaderError> {
        self.check_cancelled()?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let line = encode_request(id, op, params);
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| ReaderError::worker_crashed("The reader worker stdin is closed"))?;
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|error| {
                ReaderError::worker_crashed(format!(
                    "Failed to write to the reader worker: {error}"
                ))
            })?;
        Ok(id)
    }

    fn recv_response(
        &self,
        expected_id: u64,
        idle: Duration,
    ) -> Result<super::protocol::WireResponse, ReaderError> {
        let mut progress_frames = 0usize;
        self.recv_response_with_progress_budget(expected_id, idle, &mut progress_frames)
    }

    fn recv_response_with_progress_budget(
        &self,
        expected_id: u64,
        idle: Duration,
        progress_frames: &mut usize,
    ) -> Result<super::protocol::WireResponse, ReaderError> {
        let mut idle_deadline = Instant::now() + idle;
        // `None` disables only the total budget: the idle deadline alone still
        // reclaims a silent worker, and the 100 ms slices below keep checking
        // the cancellation flag.
        let job_deadline = self
            .timeouts
            .job
            .map(|job| self.job_started + job);
        let lines = self
            .lines
            .as_ref()
            .ok_or_else(|| ReaderError::worker_crashed("The reader worker channel is closed"))?;
        loop {
            self.check_cancelled()?;
            let now = Instant::now();
            if job_deadline.is_some_and(|job| now >= job) {
                return Err(ReaderError::timeout("The reader job exceeded its time budget"));
            }
            if now >= idle_deadline {
                return Err(ReaderError::timeout(
                    "The reader worker did not answer in time",
                ));
            }
            let operation_deadline = *self
                .operation_deadline
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if operation_deadline.is_some_and(|deadline| now >= deadline) {
                return Err(ReaderError::timeout(
                    "The reader operation exceeded the caller deadline",
                ));
            }
            // `progress` frames refresh only the idle deadline. The job and
            // caller deadlines deliberately keep running so a worker cannot
            // keep one operation alive forever with keep-alive frames.
            let deadline = operation_deadline
                .map_or(idle_deadline, |operation| idle_deadline.min(operation))
                .min(job_deadline.unwrap_or(idle_deadline));
            let wait = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(100));
            match lines.recv_timeout(wait) {
                Ok(Ok(line)) => {
                    let response = decode_response(&line)?;
                    if response.id != expected_id {
                        return Err(ReaderError::protocol_error(format!(
                            "Worker replied to request {} while {expected_id} was pending",
                            response.id
                        )));
                    }
                    if response.error.is_none()
                        && response.event.as_deref() == Some("progress")
                    {
                        *progress_frames += 1;
                        if *progress_frames > super::protocol::MAX_PROGRESS_FRAMES_PER_OP {
                            return Err(ReaderError::resource_limit(format!(
                                "The reader worker sent more than {} progress frames for one \
                                 operation",
                                super::protocol::MAX_PROGRESS_FRAMES_PER_OP
                            )));
                        }
                        idle_deadline = Instant::now() + idle;
                        continue;
                    }
                    return Ok(response);
                }
                Ok(Err(error)) => return Err(error),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    if self.cancel.load(Ordering::SeqCst) {
                        return Err(ReaderError::cancelled());
                    }
                    return Err(ReaderError::worker_crashed(
                        "The reader worker exited before replying",
                    ));
                }
            }
        }
    }

    fn request(
        &mut self,
        op: &str,
        params: Value,
        idle: Duration,
    ) -> Result<super::protocol::WireResponse, ReaderError> {
        let id = self.send_request(op, params)?;
        self.recv_response(id, idle)
    }

    fn shutdown_protocol(&mut self) -> Result<(), ReaderError> {
        let response = self.request("shutdown", json!({}), self.timeouts.terminate)?;
        if let Some(error) = response.error {
            return Err(error);
        }
        response.require_event("shutdown")
    }
}

impl Drop for WorkerTransport {
    fn drop(&mut self) {
        self.registry.unregister(self.job_id);
        // Drop the receiver before joining: the stdout thread may be blocked
        // sending into a full bounded channel.
        self.lines.take();
        self.stdin.take();
        let exited = {
            let deadline = Instant::now() + self.timeouts.terminate;
            loop {
                let status = lock_child(&self.child).try_wait();
                match status {
                    Ok(Some(_)) => break true,
                    Ok(None) => {}
                    Err(_) => break true,
                }
                if Instant::now() >= deadline {
                    break false;
                }
                thread::sleep(Duration::from_millis(10));
            }
        };
        if !exited {
            let mut child = lock_child(&self.child);
            child.kill().ok();
            child.wait().ok();
        }
        if let Some(thread) = self.stdout_thread.take() {
            thread.join().ok();
        }
        if let Some(thread) = self.stderr_thread.take() {
            thread.join().ok();
        }
    }
}

// ---- session ----------------------------------------------------------------

impl std::fmt::Debug for PluginSourceReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let active = self
            .transport_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some();
        formatter
            .debug_struct("PluginSourceReader")
            .field("protocol_version", &self.protocol_version)
            .field("capabilities", &self.capabilities)
            .field("runtime_path", &self.runtime_path)
            .field("runtime_source", &self.runtime_source)
            .field("active", &active)
            .finish()
    }
}

/// A live worker-backed reader session.
///
/// One session serves one job and may read several files in sequence. The
/// worker is moved into the stream returned by [`SourceReaderSession::open_read`]
/// and is only put back here once that stream reached a verified `read_end`;
/// an abandoned or broken stream takes its (desynchronized) worker down with
/// it instead of feeding it the next request.
pub struct PluginSourceReader {
    transport_slot: Arc<Mutex<Option<WorkerTransport>>>,
    roots: HashMap<String, ReaderRootSpec>,
    root_specs: Vec<ReaderRootSpec>,
    protocol_version: u32,
    capabilities: Vec<String>,
    runtime_path: PathBuf,
    runtime_source: String,
    timeouts: ReaderTimeouts,
    /// `None` disables the per-file limit for this session.
    max_file_bytes: Option<u64>,
    plugin_id: String,
    reader_id: String,
    /// Set by `shutdown`; a closed session never rebuilds its worker.
    closed: bool,
    restarts_used: usize,
    /// Injected by `ReaderManager`; `None` makes the session single-shot.
    reconnect: Option<Box<dyn Fn() -> Result<WorkerTransport, ReaderError> + Send>>,
    /// Shared with the transport so the sandbox can bound one host call.
    operation_deadline: Arc<Mutex<Option<Instant>>>,
}

impl PluginSourceReader {
    #[allow(clippy::too_many_arguments)]
    fn initialize(
        transport: WorkerTransport,
        roots: &[ReaderRootSpec],
        runtime_path: PathBuf,
        runtime_source: String,
        timeouts: ReaderTimeouts,
        max_file_bytes: Option<u64>,
        plugin_id: &str,
        reader_id: &str,
        reconnect: Option<Box<dyn Fn() -> Result<WorkerTransport, ReaderError> + Send>>,
        operation_deadline: Arc<Mutex<Option<Instant>>>,
    ) -> Result<Self, ReaderError> {
        let (transport, protocol_version, capabilities) =
            Self::handshake(transport, roots, timeouts)?;
        let root_map = roots
            .iter()
            .cloned()
            .map(|root| (root.root_id.clone(), root))
            .collect();

        Ok(Self {
            transport_slot: Arc::new(Mutex::new(Some(transport))),
            roots: root_map,
            root_specs: roots.to_vec(),
            protocol_version: protocol_version as u32,
            capabilities,
            runtime_path,
            runtime_source,
            timeouts,
            max_file_bytes,
            plugin_id: plugin_id.to_string(),
            reader_id: reader_id.to_string(),
            closed: false,
            restarts_used: 0,
            reconnect,
            operation_deadline,
        })
    }

    /// Send `initialize` and validate the handshake replies.
    fn handshake(
        mut transport: WorkerTransport,
        roots: &[ReaderRootSpec],
        timeouts: ReaderTimeouts,
    ) -> Result<(WorkerTransport, u64, Vec<String>), ReaderError> {
        let root_payload = roots
            .iter()
            .map(|root| {
                json!({
                    "rootId": root.root_id,
                    "path": root.path.to_string_lossy(),
                    "mode": match root.mode {
                        ReaderRootMode::Dir => "dir",
                        ReaderRootMode::File => "file",
                    },
                })
            })
            .collect::<Vec<_>>();
        let response = transport.request(
            "initialize",
            json!({ "roots": root_payload }),
            timeouts.handshake,
        )?;
        if let Some(error) = response.error {
            return Err(error);
        }
        response.require_event("initialize")?;
        let protocol_version = require_u64(&response.payload, "protocolVersion")
            .map_err(|_| ReaderError::protocol_error("initialize is missing protocolVersion"))?;
        if protocol_version != u64::from(PROTOCOL_VERSION) {
            return Err(ReaderError::protocol_error(format!(
                "Worker speaks protocol {protocol_version}; expected {PROTOCOL_VERSION}"
            )));
        }
        let capabilities = string_array(&response.payload, "capabilities");
        Ok((transport, protocol_version, capabilities))
    }

    /// Replace a worker that died mid-file with a freshly initialized one.
    ///
    /// The transport of a broken stream is already gone (its `Drop` killed
    /// the sidecar), so the next request must start a new sidecar instead of
    /// failing the whole session. A plugin that was disabled, uninstalled or
    /// explicitly cancelled since this session opened is never resurrected.
    fn ensure_active_transport(&mut self) -> Result<(), ReaderError> {
        {
            let slot = self
                .transport_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if slot.is_some() {
                return Ok(());
            }
        }
        if self.closed {
            return Err(ReaderError::worker_crashed(
                "The reader session was shut down",
            ));
        }
        let Some(reconnect) = self.reconnect.as_ref() else {
            return Err(ReaderError::worker_crashed(
                "The reader session is no longer active",
            ));
        };
        if self.restarts_used >= MAX_SESSION_RECONNECTS {
            return Err(ReaderError::worker_crashed(
                "The reader session is no longer active",
            ));
        }
        self.restarts_used += 1;
        let restarts_used = self.restarts_used;
        let transport = reconnect()?;
        let (transport, protocol_version, capabilities) =
            Self::handshake(transport, &self.root_specs, self.timeouts)?;
        if protocol_version != u64::from(self.protocol_version) {
            return Err(ReaderError::protocol_error(format!(
                "Reconnected worker speaks protocol {protocol_version}; expected {}",
                self.protocol_version
            )));
        }
        self.capabilities = capabilities;
        *self
            .transport_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(transport);
        log::warn!(
            "Reader session for plugin '{}' reader '{}' reconnected (restart {}/{})",
            self.plugin_id,
            self.reader_id,
            restarts_used,
            MAX_SESSION_RECONNECTS
        );
        Ok(())
    }

    pub fn protocol_version(&self) -> u32 {
        self.protocol_version
    }

    pub fn capabilities(&self) -> &[String] {
        &self.capabilities
    }

    pub fn runtime_path(&self) -> &Path {
        &self.runtime_path
    }

    pub fn runtime_source(&self) -> &str {
        &self.runtime_source
    }

    /// Send `shutdown` and wait briefly for the acknowledgement. The worker is
    /// always killed and reaped afterwards, even when the acknowledgement
    /// never arrives.
    pub fn shutdown(&mut self) -> Result<(), ReaderError> {
        // A shutdown is final: later requests must not spawn a replacement
        // worker, even if one of them is still queued behind a broken stream.
        self.closed = true;
        let transport = self
            .transport_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let Some(mut transport) = transport else {
            return Ok(());
        };
        let result = transport.shutdown_protocol();
        drop(transport);
        result
    }

    fn with_transport<T>(
        &mut self,
        operation: impl FnOnce(&mut WorkerTransport) -> Result<T, ReaderError>,
    ) -> Result<T, ReaderError> {
        self.ensure_active_transport()?;
        let mut slot = self
            .transport_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let transport = slot
            .as_mut()
            .ok_or_else(|| ReaderError::worker_crashed("The reader session is no longer active"))?;
        let result = operation(transport);
        if result.is_err() {
            // A protocol error, timeout or dead child leaves the worker
            // desynchronized. Kill it now; the next call rebuilds on demand.
            slot.take();
        }
        result
    }

    fn root(&self, root_id: &str) -> Result<&ReaderRootSpec, ReaderError> {
        self.roots
            .get(root_id)
            .ok_or_else(|| ReaderError::not_found(format!("Unknown reader root '{root_id}'")))
    }

    /// Shared implementation of `open_read` / `open_read_range`.
    ///
    /// `range` carries `(offset, max_bytes)` only when the worker advertised
    /// `range_read`. The request then includes the offset and segment limit and
    /// `read_start` must echo the same `rangeStart`; the chunk reader stays
    /// segment-relative (`expected_size = size`, offset 0) in both modes.
    fn open_read_stream(
        &mut self,
        root_id: &str,
        rel_path: &str,
        range: Option<(u64, Option<u64>)>,
    ) -> Result<(ReaderStream, u64, u64), ReaderError> {
        let root = self.root(root_id)?.clone();
        if !rel_path.is_empty() {
            validate_rel_path(rel_path)?;
        }
        self.ensure_active_transport()?;
        let timeouts = self.timeouts;
        let mut slot = self
            .transport_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (expected_id, size, meta, total_size, stream_offset, progress_frames) = {
            let transport = slot
                .as_mut()
                .ok_or_else(|| {
                    ReaderError::worker_crashed("The reader session is no longer active")
                })?;
            let mut params = json!({
                "rootId": root_id,
                "relPath": rel_path,
            });
            match range {
                Some((offset, max_bytes)) => {
                    params["offset"] = json!(offset);
                    let requested = max_bytes.unwrap_or_else(|| {
                        self.max_file_bytes
                            .unwrap_or(super::UNLIMITED_WIRE_MAX_FILE_BYTES)
                    });
                    let effective = self
                        .max_file_bytes
                        .map_or(requested, |limit| requested.min(limit));
                    params["maxBytes"] = json!(effective);
                }
                None => {
                    // A v1 worker keeps its own `size > params.maxBytes` guard.
                    // When the user disabled the limit, pass
                    // `Number.MAX_SAFE_INTEGER` so that guard passes inside JS
                    // integer precision without a protocol change.
                    let max_bytes_param = self
                        .max_file_bytes
                        .unwrap_or(super::UNLIMITED_WIRE_MAX_FILE_BYTES);
                    params["maxBytes"] = json!(max_bytes_param);
                }
            }
            let expected_id = match transport.send_request("read", params) {
                Ok(expected_id) => expected_id,
                Err(error) => {
                    slot.take();
                    return Err(error);
                }
            };
            let mut progress_frames = 0usize;
            let start = match transport.recv_response_with_progress_budget(
                expected_id,
                timeouts.idle,
                &mut progress_frames,
            ) {
                Ok(start) => start,
                Err(error) => {
                    slot.take();
                    return Err(error);
                }
            };
            if let Some(error) = start.error {
                // A well-formed refusal leaves the worker in sync, so the
                // session stays usable for the next file.
                return Err(error);
            }
            if let Err(error) = start.require_event("read_start") {
                // Anything else means the stream semantics are broken; never
                // hand a desynchronized worker to the next request.
                slot.take();
                return Err(error);
            }
            let (Ok(size), Ok(modified_nanos)) = (
                require_u64(&start.payload, "size"),
                require_u64(&start.payload, "mtimeNanos"),
            ) else {
                slot.take();
                return Err(ReaderError::protocol_error(
                    "read_start is missing its size or mtimeNanos",
                ));
            };
            let file_id = optional_string(&start.payload, "fileId");
            let (total_size, stream_offset) = match range {
                Some((offset, _)) => {
                    let total_size = start
                        .payload
                        .get("totalSize")
                        .and_then(Value::as_u64)
                        .unwrap_or(size);
                    let range_start = start
                        .payload
                        .get("rangeStart")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    if range_start != offset {
                        slot.take();
                        return Err(ReaderError::protocol_error(format!(
                            "read_start rangeStart {range_start} does not match the requested \
                             offset {offset}"
                        )));
                    }
                    // A range that starts past EOF may legitimately report a
                    // zero-length segment; only an actual overflow is invalid.
                    if size > 0 && total_size < offset.saturating_add(size) {
                        slot.take();
                        return Err(ReaderError::protocol_error(format!(
                            "read_start reports {size} bytes at offset {offset} for a \
                             {total_size}-byte file"
                        )));
                    }
                    (total_size, range_start)
                }
                None => (size, 0),
            };
            let meta = FileMeta {
                size,
                modified_nanos,
                file_id,
            };
            (expected_id, size, meta, total_size, stream_offset, progress_frames)
        };
        if let Some(limit) = self.max_file_bytes {
            // A ranged read's `size` is only the segment; the configured limit
            // applies to the whole file.
            let file_size = if range.is_some() { total_size } else { size };
            if file_size > limit {
                // The worker already began streaming. Stop it instead of
                // leaving unread chunk frames in front of the next request.
                slot.take();
                return Err(ReaderError::resource_limit(format!(
                    "File '{rel_path}' is {file_size} bytes; the configured reader limit is {limit}"
                )));
            }
        }
        let transport = slot
            .take()
            .ok_or_else(|| ReaderError::worker_crashed("The reader session lost its worker"))?;
        drop(slot);
        let reader = WorkerChunkReader {
            transport: Some(transport),
            return_slot: Arc::clone(&self.transport_slot),
            expected_id,
            expected_size: size,
            expected_offset: 0,
            next_seq: 0,
            bytes_read: 0,
            hasher: Sha256::new(),
            pending: Vec::new(),
            pending_pos: 0,
            finished: false,
            timeouts,
            root_id: root.root_id,
            max_file_bytes: self.max_file_bytes,
            progress_frames,
        };
        Ok((
            ReaderStream {
                meta,
                reader: Box::new(BufReader::new(reader)),
            },
            total_size,
            stream_offset,
        ))
    }
}

impl Drop for PluginSourceReader {
    fn drop(&mut self) {
        // Closing stdin lets a worker that is waiting for a request exit on
        // its own; WorkerTransport::drop kills it after the 2 s grace period.
        // A transport currently owned by a read stream is left to that stream.
        self.transport_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
    }
}

impl SourceReaderSession for PluginSourceReader {
    fn discover(
        &mut self,
        root_id: &str,
        extensions: &[&str],
    ) -> Result<Vec<DiscoveredFile>, ReaderError> {
        // Validate the root before sending so a typo cannot reach plugin code.
        self.root(root_id)?;
        let timeouts = self.timeouts;
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();
        let mut discovered = Vec::new();
        loop {
            let mut params = json!({
                "rootId": root_id,
                "extensions": extensions,
            });
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let response = self
                .with_transport(|transport| transport.request("discover", params, timeouts.idle))?;
            if let Some(error) = response.error {
                return Err(error);
            }
            response.require_event("discover")?;
            let entries = response
                .payload
                .get("entries")
                .and_then(Value::as_array)
                .ok_or_else(|| ReaderError::protocol_error("discover is missing its entries"))?;
            if entries.len() > super::DISCOVER_PAGE_LIMIT {
                return Err(ReaderError::resource_limit(format!(
                    "discover page has {} entries (limit {})",
                    entries.len(),
                    super::DISCOVER_PAGE_LIMIT
                )));
            }
            for entry in entries {
                discovered.push(parse_discovered_file(entry, &self.roots, root_id)?);
            }
            if discovered.len() > super::protocol::MAX_DISCOVERED_ENTRIES {
                return Err(ReaderError::resource_limit(format!(
                    "discover returned more than {} entries",
                    super::protocol::MAX_DISCOVERED_ENTRIES
                )));
            }
            let complete = response
                .payload
                .get("complete")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    ReaderError::protocol_error("discover is missing its complete flag")
                })?;
            if complete {
                return Ok(discovered);
            }
            let next = optional_cursor(&response.payload, "nextCursor").ok_or_else(|| {
                ReaderError::protocol_error("discover is incomplete but has no nextCursor")
            })?;
            if !seen_cursors.insert(next.clone()) {
                return Err(ReaderError::protocol_error(
                    "discover repeated a cursor without making progress",
                ));
            }
            cursor = Some(next);
        }
    }

    fn stat(&mut self, root_id: &str, rel_path: &str) -> Result<FileMeta, ReaderError> {
        self.root(root_id)?;
        if !rel_path.is_empty() {
            validate_rel_path(rel_path)?;
        }
        let timeouts = self.timeouts;
        let response = self.with_transport(|transport| {
            transport.request(
                "stat",
                json!({ "rootId": root_id, "relPath": rel_path }),
                timeouts.idle,
            )
        })?;
        if let Some(error) = response.error {
            return Err(error);
        }
        response.require_event("stat")?;
        Ok(FileMeta {
            size: require_u64(&response.payload, "size")?,
            modified_nanos: require_u64(&response.payload, "mtimeNanos")?,
            file_id: optional_string(&response.payload, "fileId"),
        })
    }

    fn open_read(
        &mut self,
        root_id: &str,
        rel_path: &str,
    ) -> Result<ReaderStream, ReaderError> {
        self.open_read_stream(root_id, rel_path, None)
            .map(|(stream, _, _)| stream)
    }

    fn open_read_range(
        &mut self,
        root_id: &str,
        rel_path: &str,
        offset: u64,
        max_bytes: Option<u64>,
    ) -> Result<ReaderRangeStream, ReaderError> {
        let supports_range = self
            .capabilities
            .iter()
            .any(|capability| capability == "range_read");
        if !supports_range {
            // Legacy v1 workers have no range protocol; the caller skips the
            // prefix from a whole-file stream.
            let stream = self.open_read(root_id, rel_path)?;
            let total_size = stream.meta.size;
            return Ok(ReaderRangeStream {
                stream,
                stream_offset: 0,
                total_size,
            });
        }
        let (stream, total_size, stream_offset) =
            self.open_read_stream(root_id, rel_path, Some((offset, max_bytes)))?;
        Ok(ReaderRangeStream {
            stream,
            stream_offset,
            total_size,
        })
    }

    fn set_operation_deadline(&mut self, deadline: Option<Instant>) {
        *self
            .operation_deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = deadline;
    }

    fn shutdown(&mut self) -> Result<(), ReaderError> {
        // Call the inherent method explicitly: the trait method would resolve
        // back to this implementation.
        PluginSourceReader::shutdown(self)
    }
}

fn parse_discovered_file(
    entry: &Value,
    roots: &HashMap<String, ReaderRootSpec>,
    requested_root_id: &str,
) -> Result<DiscoveredFile, ReaderError> {
    // The root is implied by the `discover` request; a worker may omit it.
    // Naming a *different* root is a protocol violation, not a preference.
    let root_id = optional_string(entry, "rootId").unwrap_or_else(|| requested_root_id.to_string());
    if root_id != requested_root_id {
        return Err(ReaderError::protocol_error(format!(
            "discover returned root '{root_id}' while '{requested_root_id}' was requested"
        )));
    }
    let root = roots.get(&root_id).ok_or_else(|| {
        ReaderError::protocol_error(format!(
            "discover returned an unknown root id '{root_id}'"
        ))
    })?;
    let rel_path = validate_rel_path(&require_string(entry, "relPath")?)?;
    let logical_path = match root.mode {
        // Join segment by segment. `root.path.join("a/b")` keeps the forward
        // slashes inside the final component on Windows, which would change
        // `source_identity`'s SHA-256 and split one file into two ledgers.
        ReaderRootMode::Dir => {
            let mut path = root.path.clone();
            for segment in rel_path.split('/') {
                path.push(segment);
            }
            path
        }
        ReaderRootMode::File => root.path.clone(),
    };
    // `mtimeNanos` is the canonical wire spelling; `modifiedNanos` was the
    // first name and stays accepted for already-shipped readers.
    let modified_nanos = entry
        .get("mtimeNanos")
        .and_then(Value::as_u64)
        .or_else(|| entry.get("modifiedNanos").and_then(Value::as_u64))
        .ok_or_else(|| {
            ReaderError::protocol_error("discover entry is missing its mtimeNanos")
        })?;
    Ok(DiscoveredFile {
        root_id,
        logical_path,
        rel_path,
        size: require_u64(entry, "size")?,
        modified_nanos,
        file_id: optional_string(entry, "fileId"),
    })
}

/// Incremental reader for one `read` operation.
struct WorkerChunkReader {
    /// `None` only while this reader is being dropped after handing the
    /// transport back to its session.
    transport: Option<WorkerTransport>,
    return_slot: Arc<Mutex<Option<WorkerTransport>>>,
    expected_id: u64,
    expected_size: u64,
    expected_offset: u64,
    next_seq: u64,
    bytes_read: u64,
    hasher: Sha256,
    pending: Vec<u8>,
    pending_pos: usize,
    finished: bool,
    timeouts: ReaderTimeouts,
    root_id: String,
    /// Redundant with `expected_size` (which already passed the host check),
    /// but keeps a misbehaving worker from ever streaming past the configured
    /// limit if a future change relaxes the `read_start` check.
    max_file_bytes: Option<u64>,
    /// Shared per-operation `progress` frame counter across `read_start`,
    /// `read_chunk` and `read_end` so streaming progress frames cannot bypass
    /// [`MAX_PROGRESS_FRAMES_PER_OP`].
    progress_frames: usize,
}

impl Drop for WorkerChunkReader {
    fn drop(&mut self) {
        // Only a stream that verified `read_end` leaves the worker in a state
        // where the next request can be sent. An abandoned, truncated or
        // desynchronized stream drops its worker here instead (the child is
        // killed and reaped by `WorkerTransport::drop`).
        if !self.finished {
            return;
        }
        if let Some(transport) = self.transport.take() {
            *self
                .return_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(transport);
        }
    }
}

impl WorkerChunkReader {
    fn io_error(error: ReaderError) -> io::Error {
        let kind = match error.code() {
            "cancelled" => io::ErrorKind::Interrupted,
            "timeout" => io::ErrorKind::TimedOut,
            // A truncated worker stream is a failure, not the "last line has
            // no newline yet" signal that parsers treat as `pending`.
            "source_truncated" => io::ErrorKind::InvalidData,
            "worker_crashed" => io::ErrorKind::UnexpectedEof,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, error.to_string())
    }

    fn fill_next_chunk(&mut self) -> io::Result<()> {
        if self.finished {
            return Ok(());
        }
        let Some(transport) = self.transport.as_mut() else {
            return Err(Self::io_error(ReaderError::worker_crashed(
                "The reader stream lost its worker",
            )));
        };
        let response = transport
            .recv_response_with_progress_budget(
                self.expected_id,
                self.timeouts.idle,
                &mut self.progress_frames,
            )
            .map_err(|error| {
                let error = if error.code() == "worker_crashed" {
                    ReaderError::source_truncated(format!(
                        "Reader root '{}' ended before read_end",
                        self.root_id
                    ))
                } else {
                    error
                };
                Self::io_error(error)
            })?;
        if let Some(error) = response.error {
            return Err(Self::io_error(error));
        }
        match response.event.as_deref() {
            Some("read_chunk") => {
                let seq = require_u64(&response.payload, "seq").map_err(Self::io_error)?;
                if seq != self.next_seq {
                    return Err(Self::io_error(ReaderError::protocol_error(format!(
                        "read_chunk seq {seq} arrived while {} was expected",
                        self.next_seq
                    ))));
                }
                let offset = require_u64(&response.payload, "offset").map_err(Self::io_error)?;
                if offset != self.expected_offset {
                    return Err(Self::io_error(ReaderError::protocol_error(format!(
                        "read_chunk offset {offset} does not follow {}",
                        self.expected_offset
                    ))));
                }
                let encoded = require_string(&response.payload, "b64").map_err(Self::io_error)?;
                let bytes = decode_chunk(&encoded).map_err(Self::io_error)?;
                if bytes.is_empty() {
                    return Err(Self::io_error(ReaderError::protocol_error(
                        "read_chunk decoded to an empty chunk",
                    )));
                }
                let end = self
                    .expected_offset
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(|| {
                        Self::io_error(ReaderError::protocol_error(
                            "read_chunk offset overflowed",
                        ))
                    })?;
                if end > self.expected_size {
                    return Err(Self::io_error(ReaderError::protocol_error(format!(
                        "read_chunk exceeds the declared size {}",
                        self.expected_size
                    ))));
                }
                if let Some(limit) = self.max_file_bytes {
                    if end > limit {
                        return Err(Self::io_error(ReaderError::resource_limit(format!(
                            "The reader stream exceeded the configured file limit of {limit} bytes"
                        ))));
                    }
                }
                self.hasher.update(&bytes);
                self.bytes_read += bytes.len() as u64;
                self.expected_offset = end;
                self.next_seq += 1;
                self.pending = bytes;
                self.pending_pos = 0;
                Ok(())
            }
            Some("read_end") => {
                let total = require_u64(&response.payload, "totalBytes").map_err(Self::io_error)?;
                let expected_sha =
                    require_string(&response.payload, "sha256").map_err(Self::io_error)?;
                if total != self.expected_size || self.bytes_read != self.expected_size {
                    return Err(Self::io_error(ReaderError::source_truncated(format!(
                        "read_end reported {total} bytes after {} were read (expected {})",
                        self.bytes_read, self.expected_size
                    ))));
                }
                let actual_sha = format!("{:x}", self.hasher.clone().finalize());
                if !expected_sha.eq_ignore_ascii_case(&actual_sha) {
                    return Err(Self::io_error(ReaderError::protocol_error(format!(
                        "read_end sha256 mismatch: worker {expected_sha}, host {actual_sha}"
                    ))));
                }
                self.finished = true;
                Ok(())
            }
            Some(event) => Err(Self::io_error(ReaderError::protocol_error(format!(
                "Unexpected '{event}' frame while reading"
            )))),
            None => Err(Self::io_error(ReaderError::protocol_error(
                "Unexpected error frame while reading",
            ))),
        }
    }
}

impl Read for WorkerChunkReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.pending_pos >= self.pending.len() {
            if self.finished {
                return Ok(0);
            }
            self.fill_next_chunk()?;
        }
        let available = self.pending.len() - self.pending_pos;
        let amount = available.min(buffer.len());
        buffer[..amount]
            .copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + amount]);
        self.pending_pos += amount;
        Ok(amount)
    }
}

// ---- threads ----------------------------------------------------------------

fn spawn_stdout_reader(
    stdout: ChildStdout,
    sender: SyncSender<Result<String, ReaderError>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_protocol_line(&mut reader) {
                Ok(Some(line)) => {
                    if line.trim().is_empty() {
                        continue;
                    }
                    if sender.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    sender.send(Err(error)).ok();
                    break;
                }
            }
        }
    })
}

fn read_protocol_line(reader: &mut impl BufRead) -> Result<Option<String>, ReaderError> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().map_err(|error| {
            ReaderError::worker_crashed(format!("Failed to read reader stdout: {error}"))
        })?;
        if available.is_empty() {
            break;
        }
        if let Some(position) = available.iter().position(|byte| *byte == b'\n') {
            if line.len() + position + 1 > MAX_WIRE_LINE_BYTES {
                return Err(ReaderError::protocol_error(format!(
                    "Worker response line exceeds {MAX_WIRE_LINE_BYTES} bytes"
                )));
            }
            line.extend_from_slice(&available[..=position]);
            reader.consume(position + 1);
            break;
        }
        if line.len() + available.len() > MAX_WIRE_LINE_BYTES {
            return Err(ReaderError::protocol_error(format!(
                "Worker response line exceeds {MAX_WIRE_LINE_BYTES} bytes"
            )));
        }
        line.extend_from_slice(available);
        let amount = available.len();
        reader.consume(amount);
    }
    if line.is_empty() {
        return Ok(None);
    }
    while line
        .last()
        .is_some_and(|byte| matches!(*byte, b'\n' | b'\r'))
    {
        line.pop();
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|error| ReaderError::protocol_error(format!("Reader stdout is not UTF-8: {error}")))
}

fn spawn_stderr_reader(
    stderr: ChildStderr,
    log_sink: ReaderLogSink,
    plugin_id: String,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut kept = 0usize;
        loop {
            let remaining = super::MAX_STDERR_BYTES.saturating_sub(kept);
            let line = match read_limited_line(&mut reader, remaining) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(_) => break,
            };
            if line.is_empty() {
                continue;
            }
            kept += line.len();
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            let redacted = redact_secrets(text);
            log_sink(
                &format!("reader:{plugin_id}"),
                "warn",
                &redacted,
            );
        }
    })
}

/// Read one stderr line, keeping at most `limit` bytes but draining the rest
/// of the line. This keeps a hostile worker from allocating unbounded memory.
fn read_limited_line(reader: &mut impl BufRead, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let mut saw_any = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(saw_any.then_some(line));
        }
        saw_any = true;
        if let Some(position) = available.iter().position(|byte| *byte == b'\n') {
            let room = limit.saturating_sub(line.len());
            let take = (position + 1).min(room);
            line.extend_from_slice(&available[..take]);
            reader.consume(position + 1);
            return Ok(Some(line));
        }
        let room = limit.saturating_sub(line.len());
        let take = available.len().min(room);
        line.extend_from_slice(&available[..take]);
        let amount = available.len();
        reader.consume(amount);
    }
}

// ---- helpers ----------------------------------------------------------------

fn runtime_probe_failure(error: String) -> ReaderRuntimePathProbe {
    ReaderRuntimePathProbe {
        ok: false,
        version: None,
        resolved_path: None,
        source: None,
        error: Some(error),
    }
}

/// Run `<path> --version` with a clean environment and a hard deadline.
async fn probe_runtime_executable(path: &Path) -> Result<String, String> {
    let mut command = tokio::process::Command::new(path);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("NODE_OPTIONS")
        .env_remove("BUN_OPTIONS")
        .env_remove("LD_PRELOAD")
        .env_remove("DYLD_INSERT_LIBRARIES")
        .env("DO_NOT_TRACK", "1");
    apply_create_no_window_tokio(&mut command);

    let output = match tokio::time::timeout(RUNTIME_PROBE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return Err(format!(
                "failed to run '{} --version': {error}",
                path.display()
            ))
        }
        Err(_) => return Err(format!("'{} --version' timed out", path.display())),
    };
    if !output.status.success() {
        let stderr = runtime_probe_stderr(&output.stderr);
        if stderr.is_empty() {
            return Err(format!(
                "'{} --version' exited with {}",
                path.display(),
                output.status
            ));
        }
        return Err(format!(
            "'{} --version' exited with {}: {stderr}",
            path.display(),
            output.status
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("'{} --version' printed nothing", path.display()))
}

/// A failed probe is user input, not a log: redact credentials and keep the
/// echoed stderr short enough for the settings strip.
fn runtime_probe_stderr(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let redacted = redact_secrets(text.trim());
    redacted
        .trim()
        .chars()
        .take(RUNTIME_PROBE_STDERR_LIMIT)
        .collect()
}

fn lock_child(child: &Mutex<Child>) -> std::sync::MutexGuard<'_, Child> {
    child
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn kill_and_reap(child: &mut Child) {
    child.kill().ok();
    child.wait().ok();
}
