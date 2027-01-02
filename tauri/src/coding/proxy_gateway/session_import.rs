use super::types::{
    GatewaySessionDedupeReportDto, GatewaySessionImportCli, GatewaySessionUsageImportInput,
    GatewaySessionUsageImportResult, GatewayUsageRecordedEvent, GatewayUsageTool,
    GatewayUsageToolFilter, SessionUsageGranularity, SessionUsageMetadata,
    DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS, MAX_SESSION_USAGE_SYNC_INTERVAL_SECS,
    MIN_SESSION_USAGE_SYNC_INTERVAL_SECS,
};
use super::usage_parser::TokenUsage;
use super::usage_stats::{
    calculate_session_costs_with_1h_and_tiers, format_decimal_cost,
};
use crate::db::SqliteDbState;
use crate::plugins::agent_rt::AgentManifest;
use crate::plugins::agent_sessions;
use crate::plugins::reader::{
    resolve_active_readers, ActivePluginReader, DiscoveredFile, NativeSourceReader,
    PluginSourceReader, ReaderError, ReaderRootMode, ReaderRootSpec, SourceReaderSession,
};
use crate::plugins::PluginManagerState;
use chrono::Utc;
use futures_util::FutureExt;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, UNIX_EPOCH};
use crate::host::{Emitter, Manager};
use walkdir::WalkDir;

mod antigravity;
mod cmdcode;
mod codebuddy;
mod cost_reconciliation;
mod dedupe_diag;
mod desktop;
mod devin;
mod dsh;
mod grok;
mod hermes;
mod kimi;
mod minimax;
mod musecode;
mod open_claw;
mod open_code;
mod parsers;
mod pi;
mod plugin_agent;
mod prime_agent;
mod qoder_cli;
mod qoder_context;
mod qoder_fork_logs;
mod qoder_ide;
mod qwencode;
mod reconciliation;
mod state_cache;
mod workbuddy_family;
mod zcode;
pub(crate) use state_cache::invalidate_caches;
use state_cache::{
    clear_cost_reconciliation_gate, combine_gate_hashes, cost_reconciliation_gate_matches,
    external_db_stamp_matches, load_single_state, record_cost_reconciliation_gate,
    record_external_db_stamp, sqlite_file_stamp, CostGateSignature, LazyLedger,
};
pub(super) fn mark_archived_contributions(conn: &Connection, cutoff: i64) -> Result<(), String> {
    reconciliation::mark_archived(conn, cutoff)
}

/// Read-only report over the most recent session rows and the exact matcher a
/// real sync uses. Never writes and never returns request/response bodies,
/// message text, paths or credentials; see [`dedupe_diag`].
pub fn diagnose_session_dedupe(
    db: &SqliteDbState,
    cli_key: Option<&GatewayUsageToolFilter>,
    limit: u32,
) -> Result<GatewaySessionDedupeReportDto, String> {
    dedupe_diag::diagnose_session_dedupe(db, cli_key, limit)
}

/// Wakes the background scanner when the saved interval / on-off toggle
/// changes, so a new cadence takes effect without restarting the app.
static SCHEDULE_NOTIFY: OnceLock<Arc<tokio::sync::Notify>> = OnceLock::new();

fn schedule_notify() -> Arc<tokio::sync::Notify> {
    SCHEDULE_NOTIFY
        .get_or_init(|| Arc::new(tokio::sync::Notify::new()))
        .clone()
}

/// Ask the running background scanner to re-read its interval and re-arm.
pub(super) fn notify_schedule_changed() {
    schedule_notify().notify_waiters();
}

fn clamp_schedule_interval_secs(secs: u64) -> u64 {
    if secs == 0 {
        DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS
    } else {
        secs.clamp(
            MIN_SESSION_USAGE_SYNC_INTERVAL_SECS,
            MAX_SESSION_USAGE_SYNC_INTERVAL_SECS,
        )
    }
}

fn schedule_interval_secs(db: &SqliteDbState) -> u64 {
    super::settings::load_settings_from_sqlite_state(db)
        .map(|settings| clamp_schedule_interval_secs(settings.session_usage_sync_interval_secs))
        // A settings read failure must not stop local usage collection; keep
        // the documented default cadence instead.
        .unwrap_or(DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS)
}

/// Wait for the next scanner round.
///
/// Returns `true` when a schedule change woke the wait (the caller must re-read
/// the interval and wait again) and `false` when the sleep elapsed and a scan
/// should run.
///
/// The waiter is registered with `Notified::enable()` **before**
/// `read_interval()` runs. `notify_waiters()` only wakes waiters registered at
/// that moment, so creating the future after the settings read left a window in
/// which a save was lost and the scanner kept the old cadence until the next
/// round. `enable()` closes that window: a notification that lands during the
/// read is already queued on this future and the `select!` observes it
/// immediately.
async fn wait_for_schedule_round(
    notify: &tokio::sync::Notify,
    read_interval: impl FnOnce() -> u64,
) -> bool {
    let mut notified = std::pin::pin!(notify.notified());
    notified.as_mut().enable();
    let seconds = read_interval();
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(seconds)) => false,
        _ = notified.as_mut() => true,
    }
}

const SESSION_SETTLE_SECONDS: i64 = 3;
const PROXY_MATCH_START_GRACE_SECONDS: i64 = 10;
const PROXY_MATCH_END_GRACE_SECONDS: i64 = 30;

// 索引表达式和过滤条件必须与 v30 迁移一致；完整 ID 校验排除后缀相同的非规范 ID。
const SCOPED_PROXY_ENVELOPE_LOOKUP: &str = "SELECT request_id FROM proxy_request_logs
     WHERE app_type = ?1
       AND substr(request_id, length('SESSION:' || app_type || ':' || provider_id || ':') + 1) = ?2
       AND request_id = 'SESSION:' || app_type || ':' || provider_id || ':' || ?2
       AND COALESCE(data_source, 'proxy') = 'proxy'
       AND request_kind = 'request'
       AND (?3 IS NULL OR request_id = ?3)
     LIMIT 1";

// Front short-circuit probe: enumerates proxy request rows only. Both the v45
// partial index `idx_proxy_native_match` and the v30 envelope index cover only
// `data_source='proxy'` request rows, so when no proxy row is unclaimed this
// never touches imported session history.
const LATE_PROXY_UNCLAIMED_LOOKUP: &str =
    "SELECT request_id, app_type, created_at, duration_ms, stream_outcome, status_code
     FROM proxy_request_logs
     WHERE COALESCE(data_source, 'proxy') = 'proxy' AND request_kind = 'request'";

// Heuristic candidate window query: served by
// `idx_request_logs_app_created_at(app_type, created_at DESC)`, so each merged
// time window is a bounded range scan and never walks session rows between two
// distant windows.
const LATE_PROXY_WINDOW_LOOKUP: &str =
    "SELECT request_id, app_type, model, input_tokens, output_tokens,
            cache_read_tokens, cache_creation_tokens, created_at, session_id
     FROM proxy_request_logs
     WHERE app_type = ?1 AND created_at >= ?2 AND created_at <= ?3
       AND data_source = 'session'
       AND COALESCE(json_extract(usage_metadata, '$.granularity'), 'request') = 'request'";

#[derive(Clone, Debug)]
struct SessionUsageRecord {
    metadata: SessionUsageMetadata,
    request_id: String,
    legacy_request_ids: Vec<String>,
    cli_key: GatewayUsageTool,
    /// Stored `app_type` when it is not `cli_key.as_str()`. Plugin agents use
    /// this to file rows under `agent:<id>` (or a shared `gateway.usageGroup`)
    /// while keeping `GatewayUsageTool::Agent` as the enum bucket.
    app_type_override: Option<String>,
    model: String,
    usage: TokenUsage,
    created_at: i64,
    session_id: String,
    reported_cost_usd: Option<String>,
    /// Working directory the CLI ran in, when the transcript records one. Proxy
    /// rows never carry it; usage-only tools without a readable cwd stay `None`
    /// and land in the "unknown project" bucket.
    project_path: Option<String>,
    /// Credits the provider billed for this call, when the transcript reports
    /// them. Only Qoder does today: its built-in routing writes zero tokens to
    /// disk and records Credits instead, so this is the only usage measure
    /// available there. Stored for every tool but not rendered yet.
    credits: Option<f64>,
    /// How long the model call took, when the transcript carries timestamps
    /// that bracket it. This is an estimate derived from local events, never a
    /// gateway HTTP measurement; `None` means the transcript has no usable
    /// start/end pair.
    duration_ms: Option<u64>,
    /// Time from request start to first output chunk/token, when the native
    /// store or transcript records a reliable mark (`None` otherwise).
    first_token_ms: Option<u64>,
    /// Raw reasoning effort recorded by the CLI for this call. Codex
    /// `turn_context` keeps its original value, including `persistent`, rather
    /// than mapping it to a wire-level effort.
    reasoning_effort: Option<String>,
}

impl SessionUsageRecord {
    /// The `app_type` this row is filed under.
    fn app_type(&self) -> &str {
        self.app_type_override
            .as_deref()
            .unwrap_or_else(|| self.cli_key.as_str())
    }

    fn legacy_fingerprint(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(
                serde_json::json!([
                    self.model,
                    self.created_at,
                    self.usage.input_tokens.unwrap_or(0),
                    self.usage.output_tokens.unwrap_or(0),
                    self.usage.cache_read_tokens.unwrap_or(0),
                    self.usage.cache_creation_tokens.unwrap_or(0),
                    self.reported_cost_usd
                ])
                .to_string()
                .as_bytes()
            )
        )
    }
    fn fingerprint(&self) -> String {
        let value = serde_json::json!([
            self.model,
            self.created_at,
            self.usage.input_tokens.unwrap_or(0),
            self.usage.output_tokens.unwrap_or(0),
            self.usage.cache_read_tokens.unwrap_or(0),
            self.usage.cache_creation_tokens.unwrap_or(0),
            self.reported_cost_usd,
            self.metadata,
            self.project_path,
            self.credits,
            self.duration_ms,
            self.first_token_ms,
        ]);
        // Only mix in a recorded effort when there is one, so transcripts that
        // never carry it (and every non-Codex parser) keep their existing
        // fingerprint and stay skipped on re-read.
        let mut value = value;
        if let (Some(effort), Some(fields)) = (&self.reasoning_effort, value.as_array_mut()) {
            fields.push(serde_json::Value::String(effort.clone()));
        }
        format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
    }

    fn extra_tokens(&self) -> u64 {
        self.metadata
            .reported_total_tokens
            .unwrap_or(0)
            .saturating_sub(self.usage.total_tokens().unwrap_or(0))
    }

    fn call_count(&self) -> u64 {
        self.metadata.call_count.unwrap_or_else(|| {
            u64::from(self.metadata.granularity == SessionUsageGranularity::Request)
        })
    }

    /// Context tiers price ONE request's context length. Turn/session rows and
    /// multi-call aggregates sum multiple requests' tokens and must stay on the
    /// base tier.
    fn applies_context_tiers(&self) -> bool {
        self.metadata.granularity == SessionUsageGranularity::Request && self.call_count() <= 1
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ImportedRecord {
    fingerprint: String,
    envelope_id: Option<String>,
    matched_proxy_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accounting: Option<reconciliation::Contribution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_cost: Option<cost_reconciliation::RecordedCost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_repair: Option<cost_reconciliation::CostRepair>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    retired: bool,
    /// Stored `app_type` when it differs from the `source_id` tool prefix
    /// (for example, a Qoder Desktop App turn parsed from a shared
    /// `qodercli:file:...` transcript and filed under `qoder_ide`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app_type: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct SourceState {
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_reconciliation_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cost_reconciliation_sources: Vec<String>,
    cumulative_usage: Option<hermes::Snapshot>,
    parser_revision: u32,
    modified_nanos: u64,
    size: u64,
    pending: bool,
    records: BTreeMap<String, ImportedRecord>,
    codex_snapshots: Vec<parsers::CodexSnapshot>,
    /// Per-run `(modified_nanos, size)` watermarks used by aggregated log
    /// collectors (currently Qoder's `<tool>:fork_runs`) so thousands of run
    /// directories stay inside one state row instead of bloating `load_states`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    scanned_runs: BTreeMap<String, (u64, u64)>,
    /// Extra per-source fingerprint (currently Grok Build 2.0 gate siblings:
    /// `meta.json` and import/fork markers). A change to any sibling must
    /// re-evaluate the file even when its own mtime/size is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auxiliary_fingerprint: Option<String>,
}

fn sync_mutex() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Bumped right before a rebuild starts clearing imported usage. A plugin-agent
/// collection that began before that point read the pre-rebuild world; its
/// commit must be dropped instead of overwriting the rebuilt data.
static REBUILD_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Serializes only the read-only plugin-agent collection. Built-in CLI syncs
/// and manual per-CLI syncs never wait on it, so a slow plugin cannot block
/// them.
fn plugin_agent_sync_mutex() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// The proxy ids already claimed by a ledger record, mirroring the map a sync
/// pass builds from every source state.
fn claimed_proxies_from_states(states: &HashMap<String, SourceState>) -> HashMap<String, String> {
    states
        .values()
        .flat_map(|state| state.records.iter())
        .filter_map(|(id, state)| {
            state
                .matched_proxy_id
                .as_ref()
                .map(|proxy_id| (proxy_id.clone(), id.clone()))
        })
        .collect()
}

/// A source that keeps failing for the same reason (a Codex child waiting for a
/// rollout that never lands, an unreadable transcript) would otherwise log on
/// every sync interval without ever changing state. Remember the last message
/// per source so a repeat stays quiet while a different failure still surfaces.
#[derive(Default)]
struct SourceFailureLog {
    seen: std::sync::Mutex<HashMap<String, String>>,
}

impl SourceFailureLog {
    /// Returns `true` the first time this exact failure is reported for a source.
    fn should_log(&self, source_id: &str, message: &str) -> bool {
        let mut seen = self
            .seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen.get(source_id).is_some_and(|last| last == message) {
            return false;
        }
        seen.insert(source_id.to_string(), message.to_string());
        true
    }

    /// A source that imported again (or vanished) reports its next failure afresh.
    fn clear(&self, source_id: &str) {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(source_id);
    }
}

fn source_failures() -> &'static SourceFailureLog {
    static LOG: OnceLock<SourceFailureLog> = OnceLock::new();
    LOG.get_or_init(SourceFailureLog::default)
}

/// Phase labels a rebuild reports to the UI. They mirror the steps of
/// [`rebuild_sources`] so a slow step is named rather than guessed from a
/// spinner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRebuildPhase {
    BackingUp,
    Clearing,
    ScanningFiles,
    ImportingFiles,
    ReconcileLateRows,
    RetireDesktopRecords,
    ReconcileCosts,
    RollupAndPrune,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SessionRebuildProgress {
    pub phase: SessionRebuildPhase,
    /// Files found by the scan; 0 until `ScanningFiles` finishes.
    pub total_files: u64,
    /// Files already visited by the import loop.
    pub processed_files: u64,
    pub inserted_records: u64,
    pub updated_records: u64,
    pub skipped_records: u64,
    pub failed_files: u64,
    /// RFC 3339. The UI renders elapsed time from it instead of trusting its
    /// own clock, so a reloaded page still shows the true duration.
    pub started_at: String,
    pub finished_at: Option<String>,
    pub error: Option<String>,
}

impl SessionRebuildProgress {
    fn new() -> Self {
        Self {
            phase: SessionRebuildPhase::BackingUp,
            total_files: 0,
            processed_files: 0,
            inserted_records: 0,
            updated_records: 0,
            skipped_records: 0,
            failed_files: 0,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            error: None,
        }
    }

    fn is_finished(&self) -> bool {
        matches!(
            self.phase,
            SessionRebuildPhase::Done | SessionRebuildPhase::Failed
        )
    }
}

/// The one rebuild the app allows at a time.
///
/// A rebuild already serializes on [`sync_mutex`], so tracking a single task
/// matches what can actually run. Keeping it in memory is deliberate: a
/// restart means the task is gone, and the UI must not show a stale progress
/// it cannot reconcile with the database.
#[derive(Default)]
struct RebuildTask {
    progress: Option<SessionRebuildProgress>,
}

fn rebuild_task() -> &'static std::sync::Mutex<RebuildTask> {
    static TASK: OnceLock<std::sync::Mutex<RebuildTask>> = OnceLock::new();
    TASK.get_or_init(|| std::sync::Mutex::new(RebuildTask::default()))
}

fn update_rebuild_progress(update: impl FnOnce(&mut SessionRebuildProgress)) {
    let guard = rebuild_task();
    let mut task = guard
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(progress) = task.progress.as_mut() {
        // The finished snapshot is the record the UI reports to the user. The
        // 60-second background sync shares `sync_sources` and would otherwise
        // keep adding to its counters after the rebuild is over.
        if progress.is_finished() {
            return;
        }
        update(progress);
    }
}

/// Claims the single rebuild slot.
///
/// Split from [`start_rebuild`] so the overlap guard is testable without
/// spawning the async task: a second start must be rejected while the first
/// is still running, and accepted again once it finished.
fn claim_rebuild_slot(task: &mut RebuildTask) -> Result<(), String> {
    if task
        .progress
        .as_ref()
        .is_some_and(|progress| !progress.is_finished())
    {
        return Err("A session usage rebuild is already running".to_string());
    }
    task.progress = Some(SessionRebuildProgress::new());
    Ok(())
}

/// Snapshot of the current rebuild, or of a finished one that the UI has not
/// reported yet.
///
/// Reading the finished snapshot consumes it: the view unmounts on a tab
/// switch, and a snapshot that stayed readable would re-report "rebuild
/// finished" on every later visit. A running task is never consumed.
pub fn take_rebuild_progress() -> Option<SessionRebuildProgress> {
    let guard = rebuild_task();
    let mut task = guard
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let progress = task.progress.as_ref()?;
    if progress.is_finished() {
        task.progress.take()
    } else {
        task.progress.clone()
    }
}

/// Starts a rebuild in the background and returns immediately.
///
/// The command used to await the whole rebuild, which left the toolbar
/// spinning for tens of minutes with no phase, no progress and no way to
/// leave the page. The returned result is the progress record to poll; the
/// final figures land there when the task finishes.
pub fn start_rebuild(
    db: SqliteDbState,
    input: GatewaySessionUsageImportInput,
) -> Result<(), String> {
    start_rebuild_with_plugins(db, input, None)
}

/// [`start_rebuild`] with the plugin manager that owns reader bindings.
pub fn start_rebuild_with_plugins(
    db: SqliteDbState,
    input: GatewaySessionUsageImportInput,
    plugins: Option<PluginManagerState>,
) -> Result<(), String> {
    {
        let guard = rebuild_task();
        let mut task = guard
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        claim_rebuild_slot(&mut task)?;
    }
    let app_handle = crate::host::async_runtime::spawn(async move {
        // A panic must still free the single slot: `claim_rebuild_slot` only
        // accepts a finished progress record, and nothing else would ever
        // write one, so an unwind here would keep the slot claimed until the
        // app restarts.
        let result = AssertUnwindSafe(rebuild_session_usage_with_plugins(
            db.clone(),
            input,
            plugins,
        ))
        .catch_unwind()
        .await;
        match result {
            Ok(Ok(import_result)) => {
                update_rebuild_progress(|progress| {
                    progress.phase = SessionRebuildPhase::Done;
                    progress.inserted_records = import_result.inserted_records;
                    progress.updated_records = import_result.updated_records;
                    progress.skipped_records = import_result.skipped_records;
                    progress.failed_files = import_result.failed_files;
                    progress.processed_files = progress.total_files;
                    progress.finished_at = Some(Utc::now().to_rfc3339());
                });
            }
            Ok(Err(error)) => {
                update_rebuild_progress(|progress| {
                    progress.phase = SessionRebuildPhase::Failed;
                    progress.error = Some(error);
                    progress.finished_at = Some(Utc::now().to_rfc3339());
                });
            }
            Err(panic) => {
                let message = panic_payload_message(panic.as_ref());
                update_rebuild_progress(|progress| {
                    *progress = panicked_rebuild_progress(message);
                });
            }
        }
    });
    // The task owns its own handle; detaching is the point of this command.
    drop(app_handle);
    Ok(())
}

/// What a panicking rebuild task died of, for its failure record.
fn panic_payload_message(panic: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = panic.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = panic.downcast_ref::<String>() {
        text.clone()
    } else {
        "unknown cause".to_string()
    }
}

/// A terminal record for a rebuild that died from a panic.
fn panicked_rebuild_progress(message: String) -> SessionRebuildProgress {
    let mut progress = SessionRebuildProgress::new();
    progress.phase = SessionRebuildPhase::Failed;
    progress.error = Some(format!("Session usage rebuild panicked: {message}"));
    progress.finished_at = Some(Utc::now().to_rfc3339());
    progress
}

/// Discard everything this collector derived for `cli_key` and re-import it.
///
/// Imported usage is a projection of transcripts that are still on disk, so a
/// parser fix can be applied by dropping the projection and rebuilding it —
/// which is the only way to repair rows already written under an older parser,
/// since the collector never rewrites a row it considers unchanged.
///
/// **Proxy rows are never touched**: they describe real requests the gateway
/// served and have no on-disk source to rebuild from. Only rows this collector
/// owns are removed — `data_source = 'session'` detail rows, the matching
/// `provider_id = 'session'` rollups, and the per-file ledger that decides what
/// has already been read.
///
/// The rebuild is guarded by a database backup because the transcripts are the
/// only remaining source: if a CLI has since deleted a session file, that
/// session's history is gone from the new import too.
pub async fn rebuild_session_usage(
    db: SqliteDbState,
    input: GatewaySessionUsageImportInput,
) -> Result<GatewaySessionUsageImportResult, String> {
    rebuild_session_usage_with_plugins(db, input, None).await
}

/// [`rebuild_session_usage`] with the plugin manager that owns reader bindings.
pub async fn rebuild_session_usage_with_plugins(
    db: SqliteDbState,
    input: GatewaySessionUsageImportInput,
    plugins: Option<PluginManagerState>,
) -> Result<GatewaySessionUsageImportResult, String> {
    if !super::settings::load_settings_from_sqlite_state(&db)?.session_usage_enabled {
        return Ok(GatewaySessionUsageImportResult::default());
    }
    let guard = sync_mutex().lock().await;
    let cli_keys = import_cli_keys(input.cli_key);
    let sources = {
        let db = db.clone();
        let cli_keys = cli_keys.clone();
        crate::host::async_runtime::spawn_blocking(move || {
            let mut scan_keys = cli_keys;
            // Rebuilding `qoder_ide` / `qoder_ide_cn` alone must also rescan
            // the shared `.qoder/projects` (and `logs/runs`) tree because
            // newer Qoder Desktop App sessions live there alongside CLI runs.
            // `app_types` cleared below still only contains the user's selected
            // tool, so CLI rows remain untouched.
            for (ide_tool, cli_tool) in [
                (GatewayUsageTool::QoderIde, GatewayUsageTool::QoderCli),
                (GatewayUsageTool::QoderIdeCn, GatewayUsageTool::QoderCliCn),
            ] {
                if scan_keys.contains(&ide_tool) && !scan_keys.contains(&cli_tool) {
                    scan_keys.push(cli_tool);
                }
            }
            scan_keys
                .into_iter()
                .flat_map(|cli_key| {
                    default_session_roots(&db, cli_key)
                        .into_iter()
                        .map(move |root| (cli_key, root))
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| format!("Failed to resolve session roots for rebuild: {error}"))?
    };
    let result = {
        let db = db.clone();
        let now = Utc::now().timestamp();
        crate::host::async_runtime::spawn_blocking(move || {
            rebuild_sources_with_plugins(&db, &sources, &cli_keys, now, plugins.as_ref())
        })
        .await
        .map_err(|error| format!("Failed to rebuild local session usage: {error}"))?
    };
    drop(guard);
    result
}

/// Backup, clear and re-import for an explicit source list.
///
/// Split from [`rebuild_session_usage`] so a test can rebuild against fixture
/// roots instead of the machine's real CLI directories.
///
/// The rebuild refuses to run against an empty source set for a CLI that
/// already has session usage: `clear_imported_usage` deletes by `cli_key`
/// regardless of what the scan found, so a root that resolved to nothing (the
/// CLI home points at an unmounted WSL, the sessions directory was never
/// created) would wipe that CLI's imported history and import nothing back.
/// Test helper: rebuild against fixture roots without a plugin manager.
#[cfg(test)]
fn rebuild_sources(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    cli_keys: &[GatewayUsageTool],
    now: i64,
) -> Result<GatewaySessionUsageImportResult, String> {
    rebuild_sources_with_plugins(db, sources, cli_keys, now, None)
}

fn rebuild_sources_with_plugins(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    cli_keys: &[GatewayUsageTool],
    now: i64,
    plugins: Option<&PluginManagerState>,
) -> Result<GatewaySessionUsageImportResult, String> {
    rebuild_sources_core(db, sources, cli_keys, now, plugins, None)
}

/// Test helper: rebuild the given fixture roots with an explicit plugin-agent
/// list instead of discovering installed plugins.
#[cfg(test)]
fn rebuild_sources_with_agent_usage(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    cli_keys: &[GatewayUsageTool],
    now: i64,
    agents: &[AgentManifest],
) -> Result<GatewaySessionUsageImportResult, String> {
    rebuild_sources_core(db, sources, cli_keys, now, None, Some(agents))
}

fn rebuild_sources_core(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    cli_keys: &[GatewayUsageTool],
    now: i64,
    plugins: Option<&PluginManagerState>,
    explicit_agents: Option<&[AgentManifest]>,
) -> Result<GatewaySessionUsageImportResult, String> {
    // The clear set must name the exact app types this rebuild will re-import.
    // A plugin agent contributes `agent:<id>` (or its shared `usageGroup`) only
    // while it is enabled and declares `sessions.usage`; an uninstalled
    // plugin's historical rows are never in this set.
    let agent_targets =
        match plugin_agent::resolve_target_agents(plugins, explicit_agents, cli_keys) {
            Ok(agents) => agents,
            Err(error) => {
                // Discovery failure must not wipe anything: without target
                // agents their app types simply stay out of the clear set.
                log::warn!("Failed to resolve plugin agent session usage targets: {error}");
                Vec::new()
            }
        };
    let app_types = plugin_agent::app_types_for(cli_keys, &agent_targets);

    // Guard on the files the scan actually finds, not on the source list: a
    // root can resolve to a path that exists but holds nothing the parser
    // reads (unmounted WSL root, never-created sessions directory) — clearing
    // by app type regardless would wipe that CLI's imported history and import
    // nothing back.
    //
    // The pre-scan goes through the same readers the import will use, before
    // the backup and the destructive clear. An active reader that cannot open
    // or discover must abort here: the later sync would skip that tool while
    // its ledger rows were already deleted. The same applies to every target
    // plugin's read-only `collectSessionUsage` probe.
    update_rebuild_progress(|progress| progress.phase = SessionRebuildPhase::ScanningFiles);
    let scanned = scan_rebuild_sources(db, sources, plugins, now, &agent_targets)?;
    if scanned == 0 {
        let existing = count_imported_usage(db, &app_types)?;
        if existing > 0 {
            return Err(format!(
                "No session files found for the selected CLI(s), but {existing} imported \
                 session usage record(s) exist. Refusing to rebuild: an empty source set would \
                 delete them. Check the CLI's session directory (root override, WSL mount) and \
                 retry."
            ));
        }
        // Nothing to clear and nothing to import: the no-op keeps its meaning
        // rather than failing on a fresh installation.
        return Ok(GatewaySessionUsageImportResult::default());
    }
    update_rebuild_progress(|progress| {
        progress.total_files = scanned as u64;
        progress.phase = SessionRebuildPhase::BackingUp;
    });
    create_rebuild_backup(db)?;
    // Anything a plugin agent collected before this point was derived from the
    // ledger and rows this rebuild is about to replace. Bump the generation
    // first so a collection that is still running cannot commit stale rows
    // over the rebuilt data.
    REBUILD_GENERATION.fetch_add(1, Ordering::SeqCst);
    update_rebuild_progress(|progress| progress.phase = SessionRebuildPhase::Clearing);
    clear_imported_usage(db, &app_types)?;
    sync_sources_core(
        db,
        sources,
        cli_keys,
        now,
        true,
        true,
        plugins,
        Some(&agent_targets),
    )
}

/// How many session-sourced detail rows the given `app_type`s currently hold.
///
/// The set is explicit rather than derived from `GatewayUsageTool`: a plugin
/// agent files rows under `agent:<id>` (or a shared `usageGroup`), and only
/// agents that are still enabled and declare `sessions.usage` may contribute.
fn count_imported_usage(db: &SqliteDbState, app_types: &[String]) -> Result<u64, String> {
    db.with_conn(|conn| {
        let mut total: u64 = 0;
        for app_type in app_types {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM proxy_request_logs
                     WHERE data_source = 'session' AND app_type = ?1",
                    params![app_type],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())?;
            total += count.max(0) as u64;
        }
        Ok(total)
    })
}

fn create_rebuild_backup(db: &SqliteDbState) -> Result<(), String> {
    db.with_conn(|conn| {
        let db_path = db.db_path();
        if db_path.as_os_str() == ":memory:" {
            // An in-memory database (tests) has no file to back up and nothing
            // durable to protect.
            return Ok(());
        }
        let parent = db_path.parent().ok_or_else(|| {
            format!(
                "Failed to resolve SQLite database parent for {}",
                db_path.display()
            )
        })?;
        let backup_dir = parent.join(crate::db::sqlite_state::SQLITE_MIGRATION_BACKUP_DIR);
        fs::create_dir_all(&backup_dir).map_err(|error| {
            format!(
                "Failed to create rebuild backup directory {}: {error}",
                backup_dir.display()
            )
        })?;
        let backup_path = backup_dir.join(format!(
            "ai-toolbox-session-usage-rebuild-{}.db",
            Utc::now().format("%Y%m%d-%H%M%S")
        ));
        crate::db::backup::backup_to_path(conn, &backup_path)?;
        log::info!(
            "Created pre-rebuild SQLite backup at {}",
            backup_path.display()
        );
        Ok(())
    })
}

/// Shared Qoder transcript prefix (`qodercli` / `qodercli_cn`) whose state rows
/// can hold records attributed to both CLI and Desktop App (`qoder_ide` /
/// `qoder_ide_cn`).
fn shared_qoder_state_prefix(app_type: &str) -> Option<&'static str> {
    match app_type {
        "qodercli" | "qoder_ide" => Some("qodercli"),
        "qodercli_cn" | "qoder_ide_cn" => Some("qodercli_cn"),
        _ => None,
    }
}

/// Remove only records attributed to `target_app_type` from shared
/// `<cli_prefix>:*` `usage_session_state` rows, resetting `parser_revision` and
/// `scanned_runs` so the next sync re-imports the cleared side without touching
/// the sibling side's ledger entries.
fn prune_shared_qoder_state(
    transaction: &rusqlite::Transaction<'_>,
    cli_prefix: &str,
    target_app_type: &str,
    preserved: &mut HashMap<String, serde_json::Map<String, serde_json::Value>>,
) -> Result<(), String> {
    let rows = {
        let mut statement = transaction
            .prepare(
                "SELECT s.id, json(s.data)
                 FROM usage_session_state s
                 WHERE s.id LIKE ?1",
            )
            .map_err(|error| error.to_string())?;
        let mapped = statement
            .query_map(params![format!("{cli_prefix}:%")], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| error.to_string())?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?
    };
    for (id, data) in rows {
        let Ok(mut state) = serde_json::from_str::<SourceState>(&data) else {
            continue;
        };
        let mut kept = BTreeMap::new();
        for (record_id, record) in state.records {
            let record_app_type = record.app_type.as_deref().unwrap_or(cli_prefix);
            if record_app_type == target_app_type {
                if let Some(proxy_id) = record.matched_proxy_id {
                    preserved.entry(id.clone()).or_default().insert(
                        record_id,
                        serde_json::json!({ "matched_proxy_id": proxy_id }),
                    );
                }
            } else {
                kept.insert(record_id, record);
            }
        }
        if kept.is_empty() {
            transaction
                .execute("DELETE FROM usage_session_state WHERE id = ?1", params![id])
                .map_err(|error| error.to_string())?;
        } else {
            state.records = kept;
            state.parser_revision = 0;
            state.scanned_runs.clear();
            save_state_unchecked(transaction, &id, &state)?;
        }
    }
    Ok(())
}

fn clear_imported_usage(db: &SqliteDbState, app_types: &[String]) -> Result<(), String> {
    db.with_conn_mut(|conn| {
        let transaction = conn.transaction().map_err(|error| error.to_string())?;
        for app_type in app_types {
            transaction
                .execute(
                    "DELETE FROM proxy_request_logs
                     WHERE data_source = 'session' AND app_type = ?1",
                    params![app_type],
                )
                .map_err(|error| error.to_string())?;
            // Rollups carry no `data_source`; the collector's own rows are the
            // ones filed under the reserved `session` provider id.
            transaction
                .execute(
                    "DELETE FROM usage_daily_rollups
                     WHERE provider_id = 'session' AND app_type = ?1",
                    params![app_type],
                )
                .map_err(|error| error.to_string())?;
            // Preserve each ledger record's matched-proxy id across the clear:
            // the proxy detail rows may already be rolled up and pruned, and
            // `find_matching_proxy` only searches live rows. Without the
            // preserved ids a rebuild re-imports calls the (now archived)
            // proxy already paid for — double counting in the daily rollups.
            //
            // A state row is `<cli>:<identity>` and holds many records; the
            // marker re-groups them by source so the re-import finds each
            // match under the file it came from.
            let mut preserved: HashMap<String, serde_json::Map<String, serde_json::Value>> =
                HashMap::new();
            if let Some(cli_prefix) = shared_qoder_state_prefix(app_type) {
                if app_type != cli_prefix {
                    // Clearing `qoder_ide` / `qoder_ide_cn`: delete its own
                    // database state rows AND prune its attributed records out
                    // of the shared `qodercli:*` state rows.
                    {
                        let mut statement = transaction
                            .prepare(
                                "SELECT s.id, json(s.data)
                                 FROM usage_session_state s
                                 WHERE s.id LIKE ?1",
                            )
                            .map_err(|error| error.to_string())?;
                        let rows = statement
                            .query_map(params![format!("{app_type}:%")], |row| {
                                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                            })
                            .map_err(|error| error.to_string())?;
                        for row in rows {
                            let (id, data) = row.map_err(|error| error.to_string())?;
                            let Ok(state) = serde_json::from_str::<SourceState>(&data) else {
                                continue;
                            };
                            for (record_id, record) in state.records {
                                if let Some(proxy_id) = record.matched_proxy_id {
                                    preserved.entry(id.clone()).or_default().insert(
                                        record_id,
                                        serde_json::json!({ "matched_proxy_id": proxy_id }),
                                    );
                                }
                            }
                        }
                    }
                    transaction
                        .execute(
                            "DELETE FROM usage_session_state WHERE id LIKE ?1",
                            params![format!("{app_type}:%")],
                        )
                        .map_err(|error| error.to_string())?;
                }
                prune_shared_qoder_state(&transaction, cli_prefix, app_type, &mut preserved)?;
            } else {
                {
                    let mut statement = transaction
                        .prepare(
                            "SELECT s.id, json(s.data)
                             FROM usage_session_state s
                             WHERE s.id LIKE ?1",
                        )
                        .map_err(|error| error.to_string())?;
                    let rows = statement
                        .query_map(params![format!("{app_type}:%")], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                        })
                        .map_err(|error| error.to_string())?;
                    for row in rows {
                        let (id, data) = row.map_err(|error| error.to_string())?;
                        let Ok(state) = serde_json::from_str::<SourceState>(&data) else {
                            continue;
                        };
                        for (record_id, record) in state.records {
                            if let Some(proxy_id) = record.matched_proxy_id {
                                preserved.entry(id.clone()).or_default().insert(
                                    record_id,
                                    serde_json::json!({ "matched_proxy_id": proxy_id }),
                                );
                            }
                        }
                    }
                }
                transaction
                    .execute(
                        "DELETE FROM usage_session_state WHERE id LIKE ?1",
                        params![format!("{app_type}:%")],
                    )
                    .map_err(|error| error.to_string())?;
            }
            let mut insert = transaction
                .prepare(
                    "INSERT OR REPLACE INTO usage_session_state (id, data, created_at, updated_at)
                     VALUES (?1, jsonb(?2), ?3, ?3)",
                )
                .map_err(|error| error.to_string())?;
            let timestamp = Utc::now().to_rfc3339();
            for (source_id, records) in preserved {
                // The marker is a minimal valid `SourceState` holding only the
                // matched-proxy facts. `sync_sources` folds its records into
                // the file's fresh state, so the re-import re-derives the
                // match (`retained_proxy_id` handles the archived-proxy case)
                // instead of inserting a second detail row.
                insert
                    .execute(params![
                        format!("archived-match:{source_id}"),
                        serde_json::json!({ "records": records }).to_string(),
                        timestamp
                    ])
                    .map_err(|error| error.to_string())?;
            }
        }
        transaction.commit().map_err(|error| error.to_string())?;
        invalidate_caches();
        Ok(())
    })
}

pub async fn import_session_usage(
    db: SqliteDbState,
    input: GatewaySessionUsageImportInput,
) -> Result<GatewaySessionUsageImportResult, String> {
    import_session_usage_with_plugins(db, input, None).await
}

/// [`import_session_usage`] with the plugin manager that owns reader bindings.
pub async fn import_session_usage_with_plugins(
    db: SqliteDbState,
    input: GatewaySessionUsageImportInput,
    plugins: Option<PluginManagerState>,
) -> Result<GatewaySessionUsageImportResult, String> {
    import_session_usage_core(
        db,
        import_cli_keys(input.cli_key),
        None,
        None,
        plugins,
        false,
    )
    .await
}

/// Background variant used by the 60-second timer.
///
/// When the previous tick's plugin-agent collection is still running, this
/// tick skips its own plugin collection instead of queueing behind it, so a
/// slow plugin can never pile syncs up. Built-in CLI syncs are unaffected.
pub(crate) async fn import_session_usage_background(
    db: SqliteDbState,
    input: GatewaySessionUsageImportInput,
    plugins: Option<PluginManagerState>,
) -> Result<GatewaySessionUsageImportResult, String> {
    import_session_usage_core(
        db,
        import_cli_keys(input.cli_key),
        None,
        None,
        plugins,
        true,
    )
    .await
}

/// One sync pass split into two lock scopes.
///
/// Phase A holds [`sync_mutex`] and runs every built-in CLI collector; it also
/// prepares the plugin-agent inputs and snapshots the rebuild generation.
/// Phase B collects plugin agents **without** that lock (a slow
/// `collectSessionUsage` no longer blocks built-in or manual syncs) and only
/// takes it briefly to commit each finished collection.
async fn import_session_usage_core(
    db: SqliteDbState,
    cli_keys: Vec<GatewayUsageTool>,
    sources_override: Option<Vec<(GatewayUsageTool, PathBuf)>>,
    agents_override: Option<Vec<AgentManifest>>,
    plugins: Option<PluginManagerState>,
    background: bool,
) -> Result<GatewaySessionUsageImportResult, String> {
    // Single gating point shared by the Tauri command and the 60s background
    // scheduler. Skipping here leaves the per-file ledger snapshots frozen, so
    // re-enabling later rescans the files and picks up everything recorded
    // while the toggle was off (as long as the CLI files still exist).
    if !super::settings::load_settings_from_sqlite_state(&db)?.session_usage_enabled {
        return Ok(GatewaySessionUsageImportResult::default());
    }
    let now = Utc::now().timestamp();
    // ---- phase A: built-in CLI sync under the global writer lock -----------
    let guard = sync_mutex().lock().await;
    let phase_a = {
        let db = db.clone();
        let plugins = plugins.clone();
        let cli_keys = cli_keys.clone();
        crate::host::async_runtime::spawn_blocking(move || -> Result<_, String> {
            let sources = match sources_override {
                Some(sources) => sources,
                None => cli_keys
                    .iter()
                    .flat_map(|cli_key| {
                        default_session_roots(&db, *cli_key)
                            .into_iter()
                            .map(move |root| (*cli_key, root))
                    })
                    .collect::<Vec<_>>(),
            };
            let result = sync_sources_core(
                &db,
                &sources,
                &cli_keys,
                now,
                false,
                false,
                plugins.as_ref(),
                None,
            )?;
            // Resolving the plugin-agent inputs here keeps them on the same
            // ledger snapshot the built-in sync just committed; only the slow
            // read-only collection moves to phase B.
            let agents = match plugin_agent::resolve_target_agents(
                plugins.as_ref(),
                agents_override.as_deref(),
                &cli_keys,
            ) {
                Ok(agents) => agents,
                Err(error) => {
                    log::warn!("Failed to resolve plugin agent session usage targets: {error}");
                    Vec::new()
                }
            };
            // Only the target agents' own rows are read; an empty selection
            // never touches the ledger at all.
            let prepared = if agents.is_empty() {
                Vec::new()
            } else {
                agents
                    .iter()
                    .map(|agent| {
                        let source_id = format!("{}:agent_usage", agent.usage_app_type());
                        let old_state = load_single_state(&db, &source_id)?.unwrap_or_default();
                        Ok(plugin_agent::prepare_agent_sync(agent, old_state))
                    })
                    .collect::<Result<Vec<_>, String>>()?
            };
            let rebuild_generation = REBUILD_GENERATION.load(Ordering::SeqCst);
            Ok((result, prepared, rebuild_generation))
        })
        .await
        .map_err(|error| format!("Failed to sync local session usage: {error}"))?
    };
    // Built-in CLIs are done: release the writer lock before touching any
    // plugin agent.
    drop(guard);
    let (mut result, prepared_agents, rebuild_generation) = phase_a?;
    if prepared_agents.is_empty() {
        return Ok(result);
    }

    // ---- phase B: read-only plugin collection without the writer lock ------
    let plugin_guard = acquire_plugin_agent_collection(background).await;
    if plugin_guard.is_none() {
        return Ok(result);
    }
    result.merge(
        collect_and_commit_plugin_agents(
            &db,
            plugins.as_ref(),
            prepared_agents,
            now,
            rebuild_generation,
        )
        .await,
    );
    drop(plugin_guard);
    Ok(result)
}

/// Manual syncs wait for the in-flight plugin collection; the background timer
/// skips its plugin half when the previous one is still running.
async fn acquire_plugin_agent_collection(
    background: bool,
) -> Option<tokio::sync::MutexGuard<'static, ()>> {
    if background {
        match plugin_agent_sync_mutex().try_lock() {
            Ok(guard) => Some(guard),
            Err(_) => {
                log::debug!(
                    "Skipping plugin agent usage collection: the previous collection is still \
                     running"
                );
                None
            }
        }
    } else {
        Some(plugin_agent_sync_mutex().lock().await)
    }
}

/// Collect every prepared agent without the writer lock, then commit each one
/// under a short hold of it. A rebuild that started mid-collection invalidates
/// the whole remaining batch.
async fn collect_and_commit_plugin_agents(
    db: &SqliteDbState,
    plugins: Option<&PluginManagerState>,
    prepared_agents: Vec<plugin_agent::PreparedAgentSync>,
    now: i64,
    rebuild_generation: u64,
) -> GatewaySessionUsageImportResult {
    let mut result = GatewaySessionUsageImportResult::default();
    for prepared in prepared_agents {
        let collected = {
            let db = db.clone();
            let agent = prepared.agent.clone();
            let plugins = plugins.cloned();
            crate::host::async_runtime::spawn_blocking(move || {
                // Re-prepare after acquiring `plugin_agent_sync_mutex` so a
                // manual sync that waited behind an earlier collection starts
                // from the watermark that just committed.
                let source_id = format!("{}:agent_usage", agent.usage_app_type());
                let latest = match load_single_state(&db, &source_id) {
                    Ok(old_state) => {
                        plugin_agent::prepare_agent_sync(&agent, old_state.unwrap_or_default())
                    }
                    Err(_) => plugin_agent::prepare_agent_sync(&agent, SourceState::default()),
                };
                plugin_agent::collect_prepared_agent(&latest, plugins.as_ref(), now, false)
            })
            .await
        };
        let collection = match collected {
            Ok(Ok(collection)) => collection,
            Ok(Err(error)) => {
                plugin_agent::report_agent_failure(
                    &prepared.source_id,
                    &prepared.agent.id,
                    &error,
                    &mut result,
                );
                continue;
            }
            Err(error) => {
                plugin_agent::report_agent_failure(
                    &prepared.source_id,
                    &prepared.agent.id,
                    &format!("collection task failed: {error}"),
                    &mut result,
                );
                continue;
            }
        };
        // Commit under the global writer lock, but only if no rebuild started
        // while the read-only collection was running. Stale rows must never
        // overwrite rebuilt data.
        let commit_guard = sync_mutex().lock().await;
        if REBUILD_GENERATION.load(Ordering::SeqCst) != rebuild_generation {
            log::debug!(
                "Discarding plugin agent '{}' usage collected before a session usage rebuild",
                prepared.agent.id
            );
            drop(commit_guard);
            break;
        }
        let agent_id = prepared.agent.id.clone();
        let committed = {
            let db = db.clone();
            crate::host::async_runtime::spawn_blocking(move || -> Result<_, String> {
                let mut ledger = LazyLedger::open(&db)?;
                let outcome = (|| -> Result<GatewaySessionUsageImportResult, String> {
                    let old_state = ledger.load_one(&prepared.source_id)?;
                    let mut changes = GatewaySessionUsageImportResult::default();
                    plugin_agent::commit_prepared_agent(
                        &db,
                        &prepared,
                        collection,
                        old_state,
                        &mut ledger,
                        now,
                        &mut changes,
                    );
                    // A proxy row may have landed while the plugin was being read.
                    match reconcile_late_proxy_rows_lazy(&db, &mut ledger) {
                        Ok(updated) => changes.updated_records += updated,
                        Err(error) => {
                            log::warn!("Late proxy row reconciliation will retry: {error}");
                        }
                    }
                    Ok(changes)
                })();
                // A failed pass leaves the cache empty so the next pass rebuilds
                // the authoritative index from SQLite instead of caching a
                // partially updated ledger.
                if outcome.is_ok() {
                    ledger.finish();
                }
                outcome
            })
            .await
        };
        drop(commit_guard);
        match committed {
            Ok(Ok(changes)) => result.merge(changes),
            Ok(Err(error)) => {
                log::warn!("Plugin agent '{agent_id}' usage commit failed: {error}");
            }
            Err(error) => {
                log::warn!("Plugin agent '{agent_id}' usage commit task failed: {error}");
            }
        }
    }
    result
}

pub fn start(app: crate::host::AppHandle) {
    crate::host::async_runtime::spawn(async move {
        let notify = schedule_notify();
        // Sync once right away (the previous `interval.tick()` semantics), then
        // wait for the configured interval, re-reading it every round so a
        // settings change applies without a restart. A change notified during
        // the wait re-arms the round instead of scanning early.
        let mut first_run = true;
        loop {
            let Some(db) = app.try_state::<SqliteDbState>() else {
                return;
            };
            if !first_run
                && wait_for_schedule_round(&notify, || schedule_interval_secs(db.db())).await
            {
                continue;
            }
            first_run = false;
            let plugins = app
                .try_state::<PluginManagerState>()
                .map(|manager| manager.inner().clone());
            match import_session_usage_background(
                db.db().clone(),
                GatewaySessionUsageImportInput::default(),
                plugins,
            )
            .await
            {
                Ok(result) => notify_usage_changed(&app, &result),
                Err(error) => log::warn!("Local session usage sync failed: {error}"),
            }
        }
    });
}

pub(super) fn notify_usage_changed(
    app: &crate::host::AppHandle,
    result: &GatewaySessionUsageImportResult,
) {
    let changed = result
        .inserted_records
        .saturating_add(result.updated_records);
    if changed == 0 {
        return;
    }
    let payload = GatewayUsageRecordedEvent {
        cli_key: None,
        trace_id: None,
        data_source: "session".to_string(),
        inserted_records: changed,
    };
    if let Err(error) = app.emit("usage-log-recorded", payload) {
        log::warn!("Failed to emit local session usage update: {error}");
    }
}

fn import_cli_keys(selection: GatewaySessionImportCli) -> Vec<GatewayUsageTool> {
    match selection {
        GatewaySessionImportCli::All => GatewayUsageTool::all(),
        GatewaySessionImportCli::Claude => vec![GatewayUsageTool::Claude],
        GatewaySessionImportCli::ClaudeDesktop => vec![GatewayUsageTool::ClaudeDesktop],
        GatewaySessionImportCli::Codex => vec![GatewayUsageTool::Codex],
        GatewaySessionImportCli::Grok => vec![GatewayUsageTool::Grok],
        GatewaySessionImportCli::Kimi => vec![GatewayUsageTool::Kimi],
        GatewaySessionImportCli::Gemini => vec![GatewayUsageTool::Gemini],
        GatewaySessionImportCli::Antigravity => vec![GatewayUsageTool::Antigravity],
        GatewaySessionImportCli::OpenCode => vec![GatewayUsageTool::OpenCode],
        GatewaySessionImportCli::Pi => vec![GatewayUsageTool::Pi],
        GatewaySessionImportCli::OhMyPi => vec![GatewayUsageTool::OhMyPi],
        GatewaySessionImportCli::OmoNative => vec![GatewayUsageTool::OmoNative],
        GatewaySessionImportCli::Dsh => vec![GatewayUsageTool::Dsh],
        GatewaySessionImportCli::Hermes => vec![GatewayUsageTool::Hermes],
        GatewaySessionImportCli::OpenClaw => vec![GatewayUsageTool::OpenClaw],
        GatewaySessionImportCli::KimiCli => vec![GatewayUsageTool::KimiCli],
        GatewaySessionImportCli::Zcode => vec![GatewayUsageTool::Zcode],
        GatewaySessionImportCli::Mimocode => vec![GatewayUsageTool::Mimocode],
        GatewaySessionImportCli::PrimeAgent => vec![GatewayUsageTool::PrimeAgent],
        GatewaySessionImportCli::Devin => vec![GatewayUsageTool::Devin],
        GatewaySessionImportCli::Musecode => vec![GatewayUsageTool::Musecode],
        GatewaySessionImportCli::Cmdcode => vec![GatewayUsageTool::Cmdcode],
        GatewaySessionImportCli::Qwencode => vec![GatewayUsageTool::Qwencode],
        GatewaySessionImportCli::Workbuddy => vec![GatewayUsageTool::Workbuddy],
        GatewaySessionImportCli::WorkbuddyAi => vec![GatewayUsageTool::WorkbuddyAi],
        GatewaySessionImportCli::Codebuddy => vec![GatewayUsageTool::Codebuddy],
        GatewaySessionImportCli::Minimax => vec![GatewayUsageTool::Minimax],
        GatewaySessionImportCli::QoderIde => vec![GatewayUsageTool::QoderIde],
        GatewaySessionImportCli::QoderIdeCn => vec![GatewayUsageTool::QoderIdeCn],
        GatewaySessionImportCli::QoderCli => vec![GatewayUsageTool::QoderCli],
        GatewaySessionImportCli::QoderCliCn => vec![GatewayUsageTool::QoderCliCn],
    }
}

/// Home directory for default session roots.
///
/// Defers to [`crate::coding::env_home_dir`] so an isolated launcher can
/// override the Windows Known Folder profile via `USERPROFILE`/`HOME`.
fn home_dir() -> Option<PathBuf> {
    crate::coding::env_home_dir().ok()
}

fn default_session_roots(db: &SqliteDbState, cli_key: GatewayUsageTool) -> Vec<PathBuf> {
    use crate::coding::runtime_location::*;
    let location = match cli_key {
        GatewayUsageTool::Claude => get_claude_runtime_location_sync(db).ok(),
        GatewayUsageTool::Codex => get_codex_runtime_location_sync(db).ok(),
        GatewayUsageTool::Grok => get_grok_runtime_location_sync(db).ok(),
        GatewayUsageTool::Kimi => get_kimi_runtime_location_sync(db).ok(),
        GatewayUsageTool::Gemini => get_gemini_cli_runtime_location_sync(db).ok(),
        GatewayUsageTool::Antigravity => get_antigravity_runtime_location_sync(db).ok(),
        GatewayUsageTool::OpenCode => get_opencode_runtime_location_sync(db).ok(),
        GatewayUsageTool::Pi => get_pi_runtime_location_sync(db).ok(),
        GatewayUsageTool::OhMyPi => get_oh_my_pi_runtime_location_sync(db).ok(),
        GatewayUsageTool::OmoNative => get_omo_native_runtime_location_sync(db).ok(),
        GatewayUsageTool::OpenClaw => get_openclaw_runtime_location_sync(db).ok(),
        GatewayUsageTool::Zcode => get_zcode_runtime_location_sync(db).ok(),
        _ => None,
    };
    let mut roots = Vec::new();
    let (home_name, suffix) = match cli_key {
        GatewayUsageTool::Claude => (".claude", "projects"),
        GatewayUsageTool::Codex => (".codex", "sessions"),
        GatewayUsageTool::Grok => (".grok", "sessions"),
        GatewayUsageTool::Kimi => (".kimi-code", "sessions"),
        // Antigravity keeps the transcript mirror in `brain/` and the real
        // token usage in `conversations/*.db`, both beside each other in the
        // profile directory. Every root below is that profile directory; the
        // CLI, the desktop app and the IDE each keep their own.
        GatewayUsageTool::Antigravity => {
            if let Some(location) = &location {
                roots.push(location.host_path.clone());
            }
            if let Some(home) = home_dir() {
                for profile in ["antigravity-cli", "antigravity", "antigravity-ide"] {
                    let root = home.join(".gemini").join(profile);
                    if !roots.contains(&root) {
                        roots.push(root);
                    }
                }
            }
            return roots;
        }
        GatewayUsageTool::Gemini => (".gemini", "tmp"),
        GatewayUsageTool::Pi => {
            if let Some(location) = &location {
                if let Ok(root) = crate::coding::session_manager::resolve_pi_sessions_root(location)
                {
                    roots.push(root);
                }
            }
            return roots;
        }
        GatewayUsageTool::OhMyPi => (".omp/agent", "sessions"),
        GatewayUsageTool::OmoNative => (".omo/agent", "sessions"),
        GatewayUsageTool::OpenClaw => {
            if let Some(location) = location {
                roots.push(
                    location
                        .host_path
                        .parent()
                        .unwrap_or(&location.host_path)
                        .join("agents"),
                );
            }
            return roots;
        }
        GatewayUsageTool::Dsh => {
            if let Ok(info) = crate::coding::dsh::get_dsh_root_path_info_from_db(db) {
                roots.push(PathBuf::from(info.path).join("sessions"));
            }
            return roots;
        }
        GatewayUsageTool::Hermes => {
            if let Ok(info) = crate::coding::hermes::get_hermes_root_path_info_from_db(db) {
                roots.push(PathBuf::from(info.path));
            }
            return roots;
        }
        GatewayUsageTool::KimiCli => {
            if let Some(root) = std::env::var_os("KIMI_SHARE_DIR") {
                roots.push(PathBuf::from(root).join("sessions"));
            } else if let Some(home) = home_dir() {
                roots.push(home.join(".kimi/sessions"));
            }
            return roots;
        }
        GatewayUsageTool::Zcode => {
            // The CLI keeps one SQLite database rather than a transcript tree,
            // so the "root" is the database itself and the resolver for it
            // lives in the session manager.
            if let Some(location) = location {
                if let Ok(path) =
                    crate::coding::session_manager::resolve_zcode_cli_db_path(&location)
                {
                    roots.push(path);
                }
            }
            return roots;
        }
        GatewayUsageTool::OpenCode => {
            if let Some(location) = location {
                if let Ok(root) =
                    crate::coding::session_manager::resolve_opencode_data_root(&location)
                {
                    roots.push(root);
                }
            }
            return roots;
        }
        GatewayUsageTool::ClaudeDesktop => {
            if let Ok(paths) =
                crate::coding::claude_desktop::config_writer::current_platform_paths()
            {
                if let Some(root) = paths.config_library_path.parent() {
                    roots.push(root.join("local-agent-mode-sessions"));
                }
            }
            roots.extend(desktop::official_session_roots());
            return roots;
        }
        // Plugin agents and direct plugin API traffic record usage through the
        // gateway proxy; there is no native transcript tree to import.
        GatewayUsageTool::Agent | GatewayUsageTool::Plugin => return roots,
        GatewayUsageTool::Mimocode => {
            roots.extend(mimocode_db_paths());
            return roots;
        }
        GatewayUsageTool::PrimeAgent => {
            if let Some(home) = home_dir() {
                roots.push(home.join(".prime/agent"));
            }
            return roots;
        }
        GatewayUsageTool::Devin => {
            if let Some(home) = home_dir() {
                let path = home.join(".local/share/devin/cli/sessions.db");
                if path.is_file() {
                    roots.push(path);
                }
            }
            return roots;
        }
        GatewayUsageTool::Musecode => {
            if let Some(home) = home_dir() {
                roots.push(home.join(".local/share/muse/sessions"));
            }
            return roots;
        }
        GatewayUsageTool::Cmdcode => {
            if let Some(home) = home_dir() {
                roots.push(home.join(".commandcode/projects"));
            }
            return roots;
        }
        GatewayUsageTool::Qwencode => {
            roots.push(qwencode::root());
            return roots;
        }
        GatewayUsageTool::Workbuddy => {
            if let Some(home) = home_dir() {
                roots.push(home.join(".workbuddy/projects"));
            }
            return roots;
        }
        GatewayUsageTool::WorkbuddyAi => {
            if let Some(home) = home_dir() {
                roots.push(home.join(".workbuddy-ai/projects"));
            }
            return roots;
        }
        GatewayUsageTool::Codebuddy => {
            if let Some(home) = home_dir() {
                roots.push(home.join(".codebuddy/projects"));
            }
            return roots;
        }
        GatewayUsageTool::Minimax => {
            if let Some(home) = home_dir() {
                let path = home.join(".minimax/v2/sqlite/runtime-state.sqlite");
                if path.is_file() {
                    roots.push(path);
                }
            }
            return roots;
        }
        // The two IDE editions keep one database each; both are read through
        // the same parser but filed under separate tool keys.
        GatewayUsageTool::QoderIde | GatewayUsageTool::QoderIdeCn => {
            roots.extend(qoder_ide::database_paths(cli_key));
            return roots;
        }
        // Both CLI editions write the same transcript shape under their own
        // config root; the desktop app shares the same tree, so its sessions
        // are covered here and never counted twice.
        GatewayUsageTool::QoderCli => {
            roots.push(qoder_cli_root("QODER_CONFIG_DIR", ".qoder"));
            return roots;
        }
        GatewayUsageTool::QoderCliCn => {
            roots.push(qoder_cli_root("QODERCN_CONFIG_DIR", ".qoder-cn"));
            return roots;
        }
    };
    if let Some(location) = location {
        if cli_key == GatewayUsageTool::Kimi {
            roots.push(location.host_path.join("store"));
        }
        roots.push(location.host_path.join(suffix));
        // Grok's per-request token counts live in `logs/unified.jsonl`, not in
        // the session mirror tree; the mirror is kept for older installs.
        // Grok Build 2.0 keeps per-turn usage in agent-host{,-daemon}/sessions.
        if cli_key == GatewayUsageTool::Grok {
            roots.push(location.host_path.join("logs"));
            for host_root in grok::host_session_roots(&location.host_path) {
                if !roots.contains(&host_root) {
                    roots.push(host_root);
                }
            }
        }
    }
    if let Some(home) = home_dir() {
        let default = home.join(home_name).join(suffix);
        if !roots.contains(&default) {
            roots.push(default);
        }
        if cli_key == GatewayUsageTool::Grok {
            for host_root in grok::host_session_roots(&home.join(home_name)) {
                if !roots.contains(&host_root) {
                    roots.push(host_root);
                }
            }
        }
        // Gemini CLI keeps a second tree beside `tmp/`: the desktop/IDE
        // integration writes its sessions under `.gemini/gemini-cli`. The
        // session file matcher accepts both roots because it keys on the
        // `session-*` basename, not on the parent directory.
        if cli_key == GatewayUsageTool::Gemini {
            let extended = home.join(".gemini").join("gemini-cli");
            if !roots.contains(&extended) {
                roots.push(extended);
            }
        }
    }
    if cli_key == GatewayUsageTool::Codex {
        let archives = roots
            .iter()
            .filter_map(|root| root.parent().map(|parent| parent.join("archived_sessions")))
            .collect::<Vec<_>>();
        roots.extend(archives);
    }
    roots
}

/// Qoder CLI's transcript tree, read from `<config dir>/projects`.
///
/// Both builds ship the same code and read their config directory from the
/// environment: the international CLI honours `QODER_CONFIG_DIR`, the CN build
/// `QODERCN_CONFIG_DIR` (no underscore — verified in both shipped binaries).
/// Without the variable they fall back to `~/.qoder` and `~/.qoder-cn`.
fn qoder_cli_config_dir(variable: &str, default: &str) -> PathBuf {
    if let Some(root) = std::env::var_os(variable) {
        return PathBuf::from(root);
    }
    home_dir().unwrap_or_default().join(default)
}

fn qoder_cli_root(variable: &str, default: &str) -> PathBuf {
    qoder_cli_config_dir(variable, default).join("projects")
}

/// Tools whose transcript parser can consume a `SourceReaderSession` stream.
///
/// This list must stay identical to the accepted arms of
/// [`parsers::parse_file_from_reader_with_qoder_context`]: a tool that is offered as a reader
/// target but cannot be parsed from a stream would fail every file once routed,
/// instead of falling back to its native parser. Database-rooted tools and
/// tools whose sync adapter merges several sources keep their native adapter;
/// a source reader cannot express their unit of usage.
pub(crate) fn supports_transcript_reader(tool: GatewayUsageTool) -> bool {
    matches!(
        tool,
        GatewayUsageTool::QoderCli
            | GatewayUsageTool::QoderCliCn
            | GatewayUsageTool::Claude
            | GatewayUsageTool::Gemini
    )
}

/// Tools whose usage is an ordinary transcript file tree.
///
/// This is the legacy scan set: database-rooted tools and tools whose sync
/// adapter merges several sources are excluded. A rebuild pre-scans these
/// through [`NativeSourceReader`], which surfaces `PermissionDenied` instead of
/// silently treating an unreadable root as empty.
fn supports_native_file_scan(tool: GatewayUsageTool) -> bool {
    !reads_sqlite_database(tool)
        && !matches!(
            tool,
            GatewayUsageTool::Hermes
                | GatewayUsageTool::Agent
                | GatewayUsageTool::Plugin
                | GatewayUsageTool::OpenCode
                | GatewayUsageTool::OpenClaw
                | GatewayUsageTool::Qwencode
                | GatewayUsageTool::Antigravity
        )
}

/// Extension hints for a reader's `discover` call.
///
/// The host still applies the tool's own file-name rules afterwards; these
/// hints only keep a worker from walking files no parser could read.
fn transcript_extensions(tool: GatewayUsageTool) -> Vec<&'static str> {
    match tool {
        GatewayUsageTool::Gemini => vec!["json", "jsonl"],
        // Codex rewrites cold rollouts as `<name>.jsonl.zst`.
        GatewayUsageTool::Codex => vec!["jsonl", "zst"],
        // dsh publishes compressed generations as `<name>.jsonl.zstd`.
        GatewayUsageTool::Dsh => vec!["jsonl", "zstd"],
        _ => vec!["jsonl"],
    }
}

/// The root id a plugin reader exposes the Qoder model-label catalog under.
const DYNAMIC_MODEL_LABELS_ROOT: &str = "dynamic_model_labels";

/// Whether the host can resolve one `(toolKey, sourceKind)` selector.
///
/// This is the authoritative capability matrix shared by probe validation and
/// [`resolve_reader_roots`]. `transcript` is
/// limited to the tools whose parser accepts a reader stream (see
/// [`supports_transcript_reader`]); `dynamic_model_labels` exists only for the
/// two Qoder CLI editions.
pub(crate) fn validate_reader_target(tool_key: &str, source_kind: &str) -> Result<(), String> {
    let tool_key = tool_key.trim().to_ascii_lowercase();
    let source_kind = source_kind.trim().to_ascii_lowercase();
    let tool = GatewayUsageTool::all()
        .into_iter()
        .find(|tool| tool.as_str() == tool_key)
        .ok_or_else(|| format!("Unsupported toolKey '{tool_key}'"))?;
    match source_kind.as_str() {
        "transcript" if supports_transcript_reader(tool) => Ok(()),
        "transcript" => Err(format!(
            "Unsupported reader target '{tool_key}/transcript': {} transcripts cannot be parsed \
             from a reader stream",
            tool.as_str()
        )),
        "dynamic_model_labels" if is_qoder_cli(tool) => Ok(()),
        "dynamic_model_labels" => Err(format!(
            "Unsupported reader target '{tool_key}/dynamic_model_labels': {} has no dynamic \
             model label catalog",
            tool.as_str()
        )),
        other => Err(format!("Unsupported sourceKind '{other}'")),
    }
}

/// Resolve the declared roots of one built-in source.
///
/// Shared by the explicit probe and the importer so a reader tests the same
/// paths it will later be asked to read. `tool_key` is the persistent
/// `GatewayUsageTool::as_str()` spelling (`qodercli`, `qodercli_cn`, ...).
pub(crate) fn resolve_reader_roots(
    db: &SqliteDbState,
    tool_key: &str,
    source_kind: &str,
) -> Result<(Vec<ReaderRootSpec>, Vec<&'static str>), ReaderError> {
    validate_reader_target(tool_key, source_kind).map_err(ReaderError::unsupported)?;
    let tool_key = tool_key.trim().to_ascii_lowercase();
    let tool = GatewayUsageTool::all()
        .into_iter()
        .find(|tool| tool.as_str() == tool_key)
        .ok_or_else(|| ReaderError::unsupported(format!("Unknown usage tool '{tool_key}'")))?;
    let source_kind = source_kind.trim().to_ascii_lowercase();
    match source_kind.as_str() {
        "transcript" => {
            let roots = default_session_roots(db, tool)
                .into_iter()
                .enumerate()
                .map(|(index, path)| ReaderRootSpec {
                    root_id: format!("root-{index}"),
                    path,
                    mode: ReaderRootMode::Dir,
                })
                .collect();
            Ok((roots, transcript_extensions(tool)))
        }
        "dynamic_model_labels" => {
            let (variable, default) = match tool {
                GatewayUsageTool::QoderCli => ("QODER_CONFIG_DIR", ".qoder"),
                GatewayUsageTool::QoderCliCn => ("QODERCN_CONFIG_DIR", ".qoder-cn"),
                other => {
                    return Err(ReaderError::unsupported(format!(
                        "{} has no dynamic model label catalog",
                        other.as_str()
                    )))
                }
            };
            let path = qoder_cli_config_dir(variable, default)
                .join(".auth")
                .join("dynamic-texts.json");
            Ok((
                vec![ReaderRootSpec {
                    root_id: DYNAMIC_MODEL_LABELS_ROOT.to_string(),
                    path,
                    mode: ReaderRootMode::File,
                }],
                Vec::new(),
            ))
        }
        other => Err(ReaderError::unsupported(format!(
            "Unknown source kind '{other}'"
        ))),
    }
}

/// MiMoCode keeps an OpenCode-derived store under a per-platform data
/// directory: `mimocode.db`, or the newest channel database
/// `mimocode-<channel>.db`.
fn mimocode_db_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("MIMOCODE_HOME") {
        dirs.push(PathBuf::from(home).join("data"));
    } else if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(xdg).join("mimocode"));
    } else {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("mimocode"));
        }
        if let Some(roaming) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(roaming).join("mimocode"));
        }
        if let Some(home) = home_dir() {
            dirs.push(home.join(".local/share/mimocode"));
        }
    }
    for dir in dirs {
        let default = dir.join("mimocode.db");
        if default.is_file() {
            return vec![default];
        }
        let mut channels = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                name.starts_with("mimocode-") && name.ends_with(".db")
                            })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        channels.sort_by_key(|path| {
            std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        });
        if let Some(active) = channels.pop() {
            return vec![active];
        }
    }
    Vec::new()
}

fn source_identity(cli_key: GatewayUsageTool, path: &Path) -> String {
    if matches!(
        cli_key,
        GatewayUsageTool::Pi
            | GatewayUsageTool::OhMyPi
            | GatewayUsageTool::OmoNative
            | GatewayUsageTool::Dsh
            | GatewayUsageTool::Grok
            | GatewayUsageTool::Kimi
            | GatewayUsageTool::KimiCli
            | GatewayUsageTool::ClaudeDesktop
            | GatewayUsageTool::OpenClaw
            | GatewayUsageTool::Antigravity
            | GatewayUsageTool::PrimeAgent
            | GatewayUsageTool::QoderCli
            | GatewayUsageTool::QoderCliCn
    ) {
        // Generic basenames (audit, updates, wire, session) occur in many
        // directories. The file cursor is physical; invocation IDs are native.
        return format!(
            "file:{:x}",
            Sha256::digest(path.to_string_lossy().as_bytes())
        );
    }
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown");
    if stem.starts_with("agent-") {
        if let Some(parent_session) = path
            .ancestors()
            .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "subagents"))
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
        {
            return format!("{parent_session}:{stem}");
        }
    }
    if cli_key == GatewayUsageTool::Codex && stem.len() >= 36 {
        if let Some(suffix) = stem.get(stem.len() - 36..) {
            if uuid::Uuid::parse_str(suffix).is_ok() {
                return suffix.to_string();
            }
        }
        // Codex compresses rollouts in place (`x.jsonl` -> `x.jsonl.zst`, the
        // original then deleted). `Path::file_stem` only strips the LAST
        // extension, so `rollout-...-<uuid>.jsonl.zst` yields a stem ending in
        // `.jsonl` and the 36-char tail is never the UUID. Strip the known
        // double extension first, or the identity drifts on every compression
        // cycle (old ledger rows orphaned, file re-scanned as a new source).
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if let Some(zst_stem) = file_name.strip_suffix(".jsonl.zst") {
            if zst_stem.len() >= 36 {
                if let Some(suffix) = zst_stem.get(zst_stem.len() - 36..) {
                    if uuid::Uuid::parse_str(suffix).is_ok() {
                        return suffix.to_string();
                    }
                }
            }
        }
    }
    if matches!(
        stem,
        "chat_history" | "context" | "wire" | "messages" | "transcript"
    ) {
        let parent = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or("unknown");
        return format!("{parent}:{stem}");
    }
    stem.to_string()
}

/// Tools whose root is one SQLite database rather than a transcript tree.
fn reads_sqlite_database(cli_key: GatewayUsageTool) -> bool {
    matches!(
        cli_key,
        GatewayUsageTool::Zcode
            | GatewayUsageTool::Devin
            | GatewayUsageTool::Minimax
            | GatewayUsageTool::Mimocode
            | GatewayUsageTool::QoderIde
            | GatewayUsageTool::QoderIdeCn
    )
}

/// Whether one discovered path is a transcript this tool imports.
fn session_file_accepted(cli_key: GatewayUsageTool, root: &Path, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return false;
    };
    match cli_key {
        GatewayUsageTool::Claude | GatewayUsageTool::ClaudeDesktop => extension == "jsonl",
        // Codex rewrites cold rollouts as `<name>.jsonl.zst` and reads
        // them back transparently; both spellings carry the same usage.
        GatewayUsageTool::Codex => {
            name.starts_with("rollout-") && (extension == "jsonl" || name.ends_with(".jsonl.zst"))
        }
        GatewayUsageTool::Gemini => {
            matches!(extension, "json" | "jsonl") && name.starts_with("session-")
        }
        GatewayUsageTool::Antigravity => antigravity::is_transcript(path),
        GatewayUsageTool::Grok => {
            (name == "updates.jsonl"
                && !path
                    .components()
                    .any(|part| part.as_os_str() == "subagents"))
                || grok::is_unified_log(path)
        }
        GatewayUsageTool::Kimi | GatewayUsageTool::KimiCli => kimi::is_usage_file(cli_key, path),
        GatewayUsageTool::Pi | GatewayUsageTool::OhMyPi | GatewayUsageTool::OmoNative => {
            extension == "jsonl"
        }
        GatewayUsageTool::Dsh => dsh::generation(path).is_some(),
        GatewayUsageTool::Hermes => false,
        // A SQLite database, not a transcript tree; its reader is
        // chosen in `parse_file` and never reaches this walk.
        GatewayUsageTool::Zcode => false,
        GatewayUsageTool::OpenClaw => open_claw::is_transcript(path),
        GatewayUsageTool::OpenCode => {
            extension == "json"
                && path.strip_prefix(root).ok().is_some_and(|relative| {
                    relative.starts_with(Path::new("storage").join("message"))
                })
        }
        GatewayUsageTool::PrimeAgent => extension == "jsonl",
        GatewayUsageTool::Musecode => musecode::is_session_file(path),
        GatewayUsageTool::Cmdcode => cmdcode::is_session_file(path),
        GatewayUsageTool::Qwencode => qwencode::is_usage_file(path),
        // Every `*.jsonl` under the project tree is a session, including
        // `<session>/subagents/*.jsonl` children.
        GatewayUsageTool::QoderCli | GatewayUsageTool::QoderCliCn => extension == "jsonl",
        GatewayUsageTool::Workbuddy
        | GatewayUsageTool::WorkbuddyAi
        | GatewayUsageTool::Codebuddy => extension == "jsonl",
        // SQLite tools are never reached by this walk.
        GatewayUsageTool::Devin
        | GatewayUsageTool::Minimax
        | GatewayUsageTool::Mimocode
        | GatewayUsageTool::QoderIde
        | GatewayUsageTool::QoderIdeCn => false,
        // Agent and direct plugin API usage come from gateway proxy rows, not
        // transcripts.
        GatewayUsageTool::Agent | GatewayUsageTool::Plugin => false,
    }
}

/// Apply the tool's cross-file selection (newest generation, canonical copy).
fn select_session_files(cli_key: GatewayUsageTool, files: Vec<PathBuf>) -> Vec<PathBuf> {
    if cli_key == GatewayUsageTool::Dsh {
        dsh::select_generations(files)
    } else if cli_key == GatewayUsageTool::ClaudeDesktop {
        desktop::select_sources(files)
    } else if cli_key == GatewayUsageTool::OpenClaw {
        open_claw::canonical_files(files)
    } else if cli_key == GatewayUsageTool::Antigravity {
        antigravity::select_sources(files)
    } else if cli_key == GatewayUsageTool::PrimeAgent {
        prime_agent::canonical_files(files)
    } else {
        files
    }
}

/// Legacy direct walk for tools with a dedicated sync adapter.
///
/// Ordinary transcript tools go through [`SessionFile`] enumeration instead;
/// `WalkDir`'s per-entry errors are deliberately not surfaced here because
/// these roots also contain databases and side files that are expected to be
/// unreadable.
fn session_files(cli_key: GatewayUsageTool, root: &Path) -> Vec<PathBuf> {
    // These tools keep one SQLite database rather than a transcript tree, so
    // their "root" is that file. Without this the walk below silently returns
    // nothing and the tool looks like it has no usage.
    if reads_sqlite_database(cli_key) {
        return root
            .is_file()
            .then(|| vec![root.to_path_buf()])
            .unwrap_or_default();
    }
    if !root.is_dir() {
        return Vec::new();
    }
    let files = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .filter(|path| session_file_accepted(cli_key, root, path))
        .collect();
    select_session_files(cli_key, files)
}

fn modified_nanos(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn load_states(db: &SqliteDbState) -> Result<HashMap<String, SourceState>, String> {
    db.with_conn(|conn| {
        let mut statement = conn
            .prepare("SELECT id, json(data) FROM usage_session_state")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| error.to_string())?;
        let mut states = HashMap::new();
        for row in rows {
            let (id, value) = row.map_err(|error| error.to_string())?;
            states.insert(
                id,
                serde_json::from_str(&value)
                    .map_err(|error| format!("Invalid session sync state: {error}"))?,
            );
        }
        Ok(states)
    })
}

/// Persist one ledger state row without touching the in-memory index. Used by
/// pipeline transactions, which hand the committed state to the active
/// [`LazyLedger`] instead of invalidating the cache mid-pass.
fn save_state_unchecked(
    conn: &Connection,
    source_id: &str,
    state: &SourceState,
) -> Result<(), String> {
    let json = serde_json::to_string(state).map_err(|error| error.to_string())?;
    let timestamp = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO usage_session_state (id, data, created_at, updated_at)
         VALUES (?1, jsonb(?2), ?3, ?3)
         ON CONFLICT(id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
        params![source_id, json, timestamp],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

/// Direct ledger write used outside the pipeline (tests, diagnostics). It
/// invalidates every in-memory index so the next sync reads the new row.
#[cfg_attr(not(test), allow(dead_code))]
fn save_state(conn: &Connection, source_id: &str, state: &SourceState) -> Result<(), String> {
    save_state_unchecked(conn, source_id, state)?;
    invalidate_caches();
    Ok(())
}

/// One read of the whole model pricing table for a sync pass.
fn load_model_prices(db: &SqliteDbState) -> Result<Vec<[String; 5]>, String> {
    db.with_conn(|conn| {
        let mut query = conn
            .prepare(
                "SELECT model_id, input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million
                 FROM model_pricing ORDER BY model_id",
            )
            .map_err(|error| error.to_string())?;
        let rows = query
            .query_map([], |row| {
                Ok([
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ])
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    })
}

/// Stable hash of the pricing table, shared by the cost-reconciliation
/// fingerprint and the external-database gates.
fn model_prices_hash(prices: &[[String; 5]]) -> Result<[u8; 32], String> {
    let mut signature = Sha256::new();
    signature.update(b"native-cost-reconciliation-v3");
    signature.update(serde_json::to_vec(prices).map_err(|error| error.to_string())?);
    Ok(signature.finalize().into())
}

/// Load the pricing table once per pass; failures are logged and degrade to
/// "no shared prices" so the sync continues with per-tool reads or no gate.
fn load_shared_model_prices(db: &SqliteDbState) -> Option<(Vec<[String; 5]>, [u8; 32])> {
    let prices = match load_model_prices(db) {
        Ok(prices) => prices,
        Err(error) => {
            log::warn!("Failed to load model pricing for session cost reconciliation: {error}");
            return None;
        }
    };
    match model_prices_hash(&prices) {
        Ok(hash) => Some((prices, hash)),
        Err(error) => {
            log::warn!("Failed to hash model pricing for session cost reconciliation: {error}");
            None
        }
    }
}

/// The token-event timeline a Codex child inherited from its parent.
///
/// The child copied the parent's conversation as it stood at fork time. For a
/// `paginated` parent that conversation is spread over several rollout files
/// chained by `history_base`, so the timeline is the concatenation of every
/// page's events up to the byte offset its child recorded — reading only the
/// newest file would leave most of the copied history unmatched, and the child
/// would bill it again as its own work.
fn read_codex_parent_snapshots(
    parent_paths: &[PathBuf],
    fallback_timestamp: i64,
) -> Result<Vec<parsers::CodexSnapshot>, String> {
    use crate::coding::session_manager::codex_rollout;
    let mut snapshots = Vec::new();
    // Several index keys (thread id, rollout id, file stem) can point at the
    // same file, so a lineage must contribute each rollout exactly once. The
    // parent list is filename-sorted (base page first), so the FIRST time a
    // path arrives it may carry no upper bound (a base page resolved on its
    // own is `Lineage::single`) while a LATER arrival carries the bound its
    // child recorded. Keeping the first appearance verbatim made the whole
    // ancestor page read to EOF; merging the tighter bound is what the child
    // is actually allowed to see.
    let mut seen_rollouts: HashMap<std::path::PathBuf, Option<u64>> = HashMap::new();
    let keep_segment =
        |segment: codex_rollout::LineageSegment,
         seen: &mut HashMap<std::path::PathBuf, Option<u64>>| {
            match seen.get_mut(&segment.path) {
                // First sighting: record path + bound as-is.
                None => {
                    seen.insert(segment.path.clone(), segment.end_byte_offset);
                    true
                }
                // Repeat sighting: keep the segment only if it tightens the
                // bound (a bound appearing where there was none, or a smaller
                // bound). `None` twice means the same unlimited read.
                Some(recorded) => {
                    let tighter = match (*recorded, segment.end_byte_offset) {
                        (None, Some(_)) => true,
                        (Some(current), Some(next)) => next < current,
                        (_, None) => false,
                    };
                    if tighter {
                        *recorded = segment.end_byte_offset;
                    }
                    tighter
                }
            }
        };
    for parent_path in parent_paths {
        let lineage = match codex_rollout::sessions_root_of(parent_path) {
            Some(root) => codex_rollout::resolve_lineage(&root, parent_path),
            None => codex_rollout::Lineage::single(parent_path.clone()),
        };
        let unseen = codex_rollout::Lineage {
            segments: lineage
                .segments
                .into_iter()
                .filter(|segment| keep_segment(segment.clone(), &mut seen_rollouts))
                .collect(),
        };
        snapshots.extend(parsers::read_codex_lineage_snapshots(
            &unseen,
            fallback_timestamp,
        )?);
    }
    Ok(snapshots)
}

/// One file the sync loop must parse.
enum SessionFile {
    /// Produced by a `SourceReaderSession`; the metadata comes from discovery.
    Discovered(DiscoveredFile),
    /// Produced by the legacy walk of a tool with a dedicated sync adapter.
    Path(PathBuf),
}

impl SessionFile {
    fn path(&self) -> &Path {
        match self {
            Self::Discovered(file) => &file.logical_path,
            Self::Path(path) => path,
        }
    }
}

/// Declared transcript roots of one tool, numbered in source order.
fn reader_root_specs(
    sources: &[(GatewayUsageTool, PathBuf)],
    tool: GatewayUsageTool,
) -> Vec<ReaderRootSpec> {
    sources
        .iter()
        .filter(|(key, _)| *key == tool)
        .enumerate()
        .map(|(index, (_, root))| ReaderRootSpec {
            root_id: format!("root-{index}"),
            path: root.clone(),
            mode: ReaderRootMode::Dir,
        })
        .collect()
}

/// Every automatically active reader keyed by `(toolKey, sourceKind)`.
///
/// The plugin switch is the single source of truth: enabled plugins own the
/// exact targets their readers declare. A failed read is treated as "no active
/// readers" because that is exactly the pre-plugin native path, and a corrupt
/// plugin table must not stop all usage collection.
fn active_reader_map(db: &SqliteDbState) -> HashMap<(String, String), ActivePluginReader> {
    match resolve_active_readers(db) {
        Ok(readers) => readers,
        Err(error) => {
            log::warn!("Failed to resolve active reader plugins; using native readers: {error}");
            HashMap::new()
        }
    }
}

fn active_reader_for<'a>(
    readers: &'a HashMap<(String, String), ActivePluginReader>,
    tool: GatewayUsageTool,
    source_kind: &str,
) -> Option<&'a ActivePluginReader> {
    readers.get(&(tool.as_str().to_string(), source_kind.to_string()))
}

/// Discover through a plugin reader and apply the tool's native file rules.
fn discover_through_reader(
    cli_key: GatewayUsageTool,
    roots: &[ReaderRootSpec],
    session: &mut PluginSourceReader,
) -> Result<Vec<DiscoveredFile>, ReaderError> {
    let extensions = transcript_extensions(cli_key);
    let mut files = Vec::new();
    for root in roots {
        match session.discover(&root.root_id, &extensions) {
            Ok(found) => files.extend(found),
            // One missing root is an empty source; the other roots of the same
            // tool still own their files. Only real failures abort the scan.
            Err(error) if error.code() == "not_found" => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(select_discovered_files(cli_key, roots, files))
}

/// Discover through the host-process reader. Unlike the legacy walk this
/// surfaces `PermissionDenied` instead of silently returning no files.
fn discover_native_files(
    cli_key: GatewayUsageTool,
    roots: &[ReaderRootSpec],
) -> Result<Vec<DiscoveredFile>, ReaderError> {
    let extensions = transcript_extensions(cli_key);
    let mut reader = NativeSourceReader::new(roots.to_vec())?;
    let mut files = Vec::new();
    for root in roots {
        match reader.discover(&root.root_id, &extensions) {
            Ok(found) => files.extend(found),
            Err(error) if error.code() == "not_found" => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(select_discovered_files(cli_key, roots, files))
}

/// Count what a rebuild would import, before anything destructive runs.
///
/// A rebuild deletes by `cli_key` regardless of how much the following scan
/// finds. The pre-scan therefore mirrors the import's own discovery: tools
/// with an active reader go through it, unclaimed transcript tools through
/// [`NativeSourceReader`] (which surfaces `PermissionDenied` instead of
/// silently returning an empty list), and the remaining tools through the
/// legacy walk plus their database adapters. Any active-reader open or
/// discovery failure aborts the rebuild while the ledger is still intact.
fn scan_rebuild_sources(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    plugins: Option<&PluginManagerState>,
    now: i64,
    agents: &[AgentManifest],
) -> Result<usize, String> {
    let active_readers = active_reader_map(db);
    let mut tools = Vec::new();
    let mut seen_tools = HashSet::new();
    for (tool, _) in sources {
        if seen_tools.insert(*tool) {
            tools.push(*tool);
        }
    }

    let mut scanned = 0usize;
    for tool in tools {
        let roots = reader_root_specs(sources, tool);
        if supports_transcript_reader(tool) {
            if let Some(binding) = active_reader_for(&active_readers, tool, "transcript") {
                let manager = plugins.ok_or_else(|| {
                    format!(
                        "An active reader for '{}' is configured but no plugin manager is \
                         available; refusing to rebuild before clearing imported usage",
                        tool.as_str()
                    )
                })?;
                let mut session = manager
                    .readers()
                    .open_plugin_session_blocking(&binding.plugin_id, &binding.reader_id, &roots)
                    .map_err(|error| {
                        format!(
                            "Reader plugin '{}' could not open {} transcripts ({}); refusing to \
                             rebuild before clearing imported usage: {error}",
                            binding.plugin_id,
                            tool.as_str(),
                            binding.reader_id
                        )
                    })?;
                let discovered = discover_through_reader(tool, &roots, &mut session);
                let _ = session.shutdown();
                match discovered {
                    // A root that does not exist yet is an empty source, the
                    // same rule the sync applies.
                    Ok(files) => scanned += files.len(),
                    Err(error) if error.code() == "not_found" => {}
                    Err(error) => {
                        return Err(format!(
                            "Reader plugin '{}' could not discover {} transcripts ({}); refusing \
                             to rebuild before clearing imported usage: {error}",
                            binding.plugin_id,
                            tool.as_str(),
                            binding.reader_id
                        ))
                    }
                }
                continue;
            }
        }
        if supports_native_file_scan(tool) {
            let files = discover_native_files(tool, &roots).map_err(|error| {
                format!(
                    "Could not scan {} session files; refusing to rebuild before clearing \
                     imported usage: {error}",
                    tool.as_str()
                )
            })?;
            scanned += files.len();
            if tool == GatewayUsageTool::Grok {
                let root_paths: Vec<PathBuf> =
                    roots.iter().map(|root| root.path.clone()).collect();
                scanned += grok::host_usage_files(&root_paths).len();
            }
            if is_qoder_cli(tool) {
                if let Some(runs_dir) = qoder_fork_runs_dir_for_sources(sources, tool) {
                    if let Ok(entries) = fs::read_dir(&runs_dir) {
                        scanned += entries
                            .flatten()
                            .filter(|entry| entry.path().join("qodercli.log").is_file())
                            .count();
                    }
                }
            }
            continue;
        }

        let tool_roots = sources
            .iter()
            .filter(|(key, _)| *key == tool)
            .map(|(_, root)| root.clone())
            .collect::<Vec<_>>();
        for root in &tool_roots {
            scanned += session_files(tool, root).len();
            match tool {
                GatewayUsageTool::Hermes => {
                    scanned += hermes::database_paths(root).len();
                }
                GatewayUsageTool::OpenClaw => {
                    scanned += open_claw::database_files(root).len();
                }
                // OpenCode's root is the data directory, not the database
                // file, so the legacy walk does not see this one.
                GatewayUsageTool::OpenCode if root.join("opencode.db").is_file() => {
                    scanned += 1;
                }
                _ => {}
            }
        }
        if tool == GatewayUsageTool::Antigravity {
            scanned += antigravity::database_count(&tool_roots);
        }
    }
    // Plugin agents run the same read-only `collectSessionUsage` the sync will
    // use. Any failure aborts before the backup and the destructive clear; a
    // successful empty result simply contributes zero rows.
    for agent in agents {
        let collection = agent_sessions::collect_agent_session_usage_paged(
            agent,
            None,
            now * 1000,
            plugins,
            agent_sessions::USAGE_REBUILD_TOTAL_BUDGET,
        )
        .map_err(|error| {
            format!(
                "Plugin agent '{}' could not collect session usage; refusing to rebuild \
                 before clearing imported usage: {error}",
                agent.id
            )
        })?;
        if collection.truncated {
            log::warn!(
                "Plugin agent '{}' usage pre-scan was truncated after {} page(s); continuing \
                 the rebuild with the {} record(s) already scanned",
                agent.id,
                collection.pages,
                collection.records.len()
            );
        }
        scanned += collection.records.len();
    }
    Ok(scanned)
}

/// Apply the same acceptance and cross-file selection rules as [`session_files`].
fn select_discovered_files(
    cli_key: GatewayUsageTool,
    roots: &[ReaderRootSpec],
    files: Vec<DiscoveredFile>,
) -> Vec<DiscoveredFile> {
    let root_paths = roots
        .iter()
        .map(|root| (root.root_id.as_str(), root.path.as_path()))
        .collect::<HashMap<_, _>>();
    let accepted = files
        .into_iter()
        .filter(|file| {
            root_paths
                .get(file.root_id.as_str())
                .is_none_or(|root| session_file_accepted(cli_key, root, &file.logical_path))
        })
        .collect::<Vec<_>>();
    let selected = select_session_files(
        cli_key,
        accepted
            .iter()
            .map(|file| file.logical_path.clone())
            .collect(),
    )
    .into_iter()
    .collect::<HashSet<_>>();
    accepted
        .into_iter()
        .filter(|file| selected.contains(&file.logical_path))
        .collect()
}

fn is_qoder_cli(tool: GatewayUsageTool) -> bool {
    matches!(
        tool,
        GatewayUsageTool::QoderCli | GatewayUsageTool::QoderCliCn
    )
}

/// The Qoder config directory the job's transcript root belongs to.
fn qoder_config_dir_for_sources(
    sources: &[(GatewayUsageTool, PathBuf)],
    tool: GatewayUsageTool,
) -> Option<PathBuf> {
    sources
        .iter()
        .find(|(key, _)| *key == tool)
        .and_then(|(_, root)| root.parent().map(Path::to_path_buf))
}

fn qoder_dynamic_labels_file(
    sources: &[(GatewayUsageTool, PathBuf)],
    tool: GatewayUsageTool,
) -> Option<PathBuf> {
    qoder_config_dir_for_sources(sources, tool)
        .map(|config_dir| config_dir.join(".auth").join("dynamic-texts.json"))
}

/// Read the Qoder model-label catalog once through the reader that is already
/// open for the transcript, or through a short-lived labels-only session.
fn read_dynamic_labels_from_session(session: &mut PluginSourceReader) -> HashMap<String, String> {
    match session.open_read(DYNAMIC_MODEL_LABELS_ROOT, "dynamic-texts.json") {
        Ok(mut stream) => {
            let mut text = String::new();
            match std::io::Read::read_to_string(&mut stream, &mut text) {
                Ok(_) => qoder_cli::parse_dynamic_model_labels_str(&text),
                Err(error) => {
                    log::warn!("Failed to read dynamic model labels through the reader: {error}");
                    HashMap::new()
                }
            }
        }
        // An absent catalog is normal for installs that never selected a
        // model; raw model keys stay readable.
        Err(error) if error.code() == "not_found" => HashMap::new(),
        Err(error) => {
            log::warn!("Failed to open dynamic model labels through the reader: {error}");
            HashMap::new()
        }
    }
}

/// Resolve `<config_dir>` when a Qoder transcript root is `<config_dir>/projects`.
fn qoder_fork_config_dir_for_sources(
    sources: &[(GatewayUsageTool, PathBuf)],
    tool: GatewayUsageTool,
) -> Option<PathBuf> {
    sources
        .iter()
        .find(|(key, _)| *key == tool)
        .and_then(|(_, root)| {
            if root.file_name().is_some_and(|name| name == "projects") {
                root.parent().map(Path::to_path_buf)
            } else if root.join("logs").join("runs").is_dir() {
                Some(root.clone())
            } else {
                None
            }
        })
}

fn qoder_fork_runs_dir_for_sources(
    sources: &[(GatewayUsageTool, PathBuf)],
    tool: GatewayUsageTool,
) -> Option<PathBuf> {
    qoder_fork_config_dir_for_sources(sources, tool)
        .map(|config_dir| config_dir.join("logs").join("runs"))
        .filter(|dir| dir.is_dir())
}

/// Extract the raw provider request id from a canonical `SESSION:...:<session>:request:<rid>`.
fn extract_provider_request_id(canonical_request_id: &str) -> Option<&str> {
    canonical_request_id
        .rsplit_once(":request:")
        .map(|(_, rid)| rid)
        .filter(|rid| !rid.is_empty())
}

/// A session model usable for background fork fallback: non-empty and not the
/// placeholder `"unknown"`.
fn qoder_usable_model(model: &str) -> Option<&str> {
    let trimmed = model.trim();
    (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("unknown")).then_some(trimmed)
}

/// Load existing Qoder session ownership and known provider request IDs from
/// SQLite so background fork logs can still resolve unchanged historical
/// sessions and dedupe against previously imported transcript/IDE rows.
fn load_existing_qoder_index(
    db: &SqliteDbState,
    cli_tool: GatewayUsageTool,
    ownership: &mut qoder_fork_logs::SessionOwnershipMap,
    known_requests: &mut HashSet<String>,
) -> Result<(), String> {
    #[cfg(test)]
    state_cache::test_record_named_probe(db, "load_existing_qoder_index");
    let ide_tool = qoder_context::ide_tool_for(cli_tool);
    db.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT request_id, app_type, session_id, project_path, model,
                        COALESCE(json_extract(usage_metadata, '$.native_provider'), '')
                            LIKE 'qoder_fork:%'
                 FROM proxy_request_logs
                 WHERE data_source = 'session' AND app_type IN (?1, ?2)
                 ORDER BY created_at DESC",
            )
            .map_err(|error| error.to_string())?;
        let rows = stmt
            .query_map(params![cli_tool.as_str(), ide_tool.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, bool>(5)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        for row in rows {
            let (req_id, app_type, session_id, project_path, model, is_fork_row) =
                row.map_err(|error| error.to_string())?;
            // Fork rows carry their own `fork.agent.completed` request id; do not
            // treat them as already-known transcript/IDE requests, otherwise a
            // parser revision rescan would skip and never repair them.
            if !is_fork_row {
                if let Some(raw_rid) = extract_provider_request_id(&req_id) {
                    known_requests.insert(raw_rid.to_string());
                }
            }
            if let Some(sid) = session_id.filter(|s| !s.trim().is_empty()) {
                let owner_tool = if app_type == ide_tool.as_str() {
                    ide_tool
                } else {
                    cli_tool
                };
                let owner = ownership
                    .entry(sid)
                    .or_insert_with(|| qoder_fork_logs::SessionOwnership {
                        tool: owner_tool,
                        project_path: None,
                        model: None,
                    });
                if owner
                    .project_path
                    .as_deref()
                    .is_none_or(|path| path.trim().is_empty())
                {
                    owner.project_path = project_path.filter(|path| !path.trim().is_empty());
                }
                if !is_fork_row && owner.model.is_none() {
                    if let Some(model) = model.as_deref().and_then(qoder_usable_model) {
                        owner.model = Some(model.to_string());
                    }
                }
            }
        }
        Ok(())
    })
}

/// Test helper: sync without a plugin manager (no reader bindings).
///
/// Passes empty Qoder Desktop contexts so unit tests never accidentally read
/// the developer machine's real `com.qoder*.app.stable/main.sqlite` or
/// `local.db`; tests exercising Desktop context association use
/// [`sync_sources_with_qoder_contexts`].
#[cfg(test)]
fn sync_sources(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    now: i64,
    reports_rebuild_progress: bool,
) -> Result<GatewaySessionUsageImportResult, String> {
    let cli_keys = sources.iter().map(|(tool, _)| *tool).collect::<Vec<_>>();
    sync_sources_core_with_qoder_contexts(
        db,
        sources,
        &cli_keys,
        now,
        reports_rebuild_progress,
        true,
        None,
        None,
        Some(HashMap::new()),
    )
}

/// Test helper: sync with explicit fixture `QoderAppContext` per edition.
#[cfg(test)]
fn sync_sources_with_qoder_contexts(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    now: i64,
    qoder_contexts: HashMap<GatewayUsageTool, qoder_context::QoderAppContext>,
) -> Result<GatewaySessionUsageImportResult, String> {
    let cli_keys = sources.iter().map(|(tool, _)| *tool).collect::<Vec<_>>();
    sync_sources_core_with_qoder_contexts(
        db,
        sources,
        &cli_keys,
        now,
        false,
        true,
        None,
        None,
        Some(qoder_contexts),
    )
}

/// Test helper: sync an explicit plugin-agent list without discovery.
#[cfg(test)]
fn sync_sources_with_agent_usage(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    cli_keys: &[GatewayUsageTool],
    now: i64,
    agents: &[AgentManifest],
) -> Result<GatewaySessionUsageImportResult, String> {
    sync_sources_core_with_qoder_contexts(
        db,
        sources,
        cli_keys,
        now,
        false,
        true,
        None,
        Some(agents),
        Some(HashMap::new()),
    )
}

/// Test seam for the two-phase import: explicit sources and agents, no plugin
/// manager discovery.
#[cfg(test)]
async fn import_session_usage_for_test(
    db: SqliteDbState,
    cli_keys: Vec<GatewayUsageTool>,
    sources: Vec<(GatewayUsageTool, PathBuf)>,
    agents: Vec<AgentManifest>,
    background: bool,
) -> Result<GatewaySessionUsageImportResult, String> {
    import_session_usage_core(db, cli_keys, Some(sources), Some(agents), None, background).await
}

/// [`sync_sources_core`] with the selection derived from the source list.
#[cfg(test)]
fn sync_sources_with_plugins(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    now: i64,
    reports_rebuild_progress: bool,
    plugins: Option<&PluginManagerState>,
) -> Result<GatewaySessionUsageImportResult, String> {
    let cli_keys = sources.iter().map(|(tool, _)| *tool).collect::<Vec<_>>();
    sync_sources_core_with_qoder_contexts(
        db,
        sources,
        &cli_keys,
        now,
        reports_rebuild_progress,
        true,
        plugins,
        None,
        Some(HashMap::new()),
    )
}

fn sync_sources_core(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    cli_keys: &[GatewayUsageTool],
    now: i64,
    reports_rebuild_progress: bool,
    include_plugin_agents: bool,
    plugins: Option<&PluginManagerState>,
    explicit_agents: Option<&[AgentManifest]>,
) -> Result<GatewaySessionUsageImportResult, String> {
    sync_sources_core_with_qoder_contexts(
        db,
        sources,
        cli_keys,
        now,
        reports_rebuild_progress,
        include_plugin_agents,
        plugins,
        explicit_agents,
        None,
    )
}

/// Lazily loaded Qoder model-label catalog per edition.
///
/// The catalog is only read when a Qoder transcript is actually parsed (main
/// loop, fork run logs or a cost reparse), so an idle sync never starts a
/// labels-only reader worker or touches the config directory.
struct LazyQoderLabels<'a> {
    sources: &'a [(GatewayUsageTool, PathBuf)],
    active_readers: &'a HashMap<(String, String), ActivePluginReader>,
    plugins: Option<&'a PluginManagerState>,
    loaded: HashMap<GatewayUsageTool, HashMap<String, String>>,
}

impl<'a> LazyQoderLabels<'a> {
    fn new(
        sources: &'a [(GatewayUsageTool, PathBuf)],
        active_readers: &'a HashMap<(String, String), ActivePluginReader>,
        plugins: Option<&'a PluginManagerState>,
    ) -> Self {
        Self {
            sources,
            active_readers,
            plugins,
            loaded: HashMap::new(),
        }
    }

    fn ensure_loaded(
        &mut self,
        tool: GatewayUsageTool,
        transcript_reader: Option<&mut PluginSourceReader>,
    ) {
        if self.loaded.contains_key(&tool) {
            return;
        }
        let labels = self.load_labels(tool, transcript_reader);
        self.loaded.insert(tool, labels);
    }

    fn get(&self, tool: GatewayUsageTool) -> Option<&HashMap<String, String>> {
        self.loaded.get(&tool)
    }

    fn load_labels(
        &self,
        tool: GatewayUsageTool,
        transcript_reader: Option<&mut PluginSourceReader>,
    ) -> HashMap<String, String> {
        let Some(binding) = active_reader_for(self.active_readers, tool, "dynamic_model_labels")
        else {
            return qoder_config_dir_for_sources(self.sources, tool)
                .map(|config_dir| qoder_cli::load_dynamic_model_labels(&config_dir))
                .unwrap_or_default();
        };
        let Some(manager) = self.plugins else {
            return HashMap::new();
        };
        let shares_transcript_worker =
            active_reader_for(self.active_readers, tool, "transcript").is_some_and(|transcript| {
                transcript.plugin_id == binding.plugin_id
                    && transcript.reader_id == binding.reader_id
            });
        if shares_transcript_worker {
            return transcript_reader
                .map(read_dynamic_labels_from_session)
                .unwrap_or_default();
        }
        let roots = qoder_dynamic_labels_file(self.sources, tool)
            .map(|path| {
                vec![ReaderRootSpec {
                    root_id: DYNAMIC_MODEL_LABELS_ROOT.to_string(),
                    path,
                    mode: ReaderRootMode::File,
                }]
            })
            .unwrap_or_default();
        if roots.is_empty() {
            return HashMap::new();
        }
        match manager.readers().open_plugin_session_blocking(
            &binding.plugin_id,
            &binding.reader_id,
            &roots,
        ) {
            Ok(mut session) => {
                let labels = read_dynamic_labels_from_session(&mut session);
                session.shutdown().ok();
                labels
            }
            Err(error) => {
                log::warn!(
                    "Reader plugin '{}' could not open the {} model labels: {error}",
                    binding.plugin_id,
                    tool.as_str()
                );
                HashMap::new()
            }
        }
    }
}

/// Lazily loaded Qoder Desktop metadata context per edition.
struct LazyQoderContexts {
    loaded: HashMap<GatewayUsageTool, qoder_context::QoderAppContext>,
    /// `true` when a caller supplied fixture contexts; host databases are
    /// never read in that mode.
    fixture_only: bool,
    default_context: OnceLock<qoder_context::QoderAppContext>,
}

impl LazyQoderContexts {
    fn new(preloaded: Option<HashMap<GatewayUsageTool, qoder_context::QoderAppContext>>) -> Self {
        match preloaded {
            Some(map) => Self {
                loaded: map,
                fixture_only: true,
                default_context: OnceLock::new(),
            },
            None => Self {
                loaded: HashMap::new(),
                fixture_only: false,
                default_context: OnceLock::new(),
            },
        }
    }

    fn ensure_loaded(&mut self, tool: GatewayUsageTool) {
        if self.fixture_only || !is_qoder_cli(tool) || self.loaded.contains_key(&tool) {
            return;
        }
        self.loaded.insert(tool, qoder_context::load_context(tool));
    }

    fn get(&self, tool: GatewayUsageTool) -> Option<&qoder_context::QoderAppContext> {
        self.loaded.get(&tool)
    }

    fn get_or_default(&self, tool: GatewayUsageTool) -> &qoder_context::QoderAppContext {
        self.get(tool).unwrap_or_else(|| {
            self.default_context
                .get_or_init(qoder_context::QoderAppContext::default)
        })
    }
}

fn sync_sources_core_with_qoder_contexts(
    db: &SqliteDbState,
    sources: &[(GatewayUsageTool, PathBuf)],
    cli_keys: &[GatewayUsageTool],
    now: i64,
    reports_rebuild_progress: bool,
    include_plugin_agents: bool,
    plugins: Option<&PluginManagerState>,
    explicit_agents: Option<&[AgentManifest]>,
    qoder_contexts_override: Option<HashMap<GatewayUsageTool, qoder_context::QoderAppContext>>,
) -> Result<GatewaySessionUsageImportResult, String> {
    let mut ledger = LazyLedger::open(db)?;
    let outcome = (|| -> Result<GatewaySessionUsageImportResult, String> {
        // Qoder Desktop metadata (`main.sqlite` + legacy `local.db`) is loaded
        // on demand the first time an edition actually parses a transcript or
        // fork run; fixture contexts supplied by tests are kept verbatim.
        let mut qoder_contexts = LazyQoderContexts::new(qoder_contexts_override);
        let mut qoder_session_ownership =
            HashMap::<GatewayUsageTool, qoder_fork_logs::SessionOwnershipMap>::new();
        let mut qoder_known_requests = HashMap::<GatewayUsageTool, HashSet<String>>::new();
        // Antigravity needs all of its profiles at once to dedupe a conversation
        // UUID that appears in more than one of them, so the first source triggers
        // one sync over the whole set.
        let antigravity_roots = sources
            .iter()
            .filter(|(cli_key, _)| *cli_key == GatewayUsageTool::Antigravity)
            .map(|(_, root)| root.clone())
            .collect::<Vec<_>>();
        let mut antigravity_synced = antigravity_roots.is_empty();
        let mut result = GatewaySessionUsageImportResult::default();
        let mut failed_tools = HashSet::new();

        // ---- active plugin readers: one session per tool for this job ----------
        let active_readers = active_reader_map(db);
        let mut reader_sessions = HashMap::<GatewayUsageTool, PluginSourceReader>::new();
        let mut reader_tools = Vec::new();
        let mut seen_tools = HashSet::new();
        for (tool, _) in sources {
            if supports_transcript_reader(*tool) && seen_tools.insert(*tool) {
                reader_tools.push(*tool);
            }
        }
        for tool in &reader_tools {
            let Some(binding) = active_reader_for(&active_readers, *tool, "transcript") else {
                continue;
            };
            let Some(manager) = plugins else {
                result.failed_files += 1;
                failed_tools.insert(*tool);
                log::warn!(
                    "An active reader for '{}' is configured but no plugin manager is available; \
                     skipping its transcripts instead of falling back to native reads",
                    tool.as_str()
                );
                continue;
            };
            let mut roots = reader_root_specs(sources, *tool);
            if is_qoder_cli(*tool) {
                // The label catalog and the transcript share one worker when the
                // same reader owns both targets, so the job starts one sidecar.
                let label_binding = active_reader_for(&active_readers, *tool, "dynamic_model_labels");
                if label_binding.is_some_and(|labels| {
                    labels.plugin_id == binding.plugin_id && labels.reader_id == binding.reader_id
                }) {
                    if let Some(path) = qoder_dynamic_labels_file(sources, *tool) {
                        roots.push(ReaderRootSpec {
                            root_id: DYNAMIC_MODEL_LABELS_ROOT.to_string(),
                            path,
                            mode: ReaderRootMode::File,
                        });
                    }
                }
            }
            match manager.readers().open_plugin_session_blocking(
                &binding.plugin_id,
                &binding.reader_id,
                &roots,
            ) {
                Ok(session) => {
                    reader_sessions.insert(*tool, session);
                }
                Err(error) => {
                    result.failed_files += 1;
                    failed_tools.insert(*tool);
                    log::warn!(
                        "Reader plugin '{}' could not open {} transcripts ({}); no native fallback: {}",
                        binding.plugin_id,
                        tool.as_str(),
                        binding.reader_id,
                        error
                    );
                }
            }
        }
        let mut qoder_labels = LazyQoderLabels::new(sources, &active_readers, plugins);

        // ---- file enumeration --------------------------------------------------
        let mut files = Vec::<(GatewayUsageTool, SessionFile)>::new();
        for tool in &reader_tools {
            if failed_tools.contains(tool) {
                continue;
            }
            let roots = reader_root_specs(sources, *tool);
            let discovered = match reader_sessions.get_mut(tool) {
                Some(session) => discover_through_reader(*tool, &roots, session),
                None => discover_native_files(*tool, &roots),
            };
            match discovered {
                Ok(found) => files.extend(
                    found
                        .into_iter()
                        .map(|file| (*tool, SessionFile::Discovered(file))),
                ),
                // A root that does not exist yet is an empty source, matching the
                // native reader's rule. Anything else fails the tool: the old
                // walk silently dropped `EPERM` entries.
                Err(error) if error.code() == "not_found" => {}
                Err(error) => {
                    result.failed_files += 1;
                    failed_tools.insert(*tool);
                    log::warn!(
                        "Could not discover {} session files: {error}",
                        tool.as_str()
                    );
                }
            }
        }
        // Tools with a dedicated sync adapter keep their legacy walk. Qoder IDE's
        // and MiMoCode's databases are read only by their SQLite sync adapters
        // below; `session_files` still reports those databases so cost
        // reconciliation can price them, but handing them to the transcript loop
        // parses binary as JSON and counts a failed file on every sync. ZCode keeps
        // going through `parse_file`, which has its own database branch.
        for (cli_key, root) in sources {
            if reader_tools.contains(cli_key)
                || matches!(
                    *cli_key,
                    GatewayUsageTool::QoderIde
                        | GatewayUsageTool::QoderIdeCn
                        | GatewayUsageTool::Mimocode
                )
            {
                continue;
            }
            files.extend(
                session_files(*cli_key, root)
                    .into_iter()
                    .map(|path| (*cli_key, SessionFile::Path(path))),
            );
        }
        files.sort_by(|left, right| left.1.path().file_name().cmp(&right.1.path().file_name()));
        files.dedup_by(|left, right| left.0 == right.0 && left.1.path() == right.1.path());
        // A Codex child names its parent by *thread* id, but a paginated thread's
        // rollover file is named `...-<thread>_<page>` and several files can carry
        // one thread id. Index every spelling of every rollout — thread id and
        // rollout id — so a child resolves whichever one its metadata recorded, and
        // keep them grouped so the parent's whole lineage can be read, not just the
        // one file that happens to sort last.
        let mut codex_files = HashMap::<String, Vec<PathBuf>>::new();
        for (_, file) in files
            .iter()
            .filter(|(cli_key, _)| *cli_key == GatewayUsageTool::Codex)
        {
            let path = file.path();
            let mut keys = vec![source_identity(GatewayUsageTool::Codex, path)];
            if let Some(name) =
                crate::coding::session_manager::codex_rollout::parse_rollout_path(path)
            {
                for key in [name.thread_id, name.rollout_id] {
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
            }
            for key in keys {
                let paths = codex_files.entry(key).or_default();
                if !paths.contains(&path.to_path_buf()) {
                    paths.push(path.to_path_buf());
                }
            }
        }
        let mut retired_records = Vec::new();
        // Only a rebuild reports through the rebuild progress panel. The 60-second
        // sync shares this function; while a freshly claimed rebuild still waits on
        // the sync mutex, an in-flight periodic sync would otherwise write its own
        // scan phase and counters into the new task's panel.
        macro_rules! report_progress {
            ($update:expr) => {
                if reports_rebuild_progress {
                    update_rebuild_progress($update);
                }
            };
        }
        report_progress!(|progress| {
            progress.phase = SessionRebuildPhase::ImportingFiles;
            progress.total_files = files.len() as u64;
        });
        // Transcript candidates already enumerated by the main loop are handed
        // to cost reconciliation so it never walks the same tree again. The
        // database-rooted tools resolve their stores through their own adapter
        // arms instead.
        let mut pre_discovered_by_tool =
            HashMap::<GatewayUsageTool, Vec<cost_reconciliation::PreDiscoveredFile>>::new();
        for (tool, _) in sources {
            if !matches!(
                tool,
                GatewayUsageTool::QoderIde
                    | GatewayUsageTool::QoderIdeCn
                    | GatewayUsageTool::Devin
                    | GatewayUsageTool::Minimax
                    | GatewayUsageTool::Mimocode
            ) {
                pre_discovered_by_tool.entry(*tool).or_default();
            }
        }
        for (cli_key, file) in files {
            result.scanned_files += 1;
            let path = file.path().to_path_buf();
            let source_id = format!("{}:{}", cli_key.as_str(), source_identity(cli_key, &path));
            // Unchanged-file detection uses the discovery stamp so a reader
            // session is never opened just to learn that nothing changed. Legacy
            // files are stat'ed here once and the same values feed the cost
            // reconciliation inventory below.
            let stat = match &file {
                SessionFile::Discovered(discovered) => {
                    Ok((discovered.modified_nanos, discovered.size))
                }
                SessionFile::Path(path) => fs::metadata(path)
                    .map(|metadata| (modified_nanos(&metadata), metadata.len()))
                    .map_err(|error| error.to_string()),
            };
            if let Ok((stamp, size)) = stat.as_ref().copied() {
                if let Some(entries) = pre_discovered_by_tool.get_mut(&cli_key) {
                    let reader_ref = match (&file, reader_sessions.contains_key(&cli_key)) {
                        (SessionFile::Discovered(discovered), true) => {
                            Some((discovered.root_id.clone(), discovered.rel_path.clone()))
                        }
                        _ => None,
                    };
                    entries.push(cost_reconciliation::PreDiscoveredFile {
                        logical_path: path.clone(),
                        size,
                        modified_nanos: stamp,
                        is_reader: reader_ref.is_some(),
                        reader_ref,
                    });
                }
            }
            let processed =
                (|| -> Result<Option<(SourceState, GatewaySessionUsageImportResult)>, String> {
                    let (stamp, discovered_size) = stat.clone().map_err(|error| error)?;
                    let parser_revision = parsers::revision(cli_key);
                    let meta = ledger.meta(&source_id).cloned().unwrap_or_default();
                    if meta.parser_revision == parser_revision
                        && meta.modified_nanos == stamp
                        && meta.size == discovered_size
                        && !meta.pending
                    {
                        return Ok(None);
                    }
                    let mut old_state = ledger.load_one(&source_id)?;
                    // A rebuild preserved this source's matched-proxy ids under an
                    // `archived-match:` marker (the ledger rows themselves were
                    // cleared). Fold them back in so `persist_records` treats them
                    // as the record's previous match — the archived proxy's
                    // contribution stays excluded instead of being imported as a
                    // second session row.
                    if ledger.has_source(&format!("archived-match:{source_id}")) {
                        let marker = ledger.load_one(&format!("archived-match:{source_id}"))?;
                        for (record_id, record) in &marker.records {
                            old_state
                                .records
                                .entry(record_id.clone())
                                .or_insert_with(|| record.clone());
                        }
                    }
                    let fallback = (stamp / 1_000_000_000) as i64;
                    if is_qoder_cli(cli_key) {
                        qoder_contexts.ensure_loaded(cli_key);
                        qoder_labels.ensure_loaded(cli_key, reader_sessions.get_mut(&cli_key));
                    }
                    let dynamic_labels = qoder_labels.get(cli_key);
                    let qoder_context = qoder_contexts.get(cli_key);
                    // An active plugin reader owns the bytes; its open-time fstat
                    // is the ledger stamp. An unclaimed file (native discovery or a
                    // legacy adapter) still parses directly from disk.
                    let (ledger_size, ledger_stamp, mut parsed) =
                        match (&file, reader_sessions.get_mut(&cli_key)) {
                            (SessionFile::Discovered(discovered), Some(session)) => {
                                let stream = session
                                    .open_read(&discovered.root_id, &discovered.rel_path)
                                    .map_err(|error| {
                                        format!(
                                            "reader could not open {}:{}: {error}",
                                            discovered.root_id, discovered.rel_path
                                        )
                                    })?;
                                let meta = stream.meta();
                                let (ledger_size, ledger_stamp) =
                                    (meta.size, meta.modified_nanos);
                                let parsed = parsers::parse_file_from_reader_with_qoder_context(
                                    cli_key,
                                    &path,
                                    stream.into_buf_read(),
                                    dynamic_labels,
                                    qoder_context,
                                    fallback,
                                )?;
                                (ledger_size, ledger_stamp, parsed)
                            }
                            _ => {
                                let parsed = parsers::parse_file_with_qoder_context(
                                    cli_key,
                                    &path,
                                    dynamic_labels,
                                    qoder_context,
                                    fallback,
                                )?;
                                (discovered_size, stamp, parsed)
                            }
                        };
                    if is_qoder_cli(cli_key) {
                        let ownership = qoder_session_ownership.entry(cli_key).or_default();
                        let known = qoder_known_requests.entry(cli_key).or_default();
                        for record in &parsed.records {
                            if let Some(raw_rid) = extract_provider_request_id(&record.request_id) {
                                known.insert(raw_rid.to_string());
                            }
                            if !record.session_id.is_empty() {
                                let owner = ownership.entry(record.session_id.clone()).or_insert_with(
                                    || qoder_fork_logs::SessionOwnership {
                                        tool: record.cli_key,
                                        project_path: None,
                                        model: None,
                                    },
                                );
                                if owner
                                    .project_path
                                    .as_deref()
                                    .is_none_or(|path| path.trim().is_empty())
                                {
                                    owner.project_path = record
                                        .project_path
                                        .clone()
                                        .filter(|path| !path.trim().is_empty());
                                }
                                if let Some(model) = qoder_usable_model(&record.model) {
                                    owner.model = Some(model.to_string());
                                }
                            }
                        }
                    }
                    retired_records.append(&mut parsed.retired_records);
                    if let Some(parent_id) = &parsed.parent_thread_id {
                        let parent = match codex_files.get(parent_id) {
                            Some(parent_paths) => {
                                read_codex_parent_snapshots(parent_paths, fallback)?
                            }
                            None => {
                                let parent_source = format!("codex:{parent_id}");
                                if ledger.has_source(&parent_source) {
                                    ledger.load_one(&parent_source)?.codex_snapshots
                                } else {
                                    return Err(format!(
                                        "Parent Codex rollout {parent_id} is unavailable; deferred child usage"
                                    ));
                                }
                            }
                        };
                        parsers::exclude_codex_replay(&mut parsed, &parent);
                    }
                    let mut next_state = SourceState {
                        cost_reconciliation_fingerprint: old_state
                            .cost_reconciliation_fingerprint
                            .clone(),
                        cost_reconciliation_sources: old_state.cost_reconciliation_sources.clone(),
                        cumulative_usage: old_state.cumulative_usage.clone(),
                        parser_revision,
                        modified_nanos: ledger_stamp,
                        size: ledger_size,
                        pending: parsed.pending,
                        records: old_state.records.clone(),
                        codex_snapshots: parsed.snapshots,
                        ..Default::default()
                    };
                    let needs_adopt = parsed.records.iter().any(|record| {
                        record.cli_key == GatewayUsageTool::Dsh
                            || !next_state.records.contains_key(&record.request_id)
                    });
                    if needs_adopt {
                        ledger.load_prefix(&format!("{}:", cli_key.as_str()))?;
                        adopt_known_records(
                            &mut next_state,
                            &mut parsed.records,
                            ledger.loaded_states(),
                        );
                    }
                    persist_records(
                        db,
                        &source_id,
                        next_state,
                        parsed.records,
                        &mut ledger,
                        now,
                    )
                    .map(Some)
                })();
            match processed {
                Ok(Some((_state, changes))) => {
                    source_failures().clear(&source_id);
                    result.merge(changes);
                }
                Ok(None) => {}
                Err(error) => {
                    result.failed_files += 1;
                    failed_tools.insert(cli_key);
                    let message =
                        format!("Skipping local session usage {}: {error}", path.display());
                    if source_failures().should_log(&source_id, &message) {
                        log::warn!("{message}");
                    }
                }
            }
            report_progress!(|progress| {
                progress.processed_files = progress.processed_files.saturating_add(1);
                progress.inserted_records = result.inserted_records;
                progress.updated_records = result.updated_records;
                progress.skipped_records = result.skipped_records;
                progress.failed_files = result.failed_files;
            });
        }
        // Grok Build 2.0 stores per-turn usage in `agent-host{,-daemon}/sessions/
        // <id>/usage.json`; the generic transcript walk only sees the legacy
        // updates/unified logs, so its dedicated adapter runs after them (unified
        // records already in the ledger let the adapter skip covered sessions).
        let grok_roots = sources
            .iter()
            .filter(|(cli_key, _)| *cli_key == GatewayUsageTool::Grok)
            .map(|(_, root)| root.clone())
            .collect::<Vec<_>>();
        if !grok_roots.is_empty() {
            match grok::sync_host_usage_files(db, &grok_roots, &mut ledger, now) {
                Ok(changes) => result.merge(changes),
                Err(error) => {
                    result.failed_files += 1;
                    failed_tools.insert(GatewayUsageTool::Grok);
                    log::warn!("Grok Build 2.0 session usage sync failed: {error}");
                }
            }
        }
        // The pricing table is read at most once per pass and shared by the
        // Hermes gate and every tool's cost reconciliation.
        let mut shared_prices: Option<(Vec<[String; 5]>, [u8; 32])> = None;
        if sources
            .iter()
            .any(|(cli_key, _)| *cli_key == GatewayUsageTool::Hermes)
        {
            shared_prices = load_shared_model_prices(db);
        }
        let hermes_prices_hash = shared_prices.as_ref().map(|(_, hash)| *hash);
        for (cli_key, root) in sources {
            if *cli_key == GatewayUsageTool::OpenClaw {
                match open_claw::sync_databases(db, root, &mut ledger, now) {
                    Ok(changes) => result.merge(changes),
                    Err(error) => {
                        result.failed_files += 1;
                        failed_tools.insert(*cli_key);
                        log::warn!("OpenClaw session usage sync failed: {error}");
                    }
                }
            }
            if *cli_key == GatewayUsageTool::Hermes {
                // Hermes keeps one database per profile beside the root one; a
                // profile run is invisible if only `state.db` is opened.
                for (path, source_prefix) in hermes::database_paths(root) {
                    match hermes::sync_database(
                        db,
                        &path,
                        &source_prefix,
                        &mut ledger,
                        hermes_prices_hash,
                        now,
                    ) {
                        Ok(changes) => result.merge(changes),
                        Err(error) => {
                            result.failed_files += 1;
                            failed_tools.insert(*cli_key);
                            log::warn!(
                                "Hermes session usage sync failed for {}: {error}",
                                path.display()
                            );
                        }
                    }
                }
            }
            if *cli_key == GatewayUsageTool::Qwencode {
                // The per-request files and the session rollup must be merged
                // before import: the rollup only contributes what the request
                // files do not cover, which a per-file walk cannot see.
                match qwencode::sync_root(db, root, &mut ledger, now) {
                    Ok(changes) => result.merge(changes),
                    Err(error) => {
                        result.failed_files += 1;
                        failed_tools.insert(*cli_key);
                        log::warn!("Qwen Code session usage sync failed: {error}");
                    }
                }
            }
            if *cli_key == GatewayUsageTool::Antigravity && !antigravity_synced {
                // Every Antigravity profile is read in one call so the same
                // conversation UUID in several profiles is imported once.
                antigravity_synced = true;
                match antigravity::sync_databases(db, &antigravity_roots, &mut ledger, now) {
                    Ok(changes) => result.merge(changes),
                    Err(error) => {
                        result.failed_files += 1;
                        failed_tools.insert(*cli_key);
                        log::warn!("Antigravity session usage sync failed: {error}");
                    }
                }
            }
            if matches!(
                *cli_key,
                GatewayUsageTool::OpenCode
                    | GatewayUsageTool::Mimocode
                    | GatewayUsageTool::Devin
                    | GatewayUsageTool::Minimax
                    | GatewayUsageTool::QoderIde
                    | GatewayUsageTool::QoderIdeCn
            ) {
                // These tools keep usage in SQLite rather than in a transcript
                // tree; the root resolver points at the database file itself.
                let (sync, label) = match *cli_key {
                    // OpenCode's root is its data directory; MiMoCode's is the
                    // database file itself.
                    GatewayUsageTool::OpenCode => (
                        open_code::sync_database(
                            db,
                            *cli_key,
                            &root.join("opencode.db"),
                            &mut ledger,
                            now,
                        ),
                        "OpenCode",
                    ),
                    GatewayUsageTool::Mimocode => (
                        open_code::sync_database(db, *cli_key, root, &mut ledger, now),
                        "MiMoCode",
                    ),
                    GatewayUsageTool::Devin => (
                        devin::sync_database(db, root, &mut ledger, now),
                        "Devin",
                    ),
                    GatewayUsageTool::QoderIde | GatewayUsageTool::QoderIdeCn => (
                        qoder_ide::sync_database(db, *cli_key, root, &mut ledger, now),
                        if *cli_key == GatewayUsageTool::QoderIde {
                            "Qoder"
                        } else {
                            "Qoder CN"
                        },
                    ),
                    _ => (
                        minimax::sync_database(db, root, &mut ledger, now),
                        "MiniMax",
                    ),
                };
                match sync {
                    Ok(changes) => result.merge(changes),
                    Err(error) => {
                        result.failed_files += 1;
                        failed_tools.insert(*cli_key);
                        log::warn!("{label} session usage sync failed: {error}");
                    }
                }
            }
        }
        // Sync Qoder background fork usage (`<config_dir>/logs/runs/*/qodercli.log`)
        // after transcripts and legacy IDE databases so cross-source dedupe and
        // session ownership attribution see every session. The fork collector
        // checks its run watermarks before loading the existing index, labels or
        // desktop context, so an idle pass does no work here.
        let mut synced_qoder_fork_tools = HashSet::new();
        for (cli_key, _) in sources {
            if !is_qoder_cli(*cli_key)
                || failed_tools.contains(cli_key)
                || !synced_qoder_fork_tools.insert(*cli_key)
            {
                continue;
            }
            let Some(config_dir) = qoder_fork_config_dir_for_sources(sources, *cli_key) else {
                continue;
            };
            let ownership = qoder_session_ownership.entry(*cli_key).or_default();
            let known = qoder_known_requests.entry(*cli_key).or_default();
            let load_index = |ownership: &mut qoder_fork_logs::SessionOwnershipMap,
                              known: &mut HashSet<String>| {
                load_existing_qoder_index(db, *cli_key, ownership, known)
            };
            match qoder_fork_logs::sync_runs(
                db,
                *cli_key,
                &config_dir,
                &mut ledger,
                ownership,
                known,
                now,
                load_index,
                &mut qoder_labels,
                reader_sessions.get_mut(cli_key),
                &mut qoder_contexts,
            ) {
                Ok(changes) => result.merge(changes),
                Err(error) => {
                    result.failed_files += 1;
                    log::warn!(
                        "Qoder fork run log sync failed for {}: {error}",
                        cli_key.as_str()
                    );
                }
            }
        }
        // Plugin CLI agents (`magpie.agent` + `sessions.usage`) are independent of
        // the transcript roots above: their own `collectSessionUsage` walks the
        // declared roots inside the read-only sandbox and feeds the same ledger.
        // One failing plugin degrades to `failed_files` and never interrupts the
        // built-in tools or the other plugins.
        //
        // The normal 60-second/manual import passes `false`: its plugin half runs
        // in a separate phase that does not hold the writer lock. A rebuild keeps
        // `true` so the whole destructive pass stays inside one critical section.
        if include_plugin_agents {
            let agent_targets =
                match plugin_agent::resolve_target_agents(plugins, explicit_agents, cli_keys) {
                    Ok(agents) => agents,
                    Err(error) => {
                        log::warn!("Failed to resolve plugin agent session usage targets: {error}");
                        Vec::new()
                    }
                };
            plugin_agent::sync_agent_usage(
                db,
                plugins,
                &agent_targets,
                &mut ledger,
                now,
                reports_rebuild_progress,
                &mut result,
            );
        }
        report_progress!(|progress| progress.phase = SessionRebuildPhase::ReconcileLateRows);
        result.updated_records += reconcile_late_proxy_rows_lazy(db, &mut ledger)?;
        report_progress!(|progress| progress.phase = SessionRebuildPhase::RetireDesktopRecords);
        result.updated_records +=
            reconciliation::retire_desktop_records(db, &mut ledger, retired_records)?;
        // A tool that failed earlier in this pass may have committed partial
        // state; drop its gate so the next sync redoes the full check instead of
        // trusting the previous pass's signature.
        for tool in GatewayUsageTool::all()
            .into_iter()
            .filter(|tool| cost_reconciliation::supports(*tool) && failed_tools.contains(tool))
        {
            clear_cost_reconciliation_gate(db.instance_id(), tool.as_str());
        }
        let cost_tools = GatewayUsageTool::all()
            .into_iter()
            .filter(|tool| {
                cost_reconciliation::supports(*tool)
                    && !failed_tools.contains(tool)
                    && ledger.has_any_records_for_prefix(
                        &format!("{}:", tool.as_str()),
                        &format!("cost-reconciliation:{}", tool.as_str()),
                    )
            })
            .collect::<Vec<_>>();
        if !cost_tools.is_empty() && shared_prices.is_none() {
            shared_prices = load_shared_model_prices(db);
        }
        let shared_prices_ref = shared_prices
            .as_ref()
            .map(|(prices, hash)| (prices.as_slice(), *hash));
        for cli_key in cost_tools {
            report_progress!(|progress| progress.phase = SessionRebuildPhase::ReconcileCosts);
            // A tool routed to a plugin reader keeps that reader for the pricing
            // pass; it must never fall back to host-process disk reads.
            let pre_discovered = pre_discovered_by_tool.get(&cli_key).map(Vec::as_slice);
            let active_reader_binding = active_reader_for(&active_readers, cli_key, "transcript")
                .map(|binding| (binding.plugin_id.as_str(), binding.reader_id.as_str()));
            match cost_reconciliation::reconcile_session_costs_with_reader(
                db,
                cli_key,
                sources,
                &mut ledger,
                reader_sessions.get_mut(&cli_key),
                active_reader_binding,
                pre_discovered,
                shared_prices_ref,
                &mut qoder_labels,
                &mut qoder_contexts,
            ) {
                Ok(updated) => result.updated_records += updated,
                Err(error) => {
                    clear_cost_reconciliation_gate(db.instance_id(), cli_key.as_str());
                    result.failed_files += 1;
                    log::warn!(
                        "{} session cost reconciliation will retry: {error}",
                        cli_key.as_str()
                    );
                }
            }
        }
        report_progress!(|progress| progress.phase = SessionRebuildPhase::RollupAndPrune);
        // Backfills can add old rows after the proxy writer's pruning throttle has
        // run. Archive them now, even when the gateway itself has never started.
        let maintenance = super::settings::load_settings_from_sqlite_state(db).and_then(|settings| {
            db.with_conn(|conn| {
                super::usage_stats::rollup_and_prune(conn, i64::from(settings.log_retention_days))
            })
        });
        if let Err(error) = maintenance {
            // Imported usage and its ledger have committed. Keep the successful
            // result/event even when retention maintenance must retry later.
            log::warn!("Local usage saved, but history maintenance failed: {error}");
        }
        // Close the job's reader workers explicitly; a failed shutdown only means
        // the child had to be killed.
        for (_, mut session) in reader_sessions {
            if let Err(error) = session.shutdown() {
                log::warn!("Reader plugin shutdown failed: {error}");
            }
        }
        Ok(result)
    })();
    // A failed pass leaves the cache empty so the next pass rebuilds the
    // authoritative index from SQLite instead of caching a partially updated
    // ledger.
    if outcome.is_ok() {
        ledger.finish();
    }
    outcome
}

fn adopt_known_records(
    state: &mut SourceState,
    records: &mut [SessionUsageRecord],
    states: &HashMap<String, SourceState>,
) {
    let mut claimed_aliases = HashSet::new();
    for record in records {
        if record.cli_key == GatewayUsageTool::Dsh {
            let fingerprint = record.fingerprint();
            let legacy_fingerprint = record.legacy_fingerprint();
            record.legacy_request_ids.retain(|id| {
                if claimed_aliases.contains(id)
                    || states
                        .values()
                        .any(|source| source.records.get(id).is_some_and(|record| record.retired))
                {
                    return false;
                }
                if let Some(previous) = states
                    .values()
                    .filter_map(|source| source.records.get(id))
                    .find(|previous| {
                        (previous.fingerprint == fingerprint
                            || previous.fingerprint == legacy_fingerprint)
                            && (previous.envelope_id.is_none()
                                || record.usage.envelope_id.is_none()
                                || previous.envelope_id == record.usage.envelope_id)
                    })
                {
                    state
                        .records
                        .entry(id.clone())
                        .or_insert_with(|| previous.clone());
                    claimed_aliases.insert(id.clone());
                    true
                } else {
                    false
                }
            });
        }
        if !state.records.contains_key(&record.request_id) {
            let canonical = states
                .values()
                .find_map(|source| source.records.get(&record.request_id));
            if let Some(previous) = canonical {
                state
                    .records
                    .insert(record.request_id.clone(), previous.clone());
            }
        }
    }
}

fn persist_records(
    db: &SqliteDbState,
    source_id: &str,
    mut state: SourceState,
    records: Vec<SessionUsageRecord>,
    ledger: &mut LazyLedger,
    now: i64,
) -> Result<(SourceState, GatewaySessionUsageImportResult), String> {
    let mut changes = GatewaySessionUsageImportResult::default();
    let source_default_app_type = source_id.split(':').next().unwrap_or("");
    let (claims, released_claims) = {
        let claimed_proxies = ledger.claimed_proxies();
        let mut claims = HashMap::new();
        let mut released_claims = HashSet::new();
        db.with_conn_mut(|conn| {
        let transaction = conn.transaction().map_err(|error| error.to_string())?;
        for record in records {
            changes.parsed_records += 1;
            let fingerprint = record.fingerprint();
            let canonical_previous = state.records.get(&record.request_id).cloned();
            let adopted_alias = (canonical_previous.is_none() && record.cli_key == GatewayUsageTool::Dsh)
                .then(|| record.legacy_request_ids.iter().find(|id| state.records.get(*id).is_some_and(|record| !record.retired)).cloned()).flatten();
            let previous = canonical_previous.clone().or_else(|| adopted_alias.as_ref().and_then(|id| state.records.get(id).cloned()));
            if previous.as_ref().is_some_and(|previous| previous.retired) {
                changes.skipped_records += 1;
                continue;
            }
            if record.created_at > now - SESSION_SETTLE_SECONDS {
                state.pending = true;
                continue;
            }
            for legacy_id in &record.legacy_request_ids {
                if legacy_id == &record.request_id {
                    continue;
                }
                // Several old path/line identities can describe one response.
                // Adopt one row, then remove its redundant snapshots atomically.
                // A known ledger entry may already be archived; never resurrect it.
                if canonical_previous.is_none() {
                    changes.updated_records += transaction.execute(
                        "UPDATE proxy_request_logs SET request_id = ?1
                         WHERE request_id = ?2 AND data_source = 'session' AND app_type = ?3
                           AND NOT EXISTS (SELECT 1 FROM proxy_request_logs WHERE request_id = ?1)",
                        params![record.request_id, legacy_id, record.app_type()],
                    ).map_err(|error| error.to_string())? as u64;
                }
                changes.updated_records += transaction.execute(
                    "DELETE FROM proxy_request_logs
                     WHERE request_id = ?1 AND data_source = 'session' AND app_type = ?2",
                    params![legacy_id, record.app_type()],
                ).map_err(|error| error.to_string())? as u64;
            }
            let previous_app_type = previous
                .as_ref()
                .and_then(|item| item.app_type.as_deref())
                .unwrap_or(source_default_app_type);
            if previous.as_ref().is_some_and(|previous| {
                previous.fingerprint == fingerprint
                    && previous.envelope_id == record.usage.envelope_id
                    && previous_app_type == record.app_type()
            }) {
                state.records.insert(record.request_id.clone(), previous.unwrap());
                if let Some(id) = adopted_alias { state.records.get_mut(&id).unwrap().retired = true; }
                changes.skipped_records += 1;
                continue;
            }
            let existing_source: Option<String> = transaction.query_row(
                "SELECT COALESCE(data_source, 'proxy') FROM proxy_request_logs WHERE request_id = ?1",
                [&record.request_id], |row| row.get(0),
            ).optional().map_err(|error| error.to_string())?;
            let previous_proxy_id = previous.as_ref().and_then(|item| item.matched_proxy_id.as_ref());
            let mut rejected_previous_match = false;
            let retained_proxy_id = if let Some(proxy_id) = previous_proxy_id {
                if !super::usage_stats::request_exists(&transaction, proxy_id)? {
                    // The proxy may already be archived. Its saved match still
                    // prevents importing the same paid invocation a second time.
                    Some(proxy_id.clone())
                } else {
                    let matched = find_matching_proxy(&transaction, &record, Some(proxy_id))?;
                    if matched.is_none() {
                        rejected_previous_match = true;
                        if claimed_proxies.get(proxy_id) == Some(&record.request_id) {
                            released_claims.insert(proxy_id.clone());
                        }
                    }
                    matched
                }
            } else { None };
            let matched_proxy_id = match retained_proxy_id {
                Some(proxy_id) => Some(proxy_id),
                None => find_matching_proxy(&transaction, &record, None)?,
            }.filter(|proxy_id| {
                claims.get(proxy_id).or_else(|| claimed_proxies.get(proxy_id)
                    .filter(|_| !released_claims.contains(proxy_id)))
                    .is_none_or(|owner| owner == &record.request_id)
            });
            if existing_source.as_deref() == Some("proxy") || matched_proxy_id.is_some() {
                if existing_source.as_deref() == Some("session") {
                    transaction.execute(
                        "DELETE FROM proxy_request_logs WHERE request_id = ?1 AND data_source = 'session'",
                        [&record.request_id],
                    ).map_err(|error| error.to_string())?;
                    changes.updated_records += 1;
                }
                changes.skipped_records += 1;
            } else if previous.is_some() && existing_source.is_none() && !rejected_previous_match {
                // A processed row was pruned into a rollup (or explicitly
                // removed). Re-reading its transcript must not insert it again,
                // except when historical reclassification moved its `app_type`
                // (e.g. Qoder App rows originally filed under `qodercli`): move
                // the archived contribution between daily rollup buckets.
                if previous_app_type != record.app_type()
                    && migrate_archived_rollup_app_type(
                        &transaction,
                        previous_app_type,
                        record.app_type(),
                        &record,
                        previous
                            .as_ref()
                            .and_then(|item| item.recorded_cost.as_ref())
                            .map(|cost| cost.total_usd.as_str()),
                    )?
                {
                    changes.updated_records += 1;
                } else {
                    changes.skipped_records += 1;
                }
            } else {
                write_record(&transaction, &record)?;
                if existing_source.is_some() { changes.updated_records += 1; }
                else { changes.inserted_records += 1; }
            }
            if let Some(proxy_id) = &matched_proxy_id {
                claims.insert(proxy_id.clone(), record.request_id.clone());
            }
            let accounting = if record.cli_key == GatewayUsageTool::ClaudeDesktop {
                reconciliation::read_contribution(&transaction, &record.request_id)?
                    .or_else(|| previous.as_ref().and_then(|item| item.accounting.clone()))
            } else { None };
            let recorded_cost = if cost_reconciliation::supports(record.cli_key) {
                cost_reconciliation::read_recorded_cost(&transaction, &record.request_id)?
                    .or_else(|| previous.as_ref().and_then(|item| item.recorded_cost.clone()))
            } else { None };
            let cost_repair = previous.as_ref().and_then(|item| item.cost_repair.clone());
            let stored_app_type = (record.app_type() != source_default_app_type)
                .then(|| record.app_type().to_string());
            state.records.insert(record.request_id.clone(), ImportedRecord {
                fingerprint, envelope_id: record.usage.envelope_id.clone(), matched_proxy_id,
                accounting, recorded_cost, cost_repair, retired: false, app_type: stored_app_type,
            });
            if let Some(id) = adopted_alias { state.records.get_mut(&id).unwrap().retired = true; }
        }
        // The ledger and usage rows must commit together, including no-op rows
        // that are already represented by a gateway log.
        save_state_unchecked(&transaction, source_id, &state)?;
        transaction.commit().map_err(|error| error.to_string())?;
        Ok((claims, released_claims))
    })?};
    {
        let claimed_proxies = ledger.claimed_proxies_mut();
        for proxy_id in released_claims {
            claimed_proxies.remove(&proxy_id);
        }
        claimed_proxies.extend(claims);
    }
    ledger.record_committed(source_id, state.clone());
    Ok((state, changes))
}

/// Which rule matched a native session row to a proxy row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyMatchKind {
    /// The bare `SESSION:<envelope>` request id.
    EnvelopeExact,
    /// `SESSION:<app_type>:<provider>:<envelope>` via the v30 expression index.
    EnvelopeScoped,
    /// Equal model, four token buckets and execution window.
    Heuristic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProxyMatch {
    proxy_id: String,
    kind: ProxyMatchKind,
}

/// Why a session row cannot participate in heuristic matching at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnusableSessionRow {
    NonRequestGranularity,
    UnknownModel,
    ZeroTokens,
}

impl UnusableSessionRow {
    fn reason(self) -> &'static str {
        match self {
            Self::NonRequestGranularity => "non_request_granularity",
            Self::UnknownModel => "unknown_model",
            Self::ZeroTokens => "zero_tokens",
        }
    }
}

/// Full outcome of [`match_proxy`]. `find_matching_proxy` only consumes
/// [`ProxyMatchOutcome::Matched`]; the dedupe diagnostic reports the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProxyMatchOutcome {
    Matched(ProxyMatch),
    /// The row is insufficient for the heuristic (and no envelope matched).
    Unusable(UnusableSessionRow),
    /// Two or more heuristic candidates (the matcher refuses to guess).
    HeuristicAmbiguous,
    HeuristicMiss,
}

fn find_matching_proxy(
    conn: &Connection,
    record: &SessionUsageRecord,
    only_proxy_id: Option<&str>,
) -> Result<Option<String>, String> {
    Ok(match match_proxy(conn, record, only_proxy_id)? {
        ProxyMatchOutcome::Matched(found) => Some(found.proxy_id),
        _ => None,
    })
}

fn match_proxy(
    conn: &Connection,
    record: &SessionUsageRecord,
    only_proxy_id: Option<&str>,
) -> Result<ProxyMatchOutcome, String> {
    // Plugin agents file rows under an exact dynamic app_type (`agent:<id>` or
    // a shared `usageGroup`); that is the only spelling their proxy rows can
    // use, so the override replaces the built-in spelling table entirely.
    let app_types: Vec<&str> = match record.app_type_override.as_deref() {
        Some(app_type) => vec![app_type],
        None => crate::coding::proxy_gateway::usage_stats::app_type_filter_values(record.cli_key),
    };
    if let Some(envelope_id) = &record.usage.envelope_id {
        // 裸 ID 与带作用域的 ID 分别做精确索引查询，避免每次未命中时持有共享连接锁
        // 扫描该 CLI 的全部原生和代理历史。
        //
        // Claude writes the bare form; every other CLI scopes the id by app
        // and provider (`stable_usage_request_id`). Both forms are tried so
        // ids written by older versions still match.
        let bare = format!("SESSION:{envelope_id}");
        let placeholders = sql_placeholders(2, app_types.len());
        let sql = format!(
            "SELECT request_id FROM proxy_request_logs
             WHERE request_id = ?1
               AND COALESCE(data_source, 'proxy') = 'proxy'
               AND app_type IN ({placeholders}) AND request_kind = 'request'
               AND (?{} IS NULL OR request_id = ?{})
             LIMIT 1",
            app_types.len() + 2,
            app_types.len() + 2,
        );
        let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(bare)];
        for app_type in &app_types {
            params_vec.push(Box::new((*app_type).to_string()));
        }
        let mut param_refs: Vec<&dyn rusqlite::ToSql> =
            params_vec.iter().map(|value| value.as_ref()).collect();
        let only_proxy_slot: Box<dyn rusqlite::ToSql> = Box::new(only_proxy_id);
        param_refs.push(only_proxy_slot.as_ref() as &dyn rusqlite::ToSql);
        let exact = conn
            .prepare_cached(&sql)
            .map_err(|error| error.to_string())?
            .query_row(param_refs.as_slice(), |row| row.get::<_, String>(0))
            .optional()
            .map_err(|error| error.to_string())?;
        if let Some(proxy_id) = exact {
            return Ok(ProxyMatchOutcome::Matched(ProxyMatch {
                proxy_id,
                kind: ProxyMatchKind::EnvelopeExact,
            }));
        }
        // The scoped lookup builds the id from `app_type`, so it has to try
        // each spelling rather than compare against one.
        for app_type in &app_types {
            let scoped = conn
                .prepare_cached(SCOPED_PROXY_ENVELOPE_LOOKUP)
                .map_err(|error| error.to_string())?
                .query_row(params![app_type, envelope_id, only_proxy_id], |row| {
                    row.get::<_, String>(0)
                })
                .optional()
                .map_err(|error| error.to_string())?;
            if let Some(proxy_id) = scoped {
                return Ok(ProxyMatchOutcome::Matched(ProxyMatch {
                    proxy_id,
                    kind: ProxyMatchKind::EnvelopeScoped,
                }));
            }
        }
    }
    // Zero counters cannot identify an invocation. A known native envelope
    // must never match a different known proxy envelope just by equal usage.
    if record.metadata.granularity != SessionUsageGranularity::Request {
        return Ok(ProxyMatchOutcome::Unusable(
            UnusableSessionRow::NonRequestGranularity,
        ));
    }
    if record.model == "unknown" {
        return Ok(ProxyMatchOutcome::Unusable(
            UnusableSessionRow::UnknownModel,
        ));
    }
    if record.usage.total_tokens().is_none() {
        return Ok(ProxyMatchOutcome::Unusable(UnusableSessionRow::ZeroTokens));
    }
    // `app_type IN (...)` rather than `= ?1`: see the spelling note above.
    // Also match multi-segment namespace prefixes such as
    // `cpa/antigravity/claude-sonnet-4-6` against bare `claude-sonnet-4-6`
    // (cc-switch c131f68e) by comparing the trailing `/` segment when present.
    let bare_model = record
        .model
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or(&record.model);
    let escaped_bare = bare_model
        .to_ascii_lowercase()
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let slash_suffix_pattern = format!("%/{escaped_bare}");
    let app_type_count = app_types.len();
    let tail_base = app_type_count + 1;
    let sql = format!(
        "SELECT request_id FROM proxy_request_logs
         WHERE COALESCE(data_source, 'proxy') = 'proxy'
           AND app_type IN ({})
           AND request_kind = 'request'
           AND (?{a} IS NULL OR request_id = ?{a})
           AND (?{b} IS NULL OR request_id NOT GLOB 'SESSION:*')
           AND (stream_outcome = 'completed' OR (stream_outcome IS NULL AND status_code >= 200 AND status_code < 300))
           AND (
               LOWER(model) = LOWER(?{m})
               OR LOWER(request_model) = LOWER(?{m})
               OR LOWER(model) = LOWER(?{bm})
               OR LOWER(request_model) = LOWER(?{bm})
               OR LOWER(model) LIKE ?{sp} ESCAPE '\\'
               OR LOWER(request_model) LIKE ?{sp} ESCAPE '\\'
           )
           AND input_tokens = ?{i} AND output_tokens = ?{o}
           AND cache_read_tokens = ?{cr} AND cache_creation_tokens = ?{cc}
           AND ?{t} BETWEEN created_at - (MAX(COALESCE(duration_ms, 0), 0) + 999) / 1000 - ?{g}
                      AND created_at + ?{e}
         LIMIT 2",
        sql_placeholders(1, app_type_count),
        m = tail_base,
        i = tail_base + 1,
        o = tail_base + 2,
        cr = tail_base + 3,
        cc = tail_base + 4,
        t = tail_base + 5,
        g = tail_base + 6,
        a = tail_base + 7,
        b = tail_base + 8,
        e = tail_base + 9,
        bm = tail_base + 10,
        sp = tail_base + 11,
    );
    let mut query = conn.prepare_cached(&sql).map_err(|error| error.to_string())?;
    let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    for app_type in &app_types {
        params_vec.push(Box::new((*app_type).to_string()));
    }
    // Order must match the `?{...}` numbers exactly (1-based, declarations
    // above) — `only_proxy_id` is the *narrowing* slot and `envelope_id` is the
    // `NOT GLOB` guard; swapping them silently changes which rows are excluded.
    params_vec.push(Box::new(record.model.clone()));
    params_vec.push(Box::new(record.usage.input_tokens.unwrap_or(0) as i64));
    params_vec.push(Box::new(record.usage.output_tokens.unwrap_or(0) as i64));
    params_vec.push(Box::new(record.usage.cache_read_tokens.unwrap_or(0) as i64));
    params_vec.push(Box::new(
        record.usage.cache_creation_tokens.unwrap_or(0) as i64
    ));
    params_vec.push(Box::new(record.created_at));
    params_vec.push(Box::new(PROXY_MATCH_START_GRACE_SECONDS));
    params_vec.push(Box::new(only_proxy_id));
    params_vec.push(Box::new(record.usage.envelope_id.clone()));
    params_vec.push(Box::new(PROXY_MATCH_END_GRACE_SECONDS));
    params_vec.push(Box::new(bare_model.to_string()));
    params_vec.push(Box::new(slash_suffix_pattern));
    let param_refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|value| value.as_ref()).collect();
    let matches = query
        .query_map(param_refs.as_slice(), |row| row.get::<_, String>(0))
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    match matches.len() {
        0 => Ok(ProxyMatchOutcome::HeuristicMiss),
        1 => Ok(ProxyMatchOutcome::Matched(ProxyMatch {
            proxy_id: matches[0].clone(),
            kind: ProxyMatchKind::Heuristic,
        })),
        _ => Ok(ProxyMatchOutcome::HeuristicAmbiguous),
    }
}

/// `?, ?, ?` starting at 1-based `first`.
fn sql_placeholders(first: usize, count: usize) -> String {
    (first..first + count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn write_record(conn: &Connection, record: &SessionUsageRecord) -> Result<(), String> {
    let input = record.usage.input_tokens.unwrap_or(0);
    let output = record.usage.output_tokens.unwrap_or(0);
    let read = record.usage.cache_read_tokens.unwrap_or(0);
    let creation = record.usage.cache_creation_tokens.unwrap_or(0);
    let creation_1h = record.usage.cache_creation_1h_tokens.unwrap_or(0);
    let pricing = calculate_session_costs_with_1h_and_tiers(
        conn,
        &record.model,
        input,
        output,
        read,
        creation,
        creation_1h,
        record.applies_context_tiers(),
    );
    let costs = pricing.cost;
    let (pricing_model, pricing_tier) = if record.reported_cost_usd.is_some() {
        (None, None)
    } else {
        (pricing.pricing_model, pricing.pricing_tier)
    };
    let total = record
        .reported_cost_usd
        .clone()
        .unwrap_or_else(|| format_decimal_cost(costs.total()));
    let mut metadata = record.metadata.clone();
    if metadata.cost_source.is_none() {
        metadata.cost_source = Some(
            if record.reported_cost_usd.is_some() {
                "reported"
            } else if super::usage_stats::session_model_has_pricing(conn, &record.model) {
                "model_pricing"
            } else {
                "unavailable"
            }
            .into(),
        );
    }
    conn.execute(
        "INSERT INTO proxy_request_logs (
            request_id, provider_id, app_type, model, request_model,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
            input_cost_usd, output_cost_usd, cache_read_cost_usd, cache_creation_cost_usd, total_cost_usd,
            latency_ms, first_token_ms, duration_ms, status_code, error_message,
            session_id, provider_type, is_streaming, cost_multiplier, created_at, data_source,
            usage_metadata, usage_request_count, extra_tokens, project_path, credits,
            pricing_model, pricing_tier, reasoning_effort
         ) VALUES (
            ?1, 'session', ?2, ?3, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12, 0, ?21, ?20, 200, NULL, ?13, 'session', 0, '1.0', ?14, 'session',
            jsonb(?15), ?16, ?17, ?18, ?19, ?22, ?23, ?24
         ) ON CONFLICT(request_id) DO UPDATE SET
            app_type = excluded.app_type,
            model = excluded.model, request_model = excluded.request_model,
            input_tokens = excluded.input_tokens, output_tokens = excluded.output_tokens,
            cache_read_tokens = excluded.cache_read_tokens, cache_creation_tokens = excluded.cache_creation_tokens,
            input_cost_usd = excluded.input_cost_usd, output_cost_usd = excluded.output_cost_usd,
            cache_read_cost_usd = excluded.cache_read_cost_usd, cache_creation_cost_usd = excluded.cache_creation_cost_usd,
            total_cost_usd = excluded.total_cost_usd, session_id = excluded.session_id, created_at = excluded.created_at,
            usage_metadata = excluded.usage_metadata, usage_request_count = excluded.usage_request_count,
            extra_tokens = excluded.extra_tokens, project_path = excluded.project_path,
            credits = excluded.credits, duration_ms = excluded.duration_ms,
            first_token_ms = excluded.first_token_ms,
            pricing_model = excluded.pricing_model, pricing_tier = excluded.pricing_tier,
            reasoning_effort = excluded.reasoning_effort
         WHERE proxy_request_logs.data_source = 'session'",
        params![record.request_id, record.app_type(), record.model, input as i64, output as i64, read as i64, creation as i64,
            format_decimal_cost(costs.input_cost_usd), format_decimal_cost(costs.output_cost_usd),
            format_decimal_cost(costs.cache_read_cost_usd), format_decimal_cost(costs.cache_creation_cost_usd),
            total, record.session_id, record.created_at,
            serde_json::to_string(&metadata).map_err(|error| error.to_string())?,
            record.call_count() as i64, record.extra_tokens() as i64,
            record.project_path, record.credits,
            record.duration_ms.map(|value| value as i64),
            record.first_token_ms.map(|value| value as i64),
            pricing_model, pricing_tier, record.reasoning_effort],
    ).map_err(|error| error.to_string())?;
    Ok(())
}

/// Move one already-archived session record's contribution in
/// `usage_daily_rollups` from `old_app_type` to `new_app_type`.
///
/// Only runs when historical reclassification changes a previously archived
/// row's `app_type` (for example, Qoder Desktop App sessions originally filed
/// under `qodercli`). Returns `true` when an existing rollup bucket had enough
/// counters to subtract cleanly and was moved; returns `false` without mutating
/// rollups if no matching bucket exists.
fn migrate_archived_rollup_app_type(
    conn: &Connection,
    old_app_type: &str,
    new_app_type: &str,
    record: &SessionUsageRecord,
    previous_cost_usd: Option<&str>,
) -> Result<bool, String> {
    use rust_decimal::Decimal;

    let date: String = conn
        .query_row(
            "SELECT date(?1, 'unixepoch', 'localtime')",
            [record.created_at],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    let project = record.project_path.as_deref().unwrap_or("");
    let calls = record.call_count() as i64;
    let input = record.usage.input_tokens.unwrap_or(0) as i64;
    let output = record.usage.output_tokens.unwrap_or(0) as i64;
    let cache_read = record.usage.cache_read_tokens.unwrap_or(0) as i64;
    let cache_creation = record.usage.cache_creation_tokens.unwrap_or(0) as i64;
    let extra = record.extra_tokens() as i64;
    let credits = record.credits.unwrap_or(0.0);

    let moved_cost = previous_cost_usd
        .or(record.reported_cost_usd.as_deref())
        .and_then(|raw| raw.parse::<Decimal>().ok())
        .unwrap_or_else(|| {
            calculate_session_costs_with_1h_and_tiers(
                conn,
                &record.model,
                input as u64,
                output as u64,
                cache_read as u64,
                cache_creation as u64,
                record.usage.cache_creation_1h_tokens.unwrap_or(0),
                record.applies_context_tiers(),
            )
            .cost
            .total()
        });

    // Dimensions the archived rollup row carries, matching `write_record` /
    // `cost_reconciliation::archived_rollup_dims`: reported-cost rows keep
    // empty pricing dims; otherwise the request model plus the resolved
    // pricing row and tier for this single record.
    let expected_request_model = record.model.clone();
    let (expected_pricing_model, expected_pricing_tier) = if record.reported_cost_usd.is_some() {
        (String::new(), String::new())
    } else {
        let pricing = calculate_session_costs_with_1h_and_tiers(
            conn,
            &record.model,
            input as u64,
            output as u64,
            cache_read as u64,
            cache_creation as u64,
            record.usage.cache_creation_1h_tokens.unwrap_or(0),
            record.applies_context_tiers(),
        );
        (
            pricing.pricing_model.unwrap_or_default(),
            pricing.pricing_tier.unwrap_or_default(),
        )
    };

    let candidates = {
        let mut stmt = conn
            .prepare(
                "SELECT request_model, pricing_model, pricing_tier,
                        request_count, success_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_creation_tokens, extra_tokens,
                        total_cost_usd, COALESCE(credits, 0)
                 FROM usage_daily_rollups
                 WHERE date = ?1 AND app_type = ?2 AND provider_id = 'session'
                   AND model = ?3 AND project_path = ?4 AND api_key_id = ''",
            )
            .map_err(|error| error.to_string())?;
        let mapped = stmt
            .query_map(params![date, old_app_type, record.model, project], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, i64>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, f64>(11)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?
    };

    let counts_fit = |candidate: &(String, String, String, i64, i64, i64, i64, i64, i64, i64, String, f64)| {
        let (_, _, _, req_cnt, _, in_tok, out_tok, cr_tok, cc_tok, ex_tok, _, _) = candidate;
        *req_cnt >= calls
            && *in_tok >= input
            && *out_tok >= output
            && *cr_tok >= cache_read
            && *cc_tok >= cache_creation
            && *ex_tok >= extra
    };
    let matched = candidates
        .iter()
        .find(|candidate| {
            candidate.0 == expected_request_model
                && candidate.1 == expected_pricing_model
                && candidate.2 == expected_pricing_tier
                && counts_fit(candidate)
        })
        .or_else(|| {
            candidates.iter().find(|candidate| {
                candidate.0.is_empty()
                    && candidate.1.is_empty()
                    && candidate.2.is_empty()
                    && counts_fit(candidate)
            })
        })
        .or_else(|| candidates.iter().find(|candidate| counts_fit(candidate)))
        .cloned();
    let Some((
        request_model,
        pricing_model,
        pricing_tier,
        old_calls,
        old_success,
        old_input,
        old_output,
        old_cr,
        old_cc,
        old_extra,
        old_cost_str,
        old_credits,
    )) = matched
    else {
        return Ok(false);
    };

    let old_cost = old_cost_str.parse::<Decimal>().unwrap_or(Decimal::ZERO);
    let remaining_calls = old_calls - calls;
    let remaining_success = (old_success - calls).max(0);
    let remaining_input = old_input - input;
    let remaining_output = old_output - output;
    let remaining_cr = old_cr - cache_read;
    let remaining_cc = old_cc - cache_creation;
    let remaining_extra = old_extra - extra;
    let remaining_cost = (old_cost - moved_cost).max(Decimal::ZERO);
    let remaining_credits = (old_credits - credits).max(0.0);

    let empty_bucket = remaining_calls == 0
        && remaining_input == 0
        && remaining_output == 0
        && remaining_cr == 0
        && remaining_cc == 0
        && remaining_extra == 0
        && remaining_credits <= 1e-9;

    if empty_bucket {
        conn.execute(
            "DELETE FROM usage_daily_rollups
             WHERE date = ?1 AND app_type = ?2 AND provider_id = 'session'
               AND model = ?3 AND project_path = ?4
               AND request_model = ?5 AND pricing_model = ?6 AND pricing_tier = ?7
               AND api_key_id = ''",
            params![
                date,
                old_app_type,
                record.model,
                project,
                request_model,
                pricing_model,
                pricing_tier,
            ],
        )
        .map_err(|error| error.to_string())?;
    } else {
        conn.execute(
            "UPDATE usage_daily_rollups
             SET request_count = ?8, success_count = ?9,
                 input_tokens = ?10, output_tokens = ?11,
                 cache_read_tokens = ?12, cache_creation_tokens = ?13,
                 extra_tokens = ?14, total_cost_usd = ?15, credits = ?16
             WHERE date = ?1 AND app_type = ?2 AND provider_id = 'session'
               AND model = ?3 AND project_path = ?4
               AND request_model = ?5 AND pricing_model = ?6 AND pricing_tier = ?7
               AND api_key_id = ''",
            params![
                date,
                old_app_type,
                record.model,
                project,
                request_model,
                pricing_model,
                pricing_tier,
                remaining_calls,
                remaining_success,
                remaining_input,
                remaining_output,
                remaining_cr,
                remaining_cc,
                remaining_extra,
                format_decimal_cost(remaining_cost),
                remaining_credits,
            ],
        )
        .map_err(|error| error.to_string())?;
    }

    let existing_target_cost: Option<String> = conn
        .query_row(
            "SELECT total_cost_usd FROM usage_daily_rollups
             WHERE date = ?1 AND app_type = ?2 AND provider_id = 'session'
               AND model = ?3 AND project_path = ?4
               AND request_model = ?5 AND pricing_model = ?6 AND pricing_tier = ?7
               AND api_key_id = ''",
            params![
                date,
                new_app_type,
                record.model,
                project,
                request_model,
                pricing_model,
                pricing_tier,
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let next_target_cost = existing_target_cost
        .and_then(|s| s.parse::<Decimal>().ok())
        .unwrap_or(Decimal::ZERO)
        + moved_cost;

    conn.execute(
        "INSERT INTO usage_daily_rollups (
            date, app_type, provider_id, model, request_model, pricing_model, pricing_tier,
            project_path, api_key_id, request_count, success_count, input_tokens, output_tokens,
            cache_read_tokens, cache_creation_tokens, total_cost_usd, avg_latency_ms,
            latency_sample_count, extra_tokens, credits
         ) VALUES (
            ?1, ?2, 'session', ?3, ?4, ?5, ?6,
            ?7, '', ?8, ?8, ?9, ?10,
            ?11, ?12, ?13, 0,
            0, ?14, ?15
         ) ON CONFLICT(date, app_type, provider_id, model, project_path, request_model, pricing_model, pricing_tier, api_key_id)
         DO UPDATE SET
            request_count = usage_daily_rollups.request_count + excluded.request_count,
            success_count = usage_daily_rollups.success_count + excluded.success_count,
            input_tokens = usage_daily_rollups.input_tokens + excluded.input_tokens,
            output_tokens = usage_daily_rollups.output_tokens + excluded.output_tokens,
            cache_read_tokens = usage_daily_rollups.cache_read_tokens + excluded.cache_read_tokens,
            cache_creation_tokens = usage_daily_rollups.cache_creation_tokens + excluded.cache_creation_tokens,
            total_cost_usd = ?16,
            extra_tokens = usage_daily_rollups.extra_tokens + excluded.extra_tokens,
            credits = COALESCE(usage_daily_rollups.credits, 0) + excluded.credits",
        params![
            date,
            new_app_type,
            record.model,
            request_model,
            pricing_model,
            pricing_tier,
            project,
            calls,
            input,
            output,
            cache_read,
            cache_creation,
            format_decimal_cost(moved_cost),
            extra,
            credits,
            format_decimal_cost(next_target_cost),
        ],
    )
    .map_err(|error| error.to_string())?;
    Ok(true)
}

/// Session-row app_type spellings a proxy row with `proxy_app_type` can match.
fn session_app_types_for_proxy_app_type(proxy_app_type: &str) -> Vec<&str> {
    match proxy_app_type {
        "workbuddy_desktop" => vec!["workbuddy", "workbuddy_desktop"],
        "codebuddy_cli" => vec!["codebuddy", "codebuddy_cli"],
        other => vec![other],
    }
}

/// Ledger state prefixes that can hold records attributed to a session
/// `app_type`. Qoder Desktop App turns parsed from the shared CLI transcripts
/// stay under the CLI prefix.
fn state_prefixes_for_session_app_type(app_type: &str) -> Vec<String> {
    match app_type {
        "qoder_ide" => vec!["qoder_ide:".to_string(), "qodercli:".to_string()],
        "qoder_ide_cn" => vec!["qoder_ide_cn:".to_string(), "qodercli_cn:".to_string()],
        "workbuddy_desktop" => vec!["workbuddy:".to_string()],
        "codebuddy_cli" => vec!["codebuddy:".to_string()],
        other => vec![format!("{other}:")],
    }
}

struct LateProxyRow {
    request_id: String,
    app_type: String,
    model: String,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    created_at: i64,
    session_id: Option<String>,
}

fn map_late_proxy_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LateProxyRow> {
    Ok(LateProxyRow {
        request_id: row.get(0)?,
        app_type: row.get(1)?,
        model: row.get(2)?,
        input_tokens: row.get::<_, i64>(3)?.max(0) as u64,
        output_tokens: row.get::<_, i64>(4)?.max(0) as u64,
        cache_read_tokens: row.get::<_, i64>(5)?.max(0) as u64,
        cache_creation_tokens: row.get::<_, i64>(6)?.max(0) as u64,
        created_at: row.get(7)?,
        session_id: row.get(8)?,
    })
}

struct UnclaimedProxyRow {
    request_id: String,
    app_type: String,
    created_at: i64,
    duration_ms: Option<i64>,
    stream_outcome: Option<String>,
    status_code: Option<i64>,
}

fn merge_time_windows(windows: &mut Vec<(i64, i64)>) {
    windows.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(windows.len());
    for (start, end) in windows.drain(..) {
        match merged.last_mut() {
            Some(last) if start <= last.1.saturating_add(1) => {
                last.1 = last.1.max(end);
            }
            _ => merged.push((start, end)),
        }
    }
    *windows = merged;
}

fn late_proxy_session_record(
    row: &LateProxyRow,
    envelope_id: Option<String>,
) -> Option<SessionUsageRecord> {
    // Plugin agent rows keep their exact dynamic app_type; built-in rows still
    // round-trip through the enum spelling.
    let (cli_key, app_type_override) = if row.app_type.starts_with("agent:") {
        (
            GatewayUsageTool::Agent,
            Some(row.app_type.clone()),
        )
    } else {
        let cli_key =
            serde_json::from_value::<GatewayUsageTool>(serde_json::Value::String(
                row.app_type.clone(),
            ))
            .ok()?;
        (cli_key, None)
    };
    Some(SessionUsageRecord {
        metadata: SessionUsageMetadata::default(),
        request_id: row.request_id.clone(),
        legacy_request_ids: Vec::new(),
        cli_key,
        app_type_override,
        model: row.model.clone(),
        created_at: row.created_at,
        session_id: row.session_id.clone().unwrap_or_default(),
        usage: TokenUsage {
            input_tokens: Some(row.input_tokens),
            output_tokens: Some(row.output_tokens),
            cache_read_tokens: Some(row.cache_read_tokens),
            cache_creation_tokens: Some(row.cache_creation_tokens),
            cache_creation_1h_tokens: None,
            envelope_id,
        },
        reported_cost_usd: None,
        // Only used to re-find a proxy match; neither the project nor the
        // duration enters the matcher and this row is not written back.
        project_path: None,
        credits: None,
        duration_ms: None,
        first_token_ms: None,
        reasoning_effort: None,
    })
}

/// Match late-arriving proxy rows against already-imported session rows.
///
/// The old scan loaded every session state and every session detail row on
/// every sync. This version first checks (through the v45 partial index) whether
/// any proxy row is still unclaimed, then narrows session candidates to the
/// envelope ids / heuristic windows those rows can actually match.
fn reconcile_late_proxy_rows_lazy(
    db: &SqliteDbState,
    ledger: &mut LazyLedger,
) -> Result<u64, String> {
    let unclaimed = {
        let claimed_proxies = ledger.claimed_proxies();
        db.with_conn(|conn| {
            let mut statement = conn
                .prepare(LATE_PROXY_UNCLAIMED_LOOKUP)
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map([], |row| {
                    Ok(UnclaimedProxyRow {
                        request_id: row.get(0)?,
                        app_type: row.get(1)?,
                        created_at: row.get(2)?,
                        duration_ms: row.get(3)?,
                        stream_outcome: row.get(4)?,
                        status_code: row.get(5)?,
                    })
                })
                .map_err(|error| error.to_string())?;
            let mut unclaimed = Vec::new();
            for row in rows {
                let row = row.map_err(|error| error.to_string())?;
                if !claimed_proxies.contains_key(&row.request_id) {
                    unclaimed.push(row);
                }
            }
            Ok(unclaimed)
        })?
    };
    if unclaimed.is_empty() {
        return Ok(0);
    }

    let mut candidates = HashMap::<String, LateProxyRow>::new();

    // Path A: proxy rows whose request id carries a native envelope identity
    // can only match session rows that recorded that envelope.
    let mut envelope_prefixes = Vec::<String>::new();
    for row in &unclaimed {
        if !row.request_id.starts_with("SESSION:") {
            continue;
        }
        for session_app_type in session_app_types_for_proxy_app_type(&row.app_type) {
            for prefix in state_prefixes_for_session_app_type(session_app_type) {
                if !envelope_prefixes.contains(&prefix) {
                    envelope_prefixes.push(prefix);
                }
            }
        }
    }
    if !envelope_prefixes.is_empty() {
        for prefix in &envelope_prefixes {
            ledger.load_prefix(prefix)?;
        }
        let mut candidate_ids = HashSet::new();
        for (source_id, state) in ledger.loaded_states() {
            if !envelope_prefixes
                .iter()
                .any(|prefix| source_id.starts_with(prefix))
            {
                continue;
            }
            for (record_id, record) in &state.records {
                if record.matched_proxy_id.is_none()
                    && !record.retired
                    && record.envelope_id.is_some()
                {
                    candidate_ids.insert(record_id.clone());
                }
            }
        }
        if !candidate_ids.is_empty() {
            let ids = candidate_ids.into_iter().collect::<Vec<_>>();
            db.with_conn(|conn| {
                let mut statement = conn
                    .prepare_cached(
                        "SELECT request_id, app_type, model, input_tokens, output_tokens,
                                cache_read_tokens, cache_creation_tokens, created_at, session_id
                         FROM proxy_request_logs
                         WHERE request_id = ?1 AND data_source = 'session'
                           AND COALESCE(json_extract(usage_metadata, '$.granularity'), 'request') = 'request'",
                    )
                    .map_err(|error| error.to_string())?;
                for id in &ids {
                    if let Some(row) = statement
                        .query_row([id], map_late_proxy_row)
                        .optional()
                        .map_err(|error| error.to_string())?
                    {
                        candidates.insert(row.request_id.clone(), row);
                    }
                }
                Ok(())
            })?;
        }
    }

    // Path B: completed proxy rows can match heuristic session rows inside the
    // same execution window. Merge the windows per session app_type so the
    // index scan runs once per contiguous range.
    let mut windows_by_app_type = HashMap::<String, Vec<(i64, i64)>>::new();
    for row in &unclaimed {
        let completed = row.stream_outcome.as_deref() == Some("completed")
            || (row.stream_outcome.is_none()
                && row
                    .status_code
                    .is_some_and(|code| (200..300).contains(&code)));
        if !completed {
            continue;
        }
        let start = row.created_at
            - (row.duration_ms.unwrap_or(0).max(0) + 999) / 1000
            - PROXY_MATCH_START_GRACE_SECONDS;
        let end = row.created_at + PROXY_MATCH_END_GRACE_SECONDS;
        for session_app_type in session_app_types_for_proxy_app_type(&row.app_type) {
            windows_by_app_type
                .entry(session_app_type.to_string())
                .or_default()
                .push((start, end));
        }
    }
    if !windows_by_app_type.is_empty() {
        let mut grouped = windows_by_app_type.into_iter().collect::<Vec<_>>();
        grouped.sort_by(|left, right| left.0.cmp(&right.0));
        db.with_conn(|conn| {
            let mut statement = conn
                .prepare_cached(LATE_PROXY_WINDOW_LOOKUP)
                .map_err(|error| error.to_string())?;
            for (session_app_type, mut windows) in grouped {
                merge_time_windows(&mut windows);
                for &(start, end) in windows.iter() {
                    let rows = statement
                        .query_map(
                            params![session_app_type.as_str(), start, end],
                            map_late_proxy_row,
                        )
                        .map_err(|error| error.to_string())?;
                    for row in rows {
                        let row = row.map_err(|error| error.to_string())?;
                        candidates
                            .entry(row.request_id.clone())
                            .or_insert(row);
                    }
                }
            }
            Ok(())
        })?;
    }
    if candidates.is_empty() {
        return Ok(0);
    }

    let mut prefixes_to_load = Vec::<String>::new();
    for row in candidates.values() {
        for prefix in state_prefixes_for_session_app_type(&row.app_type) {
            if !prefixes_to_load.contains(&prefix) {
                prefixes_to_load.push(prefix);
            }
        }
    }
    for prefix in prefixes_to_load {
        ledger.load_prefix(&prefix)?;
    }

    let mut matched_rows = Vec::<(String, String, String)>::new();
    {
        let claimed_proxies = ledger.claimed_proxies();
        let loaded_states = ledger.loaded_states();
        let owners = loaded_states
            .iter()
            .flat_map(|(source_id, state)| {
                state
                    .records
                    .keys()
                    .map(move |id| (id.as_str(), source_id.as_str()))
            })
            .collect::<HashMap<_, _>>();
        let mut claimed_this_round = HashSet::new();
        db.with_conn(|conn| {
            for row in candidates.values() {
                let Some(source_id) = owners.get(row.request_id.as_str()).copied() else {
                    continue;
                };
                let Some(source_state) = loaded_states.get(source_id) else {
                    continue;
                };
                let envelope_id = source_state
                    .records
                    .get(&row.request_id)
                    .and_then(|record| record.envelope_id.clone());
                let Some(record) = late_proxy_session_record(row, envelope_id) else {
                    continue;
                };
                let matched = find_matching_proxy(conn, &record, None)?;
                let Some(proxy_id) = matched.filter(|proxy_id| {
                    !claimed_proxies.contains_key(proxy_id)
                        && !claimed_this_round.contains(proxy_id)
                }) else {
                    continue;
                };
                claimed_this_round.insert(proxy_id.clone());
                matched_rows.push((row.request_id.clone(), source_id.to_string(), proxy_id));
            }
            Ok(())
        })?;
    }
    if matched_rows.is_empty() {
        return Ok(0);
    }

    let mut updated_states = HashMap::<String, SourceState>::new();
    for (session_id, source_id, proxy_id) in &matched_rows {
        let state = updated_states
            .entry(source_id.clone())
            .or_insert_with(|| {
                ledger
                    .loaded_states()
                    .get(source_id)
                    .cloned()
                    .unwrap_or_default()
            });
        if let Some(record) = state.records.get_mut(session_id) {
            record.matched_proxy_id = Some(proxy_id.clone());
        }
    }
    db.with_conn_mut(|conn| {
        let transaction = conn.transaction().map_err(|error| error.to_string())?;
        for (session_id, _, _) in &matched_rows {
            transaction
                .execute(
                    "DELETE FROM proxy_request_logs WHERE request_id = ?1 AND data_source = 'session'",
                    [session_id],
                )
                .map_err(|error| error.to_string())?;
        }
        for (source_id, state) in &updated_states {
            save_state_unchecked(&transaction, source_id, state)?;
        }
        transaction.commit().map_err(|error| error.to_string())
    })?;
    for (source_id, state) in updated_states {
        ledger.record_committed(&source_id, state);
    }
    for (session_id, _, proxy_id) in &matched_rows {
        ledger
            .claimed_proxies_mut()
            .insert(proxy_id.clone(), session_id.clone());
    }
    Ok(matched_rows.len() as u64)
}

/// Test helper: reconcile late proxy rows against an in-memory state snapshot.
#[cfg(test)]
fn reconcile_late_proxy_rows(
    db: &SqliteDbState,
    states: &mut HashMap<String, SourceState>,
    claimed_proxies: &mut HashMap<String, String>,
) -> Result<u64, String> {
    let mut ledger = LazyLedger::open(db)?;
    let updated = reconcile_late_proxy_rows_lazy(db, &mut ledger)?;
    for (id, state) in ledger.loaded_states() {
        states.insert(id.clone(), state.clone());
    }
    *claimed_proxies = ledger.claimed_proxies().clone();
    ledger.finish();
    Ok(updated)
}

#[cfg(test)]
mod tests;
