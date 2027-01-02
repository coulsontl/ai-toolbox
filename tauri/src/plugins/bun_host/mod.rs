//! The Bun process that runs provider plugins.
//!
//! One long-lived child speaks newline-delimited JSON over stdin/stdout. A
//! dedicated reader decodes every line and hands it to the waiting caller (or
//! to a fetch body's queue) without ever awaiting plugin business; a dedicated
//! writer owns stdin. The process starts lazily: nothing is downloaded or
//! spawned until a provider-capable plugin is actually called.
//!
//! Failure policy: an unexpected exit fails every in-flight request, then
//! blocks new starts for 1/2/4/8/16 seconds. Five consecutive crashes open the
//! circuit until a manual restart.

pub mod assets;
pub mod auth;
pub mod proc_tree;
pub mod protocol;
pub mod stream;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot, Mutex, Notify};

use crate::coding::cli_resolver::apply_create_no_window_tokio;
use crate::db::SqliteDbState;

use super::bun_runtime::BunRuntime;
use super::installer;
use super::paths::PluginPaths;
use super::store;
use super::types::{normalize_host_idle_sleep_minutes, InstalledPluginRecord};

use protocol::{
    encode_abort, encode_request, parse_host_line, CapturedWireRequest, FetchHead, HostEvent,
    HostMessage, MAX_WIRE_LINE, STREAM_WINDOW,
};
use stream::{FetchAbort, FetchBodyStream, PluginFetchResponse};

const RPC_TIMEOUT: Duration = Duration::from_secs(120);
const INIT_TIMEOUT: Duration = Duration::from_secs(120);
const FETCH_HEAD_TIMEOUT: Duration = Duration::from_secs(120);
/// A close notification is best-effort and must never hold a request.
const GATEWAY_NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);
/// Minimum time a gateway hook RPC waits for the host, as Magpie's
/// `gatewayStart`: the dynamic chain budget below can only add to it.
const GATEWAY_START_TIMEOUT: Duration = Duration::from_secs(11);
/// `gatewayTimeoutMs` bounds, mirroring `host.js::gatewayTimeout` and
/// Magpie's `gateway.go`: a user-saved option clamps to 100 ms–5 min, a
/// package's declared `magpie.options.gatewayTimeoutMs` to 100 ms–30 s.
const GATEWAY_HOOK_LEAST_MS: f64 = 100.0;
const GATEWAY_HOOK_MOST_MS: f64 = 300_000.0;
const GATEWAY_HOOK_DECLARED_MOST_MS: f64 = 30_000.0;
const GATEWAY_HOOK_DEFAULT_MS: u64 = 1_000;
/// Diagnostics answer from an already running host; this only bounds a wedged
/// one, the call never starts Bun.
const GATEWAY_STATES_TIMEOUT: Duration = Duration::from_secs(2);
const SIGNIN_METHODS: [&str; 4] = ["authorize", "callback", "apiKey", "importFiles"];
/// Frames a fetch body may queue before the reader applies backpressure.
/// The credit window (512 KiB / 2 KiB overhead) bounds the host to ~256.
const CHUNK_QUEUE: usize = 512;
const BACKOFF_SECONDS: [u64; 5] = [1, 2, 4, 8, 16];
const MAX_CONSECUTIVE_CRASHES: u32 = 5;
const LOG_CAPACITY: usize = 500;
/// How long a plugin change waits for in-flight host requests before it
/// restarts the process. The cap keeps one never-ending stream from wedging
/// every later install/enable operation.
const GRACEFUL_RESTART_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a stopped host may take to exit (and release its file handles)
/// before termination is reported as failed.
const HOST_PROCESS_EXIT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a two-step browser OAuth sign-in keeps the idle monitor away
/// after `authorize` succeeded, until `callback` or `abort_signin` finishes.
const OAUTH_SIGN_IN_GRACE: Duration = Duration::from_secs(15 * 60);
/// How often the idle sleep monitor checks whether the host should stop.
const IDLE_SLEEP_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Unique suffix source for the plugin host's models.dev snapshot files.
static MODELS_DEV_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
/// File name the host's `modelsDevPath` points at under the plugin cache dir.
const MODELS_DEV_SNAPSHOT_FILE_NAME: &str = "models-dev.json";
/// Magpie's `library.json` empty skeleton: every collection plugins inspect
/// (`instructions.agents`, `mcp`, `skills`) is an array, never `null`.
const MAGPIE_COMPAT_LIBRARY_SKELETON: &str = "{\n  \"instructions\": {\n    \"agents\": []\n  },\n  \"mcp\": [],\n  \"skills\": []\n}\n";
/// Last stderr lines kept with a crashed host's error message.
const STDERR_TAIL_LINES: usize = 6;
const STDERR_TAIL_LINE_CHARS: usize = 300;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BunHostStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub pending_requests: usize,
    pub crashes: u32,
    pub circuit_open: bool,
    pub retry_in_millis: u64,
    pub last_error: Option<String>,
    pub started_at: Option<String>,
    pub log_entries: usize,
}

/// One tool a plugin's `tool` hook exports, as `host.js` listed it.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema of the tool's arguments.
    pub parameters: Value,
}

/// Every tool one plugin gives, cached from the host's `init` reply.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginToolSet {
    pub spec: String,
    pub tools: Vec<PluginToolDef>,
    /// Whether the plugin's package.json asked for `skills:read`; only such
    /// tools are handed the central skills list and `ctx.readSkill`.
    pub reads_skills: bool,
}

/// One search API a plugin's `search` hook exports, as `host.js::searchList`
/// reported it in the `init` reply:
/// `{search: {<id>: {name, keysURL?, keyOptional?, key?, url?, auth?, execute?, read?}}}`.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginSearchDef {
    pub id: String,
    pub name: String,
    pub keys_url: String,
    pub key_optional: bool,
    /// `key: false` in the hook: the API takes no key at all (its keys are
    /// typed on the plugin's own page), so the user is never asked for one.
    pub no_key: bool,
    /// `url: true` in the hook: the user supplies the API's base address.
    pub need_url: bool,
    /// Provider id the API signs in as, empty when it takes a key instead.
    pub auth: String,
    /// Whether the entry exports an `execute` hook for searching the web.
    /// Read-only entries (`execute` missing) are false and never receive
    /// web search queries.
    pub searches: bool,
    /// Whether the entry also exports a `read` hook for fetching pages.
    pub reads: bool,
    /// `defaultFallbackOnly: true` in the hook: route as a fallback source
    /// until the user overrides it.
    pub default_fallback_only: bool,
    /// `defaultModes: [...]` in the hook: modes the source takes part in
    /// until the user overrides them. Empty means every mode.
    pub default_modes: Vec<String>,
    /// `readPriority: true` in the hook: try this reader before ordinary
    /// readers for page fetches.
    pub read_priority: bool,
}

/// Every search API one plugin gives, cached from the host's `init` reply.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginSearchSet {
    pub spec: String,
    pub searches: Vec<PluginSearchDef>,
}

/// One page a plugin's `search` hook returned (`host.js::runSearch`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginSearchPage {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub age: String,
}

/// The page a plugin's `read` hook returned (`host.js::runRead`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginReadPage {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub text: String,
}

/// Outcome of one `search` RPC: either pages or the API refusing the key /
/// sign-in (a numeric status thrown by the hook).
#[derive(Clone, Debug, PartialEq)]
pub enum PluginSearchReply {
    Pages(Vec<PluginSearchPage>),
    Refused { status: u16, error: String },
}

/// Outcome of one `read` RPC.
#[derive(Clone, Debug, PartialEq)]
pub enum PluginReadReply {
    Page(PluginReadPage),
    Refused { status: u16, error: String },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLogEntry {
    pub seq: u64,
    pub at: String,
    pub source: String,
    pub level: String,
    pub message: String,
}

struct RuntimeLogRing {
    entries: StdMutex<VecDeque<RuntimeLogEntry>>,
    next_seq: AtomicU64,
}

impl RuntimeLogRing {
    fn new() -> Self {
        Self {
            entries: StdMutex::new(VecDeque::with_capacity(LOG_CAPACITY)),
            next_seq: AtomicU64::new(1),
        }
    }

    fn push(&self, source: &str, level: &str, message: &str) {
        let redacted = redact_secrets(message);
        let mut message: String = redacted.chars().take(8_000).collect();
        if message.trim().is_empty() {
            return;
        }
        if redacted.chars().count() > 8_000 {
            message.push_str("…");
        }
        let entry = RuntimeLogEntry {
            seq: self.next_seq.fetch_add(1, Ordering::SeqCst),
            at: chrono::Local::now().to_rfc3339(),
            source: source.to_string(),
            level: level.to_string(),
            message,
        };
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while entries.len() >= LOG_CAPACITY {
            entries.pop_front();
        }
        entries.push_back(entry);
    }

    fn snapshot(&self, limit: usize) -> Vec<RuntimeLogEntry> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let skip = entries.len().saturating_sub(limit);
        entries.iter().skip(skip).cloned().collect()
    }

    fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

/// What a fetch's `Head` frame delivers: the reply head itself plus whatever
/// outbound request the host captured for it.
struct FetchHeadReply {
    head: FetchHead,
    wire_request: Option<CapturedWireRequest>,
}

enum Pending {
    Call {
        method: String,
        tx: oneshot::Sender<Result<Value, String>>,
    },
    Head {
        method: String,
        tx: oneshot::Sender<Result<FetchHeadReply, String>>,
        chunk_tx: mpsc::Sender<Result<Bytes, String>>,
        finished: Arc<AtomicBool>,
        /// Arrives before the head when the caller asked for a capture.
        wire_request: Option<CapturedWireRequest>,
    },
    Stream {
        method: String,
        chunk_tx: mpsc::Sender<Result<Bytes, String>>,
        finished: Arc<AtomicBool>,
    },
}

impl Pending {
    fn method(&self) -> &str {
        match self {
            Self::Call { method, .. } | Self::Head { method, .. } | Self::Stream { method, .. } => {
                method
            }
        }
    }

    fn fail(self, message: &str) {
        match self {
            Self::Call { tx, .. } => {
                let _ = tx.send(Err(message.to_string()));
            }
            Self::Head { tx, .. } => {
                let _ = tx.send(Err(message.to_string()));
            }
            Self::Stream {
                chunk_tx, finished, ..
            } => {
                finished.store(true, Ordering::SeqCst);
                let _ = chunk_tx.try_send(Err(message.to_string()));
            }
        }
    }
}

struct HostProcess {
    child: Child,
    /// Owns the whole process tree (Job Object / process group) so daemons a
    /// plugin spawned are reclaimed together with the host.
    tree: proc_tree::ProcessTree,
    pid: u32,
    stdin_tx: mpsc::UnboundedSender<String>,
    generation: u64,
    alive: Arc<AtomicBool>,
    /// The last stderr lines seen from this process, redacted and bounded.
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    // The process is registered before its readers start, so a fast exit is
    // still attributed to this generation. Handles are filled in right after
    // the tasks are spawned.
    stdin_task: Option<tokio::task::JoinHandle<()>>,
    stdout_task: Option<tokio::task::JoinHandle<()>>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
}

impl HostProcess {
    fn abort_reader_tasks(&mut self) {
        for task in [
            self.stdin_task.take(),
            self.stdout_task.take(),
            self.stderr_task.take(),
        ]
        .into_iter()
        .flatten()
        {
            task.abort();
        }
    }

    /// Terminate the host and every process it spawned, then wait (bounded)
    /// for the direct child to exit so its file handles are released before
    /// callers delete or replace plugin files.
    async fn terminate(mut self, max_wait: Duration) -> bool {
        self.abort_reader_tasks();
        // Kill the tree first: the host cannot spawn a replacement daemon
        // after its group / job is gone.
        self.tree.kill();
        let _ = self.child.start_kill();
        let exited = tokio::time::timeout(max_wait, self.child.wait())
            .await
            .is_ok();
        // Sweep anything that raced out between the first kill and the host
        // exiting, then stop tracking the tree so a later drop cannot signal a
        // recycled process/group id.
        self.tree.kill();
        self.tree.disarm();
        if !exited {
            log::warn!(
                "Plugin host process (pid {}) did not exit within {} ms",
                self.pid,
                max_wait.as_millis()
            );
        }
        exited
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        self.abort_reader_tasks();
        // Kill the direct child and the whole tree (`ProcessTree` also kills on
        // drop, doing it here makes the intent explicit).
        let _ = self.child.start_kill();
        self.tree.kill();
    }
}

struct HostInner {
    process: Option<HostProcess>,
    generation: u64,
    crashes: u32,
    circuit_open: bool,
    backoff_until: Option<Instant>,
    last_error: Option<String>,
    started_at: Option<String>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    /// Tools the host reported at `init`; empty until the first start.
    tools: Vec<PluginToolSet>,
    /// Search APIs the host reported at `init`; empty until the first start.
    searches: Vec<PluginSearchSet>,
    /// The `{ plugins, options }` payload that was actually handed to the
    /// running host at `init`. `None` whenever no process owns it.
    loaded_signature: Option<Value>,
    /// The `MAGPIE_ADDR` this process was started with. When the gateway moves,
    /// a running page service must be restarted to read the new value.
    loaded_gateway_addr: Option<String>,
    /// Model tags pushed by `magpie.tag` while the current host runs:
    /// provider id → lowercase model id → tag. Cleared when the host starts
    /// again or stops, as the plugin's pushed tags last only while it runs.
    model_tags: HashMap<String, HashMap<String, String>>,
    /// When the host last handled work (started, enqueued or finished an RPC,
    /// enqueued a fetch, or received a host frame). Read by the idle monitor.
    last_activity: Option<Instant>,
    /// While set, the idle monitor must not stop the host: a two-step browser
    /// OAuth sign-in can wait for the user between `authorize` and `callback`.
    oauth_grace_until: Option<Instant>,
}

impl HostInner {
    fn new() -> Self {
        Self {
            process: None,
            generation: 0,
            crashes: 0,
            circuit_open: false,
            backoff_until: None,
            last_error: None,
            started_at: None,
            next_id: 1,
            pending: HashMap::new(),
            tools: Vec::new(),
            searches: Vec::new(),
            loaded_signature: None,
            loaded_gateway_addr: None,
            model_tags: HashMap::new(),
            last_activity: None,
            oauth_grace_until: None,
        }
    }

    fn note_activity(&mut self) {
        self.last_activity = Some(Instant::now());
    }

    /// Keep the tags a `tag` event named, as Magpie's `noteTags` does: a
    /// cleaned string (\"\" for none) overrides the listed tag, `None` gives
    /// the listed tag back, and both providers and models per provider are
    /// capped. Models keep their lowercase id so `ModelTag` lookup is case
    /// insensitive.
    fn note_model_tags(&mut self, provider: &str, tags: &[(String, Option<String>)]) {
        if provider.is_empty() || tags.is_empty() {
            return;
        }
        const TAG_PROVIDERS: usize = 200;
        const TAG_MODELS: usize = 1000;
        if !self.model_tags.contains_key(provider) && self.model_tags.len() >= TAG_PROVIDERS {
            return;
        }
        let map = self.model_tags.entry(provider.to_string()).or_default();
        for (model_id, tag) in tags {
            let key = model_id.trim().to_lowercase();
            if key.is_empty() {
                continue;
            }
            match tag {
                None => {
                    map.remove(&key);
                }
                Some(tag) => {
                    if !map.contains_key(&key) && map.len() >= TAG_MODELS {
                        continue;
                    }
                    map.insert(key, tag.clone());
                }
            }
        }
        if map.is_empty() {
            self.model_tags.remove(provider);
        }
    }

    fn allocate_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn stdin_sender(&self) -> Result<mpsc::UnboundedSender<String>, String> {
        self.process
            .as_ref()
            .filter(|process| process.alive.load(Ordering::SeqCst))
            .map(|process| process.stdin_tx.clone())
            .ok_or_else(|| "The plugin host is not running".to_string())
    }
}

/// Whether the host child is still alive. `try_wait` reaps an exited child.
fn host_process_running(inner: &mut HostInner) -> bool {
    match inner.process.as_mut() {
        Some(process) => {
            process.child.try_wait().ok().flatten().is_none()
                && process.alive.load(Ordering::SeqCst)
        }
        None => false,
    }
}

/// Atomically replace `path` with `content` (write a sibling temp file, then
/// rename), so a reader never sees a half-written JSON document.
fn write_text_atomically(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let unique = MODELS_DEV_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!("{file_name}.{}.{unique}.tmp", std::process::id()));
    if let Err(error) = std::fs::write(&tmp_path, content) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Failed to write {}: {error}", tmp_path.display()));
    }
    if let Err(error) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Failed to replace {}: {error}", path.display()));
    }
    Ok(())
}

/// Atomically write the plugin host's models.dev snapshot into `path`.
fn write_models_dev_snapshot(path: &Path, payload: &Value) -> Result<(), String> {
    let content = serde_json::to_string(payload)
        .map_err(|error| format!("Failed to serialize models.dev snapshot: {error}"))?;
    write_text_atomically(path, &content)
}

/// The `plugins.json` document Magpie's store would write for the installed
/// records: one entry per plugin, `off` only while disabled, `options` only
/// when non-empty. A local plugin's spec is its absolute path so plugins that
/// compare `path.resolve(spec)` against their own folder match it.
fn magpie_compat_plugins_document(db: &SqliteDbState, records: &[InstalledPluginRecord]) -> Value {
    let plugins: Vec<Value> = records
        .iter()
        .filter_map(|record| {
            let spec = if record.source_type == "local" && !record.local_path.trim().is_empty() {
                record.local_path.trim()
            } else {
                record.spec.trim()
            };
            if spec.is_empty() {
                return None;
            }
            let mut entry = serde_json::Map::new();
            entry.insert("spec".to_string(), Value::String(spec.to_string()));
            if !record.enabled {
                entry.insert("off".to_string(), Value::Bool(true));
            }
            let options = super::page_bridge::effective_runtime_options_for_plugin(db, record);
            if let Value::Object(options) = &options {
                if !options.is_empty() {
                    entry.insert("options".to_string(), Value::Object(options.clone()));
                }
            }
            if !record.installed_at.trim().is_empty() {
                entry.insert(
                    "addedAt".to_string(),
                    Value::String(record.installed_at.trim().to_string()),
                );
            }
            Some(Value::Object(entry))
        })
        .collect();
    json!({ "plugins": plugins })
}

/// Create Magpie's empty `library.json` skeleton when none exists yet; an
/// existing file (written by a plugin) is left untouched.
fn ensure_magpie_compat_library(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            if let Err(error) = file.write_all(MAGPIE_COMPAT_LIBRARY_SKELETON.as_bytes()) {
                drop(file);
                let _ = std::fs::remove_file(path);
                return Err(format!("Failed to write {}: {error}", path.display()));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(format!("Failed to create {}: {error}", path.display())),
    }
}

fn push_stderr_tail(tail: &StdMutex<VecDeque<String>>, text: &str) {
    let redacted = redact_secrets(text.trim());
    if redacted.is_empty() {
        return;
    }
    let mut line: String = redacted.chars().take(STDERR_TAIL_LINE_CHARS).collect();
    if redacted.chars().count() > STDERR_TAIL_LINE_CHARS {
        line.push('…');
    }
    let mut tail = tail.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    while tail.len() >= STDERR_TAIL_LINES {
        tail.pop_front();
    }
    tail.push_back(line);
}

/// The plugin provider host.
pub struct BunHost {
    db: SqliteDbState,
    paths: PluginPaths,
    bun: Arc<BunRuntime>,
    inner: Arc<Mutex<HostInner>>,
    start_lock: Mutex<()>,
    logs: Arc<RuntimeLogRing>,
    /// Whether any installed, enabled plugin declares asynchronous gateway
    /// hooks. The gateway consults this on every request, so it is cached and
    /// refreshed with the plugin list instead of reading the database.
    gateway_hooks_enabled: AtomicBool,
    /// `(provider, account, expires_at)` pairs already announced as an
    /// `ending` sign-in to gateway hooks, so a failed renewal does not spawn
    /// a notice on every background pass.
    notified_sign_in_ending: StdMutex<HashSet<(String, String, i64)>>,
    /// Whether the idle sleep monitor task has been spawned.
    idle_monitor_started: AtomicBool,
    /// Test-only override for `list_tools` / `run_tool`, so the MCP server can
    /// be exercised without starting a Bun process.
    #[cfg(test)]
    test_tools: StdMutex<Option<TestToolOverride>>,
}

#[cfg(test)]
struct TestToolOverride {
    tools: Vec<PluginToolSet>,
    result: Result<Value, String>,
}

impl BunHost {
    pub fn new(db: SqliteDbState, paths: PluginPaths, bun: Arc<BunRuntime>) -> Self {
        let gateway_hooks_enabled = AtomicBool::new(installed_gateway_hooks(&db));
        Self {
            db,
            paths,
            bun,
            inner: Arc::new(Mutex::new(HostInner::new())),
            start_lock: Mutex::new(()),
            logs: Arc::new(RuntimeLogRing::new()),
            gateway_hooks_enabled,
            notified_sign_in_ending: StdMutex::new(HashSet::new()),
            idle_monitor_started: AtomicBool::new(false),
            #[cfg(test)]
            test_tools: StdMutex::new(None),
        }
    }

    /// Test-only: make `list_tools` and `run_tool` answer without a Bun
    /// process. Passing `None` clears the override.
    #[cfg(test)]
    pub(crate) fn set_test_tools(
        &self,
        tools: Vec<PluginToolSet>,
        result: Result<Value, String>,
    ) {
        *self
            .test_tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(TestToolOverride { tools, result });
    }

    #[cfg(test)]
    pub(crate) fn clear_test_tools(&self) {
        *self
            .test_tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Every pushed model tag, by provider id and lowercase model id.
    pub async fn model_tags(&self) -> HashMap<String, HashMap<String, String>> {
        self.inner.lock().await.model_tags.clone()
    }

    // ---- asynchronous gateway hooks ---------------------------------------

    /// Whether some enabled plugin contributes `magpie.hooks`. A page-only,
    /// middleware-only or provider-only installation answers `false` with no
    /// database or process work.
    pub fn has_enabled_gateway_hooks(&self) -> bool {
        self.gateway_hooks_enabled.load(Ordering::Relaxed)
    }

    /// Re-read the installed plugin list after an install, removal, enable,
    /// disable or manifest refresh.
    pub fn refresh_gateway_hooks_flag(&self) {
        self.gateway_hooks_enabled
            .store(installed_gateway_hooks(&self.db), Ordering::Relaxed);
    }

    /// How long a gateway hook RPC may wait for the host to answer:
    /// `max(11 s, gatewayBudget + 1 s)`, mirroring Magpie's `gatewayWait`.
    ///
    /// The budget is computed from the enabled `magpie.hooks` packages'
    /// effective per-hook timeouts, using the same rule as `host.js`'s
    /// `gatewayTimeout` and `gatewayBudget`: the user's saved
    /// `options.gatewayTimeoutMs` (clamped to 100 ms–5 min), else the
    /// package's `magpie.options.gatewayTimeoutMs` (clamped to 100 ms–30 s),
    /// else 1 s; the hooks' timeouts summed within 2–10 s, or the longest
    /// one when that is longer.
    pub fn gateway_hooks_begin_timeout(&self) -> Duration {
        let timeouts_ms: Vec<u64> = store::list_installed_plugins(&self.db)
            .unwrap_or_default()
            .into_iter()
            .filter(|record| {
                record.enabled
                    && record.contributions.has_hooks
                    && !record.contributions.hooks_entry.trim().is_empty()
            })
            .map(|record| {
                let declared =
                    declared_gateway_options(&installer::plugin_target_path(&self.paths, &record));
                gateway_hook_timeout_ms(Some(&record.options), declared.as_ref())
            })
            .collect();
        let budget = gateway_budget_ms(&timeouts_ms);
        Duration::from_millis(budget.saturating_add(1_000)).max(GATEWAY_START_TIMEOUT)
    }

    async fn is_process_running(&self) -> bool {
        let mut inner = self.inner.lock().await;
        host_process_running(&mut inner)
    }

    /// Stop the Bun host when it has been idle past the configured threshold.
    ///
    /// Returns `true` only when this call actually stopped the process. The
    /// next plugin request starts the host again on demand.
    pub async fn maybe_stop_if_idle(&self) -> bool {
        self.maybe_stop_if_idle_at(Instant::now()).await
    }

    /// Idle check against an explicit clock, so tests can exercise the
    /// threshold without sleeping.
    pub(crate) async fn maybe_stop_if_idle_at(&self, now: Instant) -> bool {
        // Fast path before any SQLite read: a host that is not running must
        // never touch the database on the idle monitor's 30-second tick.
        if !self.is_process_running().await {
            return false;
        }
        let Some((_, threshold)) = self.idle_sleep_threshold().await else {
            return false;
        };
        if self.has_enabled_gateway_hooks() || self.has_enabled_page_service().unwrap_or(true) {
            return false;
        }
        if !self.idle_stop_ready(now, threshold).await {
            return false;
        }

        let _guard = self.start_lock.lock().await;
        // Re-check every gate under `start_lock`: a request, sign-in, hook
        // plugin or page service that appeared while this task waited for the
        // lock must cancel the stop.
        let Some((idle_minutes, threshold)) = self.idle_sleep_threshold().await else {
            return false;
        };
        if self.has_enabled_gateway_hooks() || self.has_enabled_page_service().unwrap_or(true) {
            return false;
        }
        let process = {
            let mut inner = self.inner.lock().await;
            if !host_process_running(&mut inner)
                || !inner.pending.is_empty()
                || inner.oauth_grace_until.is_some_and(|until| now < until)
                || !inner
                    .last_activity
                    .is_some_and(|at| now.saturating_duration_since(at) >= threshold)
            {
                return false;
            }
            inner.generation = inner.generation.wrapping_add(1);
            let process = inner.process.take();
            if let Some(process) = process.as_ref() {
                process.alive.store(false, Ordering::SeqCst);
            }
            inner.loaded_signature = None;
            inner.loaded_gateway_addr = None;
            inner.model_tags.clear();
            inner.started_at = None;
            inner.last_activity = None;
            inner.oauth_grace_until = None;
            process
        };
        if let Some(process) = process {
            process.terminate(HOST_PROCESS_EXIT_TIMEOUT).await;
        }
        log::info!("Plugin host stopped after {} min idle", idle_minutes);
        true
    }

    /// Read the idle sleep switch and threshold from the plugin settings.
    /// `None` means idle sleep is disabled or the settings could not be read.
    async fn idle_sleep_threshold(&self) -> Option<(u64, Duration)> {
        match store::get_plugin_settings(&self.db) {
            Ok(settings) if settings.host_idle_sleep_enabled => {
                let minutes =
                    normalize_host_idle_sleep_minutes(settings.host_idle_sleep_minutes);
                Some((minutes, Duration::from_secs(minutes.saturating_mul(60))))
            }
            Ok(_) => None,
            Err(error) => {
                log::warn!("Failed to read plugin settings for host idle sleep: {error}");
                None
            }
        }
    }

    async fn idle_stop_ready(&self, now: Instant, threshold: Duration) -> bool {
        let mut inner = self.inner.lock().await;
        host_process_running(&mut inner)
            && inner.pending.is_empty()
            && !inner.oauth_grace_until.is_some_and(|until| now < until)
            && inner
                .last_activity
                .is_some_and(|at| now.saturating_duration_since(at) >= threshold)
    }

    /// Start the background idle sleep monitor once per host.
    ///
    /// The loop checks every 30 seconds; `MissedTickBehavior::Skip` keeps a
    /// suspended machine from firing a burst of catch-up ticks, and the first
    /// immediate tick is skipped so the first check runs one interval later.
    pub fn start_idle_sleep_monitor(self: &Arc<Self>) {
        if self.idle_monitor_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let host = Arc::clone(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(IDLE_SLEEP_CHECK_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;
            loop {
                interval.tick().await;
                host.maybe_stop_if_idle().await;
            }
        });
    }

    /// The `MAGPIE_ADDR` a host process should be started with.
    ///
    /// The live listener wins: a page service must reach the port the gateway
    /// actually owns. A wildcard bind is rewritten to loopback because the
    /// plugin host runs on the same machine. With the gateway stopped, the
    /// persisted settings (including the isolated launcher's
    /// `AI_TOOLBOX_GATEWAY_PORT` override) predict the next start.
    fn effective_gateway_addr(&self) -> String {
        if let Some(addr) = super::running_gateway_addr() {
            return normalize_gateway_addr(addr);
        }
        let port =
            crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state(&self.db)
                .unwrap_or_else(|error| {
                    log::warn!(
                        "Failed to read gateway settings for MAGPIE_ADDR, using defaults: {error}"
                    );
                    crate::coding::proxy_gateway::types::ProxyGatewaySettings::default()
                })
                .listen_port;
        format!("127.0.0.1:{port}")
    }

    /// Refresh the read-only Magpie-layout config view before the host starts:
    /// `plugins.json` is derived from the installed plugin records, while
    /// `library.json` is created only when missing so plugin edits survive.
    fn materialize_magpie_compat_dir(&self) -> Result<(), String> {
        let records = store::list_installed_plugins(&self.db)?;
        let document = magpie_compat_plugins_document(&self.db, &records);
        let mut content = serde_json::to_string_pretty(&document)
            .map_err(|error| format!("Failed to serialize plugins.json: {error}"))?;
        content.push('\n');
        let dir = self.paths.magpie_compat_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("Failed to create {}: {error}", dir.display()))?;
        write_text_atomically(&self.paths.magpie_compat_plugins_path(), &content)?;
        ensure_magpie_compat_library(&self.paths.magpie_compat_library_path())?;
        Ok(())
    }

    /// The effective proxy URL for plugin fetches, or `None` for a direct
    /// connection. Follows the per-plugin "follow app proxy" switch and the
    /// app's Direct/System/Custom proxy settings, bridging SOCKS to HTTP the
    /// same way the rest of the app does.
    async fn resolve_plugin_host_proxy_url(&self) -> Option<String> {
        match store::get_plugin_settings(&self.db) {
            Ok(settings) if settings.follow_app_proxy => {}
            Ok(_) => return None,
            Err(error) => {
                log::warn!("Failed to read plugin settings for the plugin host proxy: {error}");
                return None;
            }
        }
        let (proxy_mode, proxy_url) =
            match crate::http_client::get_proxy_from_settings(&self.db).await {
                Ok(found) => found,
                Err(error) => {
                    log::warn!("Failed to read proxy settings for the plugin host: {error}");
                    return None;
                }
            };
        match crate::http_client::resolve_bun_proxy_url(proxy_mode, &proxy_url).await {
            Ok(resolved) => {
                let trimmed = resolved.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            Err(_) => {
                // The error may echo a proxy URL that carries credentials.
                log::warn!("Failed to resolve the proxy for the plugin host");
                None
            }
        }
    }

    /// Restart a running host when the gateway moved and an enabled plugin
    /// serves a page service.
    ///
    /// A page service reads `MAGPIE_ADDR` from the environment it was started
    /// with, so moving the gateway requires a fresh process. Provider-only
    /// plugins talk to the host through RPC and need no such refresh; a
    /// stopped host is left alone and reads the new value when it next starts.
    pub async fn restart_if_gateway_addr_changed(&self) -> Result<(), String> {
        let effective = self.effective_gateway_addr();
        let running_with_old_addr = {
            let mut inner = self.inner.lock().await;
            let running = match inner.process.as_mut() {
                Some(process) => {
                    process.child.try_wait().ok().flatten().is_none()
                        && process.alive.load(Ordering::SeqCst)
                }
                None => false,
            };
            running && inner.loaded_gateway_addr.as_deref() != Some(effective.as_str())
        };
        if !running_with_old_addr || !self.has_enabled_page_service()? {
            return Ok(());
        }
        self.drain_pending_before_restart(GRACEFUL_RESTART_DRAIN_TIMEOUT)
            .await;
        self.restart().await
    }

    /// Whether an enabled plugin declares a page service that may call the
    /// local gateway.
    fn has_enabled_page_service(&self) -> Result<bool, String> {
        Ok(store::list_installed_plugins(&self.db)?
            .into_iter()
            .any(|record| {
                record.enabled && record.pages.iter().any(|page| page.service_port.is_some())
            }))
    }

    /// Run `gatewayRequest` with `operation: "begin"`.
    ///
    /// Failure is fail-open: the gateway keeps its original request. Starting
    /// the host (including a first-run Bun download) deliberately happens
    /// outside the caller's hook budget; only the hook RPC itself is bounded,
    /// so a cold download is never cancelled by a request deadline.
    pub async fn gateway_request_begin(
        &self,
        params: Value,
        timeout: Duration,
    ) -> Result<Option<Value>, String> {
        let mut params = params;
        if let Some(object) = params.as_object_mut() {
            object.insert("operation".to_string(), json!("begin"));
        }
        self.ensure_running().await?;
        match self.send_call("gatewayRequest", params, timeout).await {
            Ok(value) if value.is_null() => Ok(None),
            Ok(value) => Ok(Some(value)),
            Err(error) => Err(error),
        }
    }

    /// Hand the completed exchange to `onResponse`. Best-effort: the caller
    /// runs this in the background and never waits for it.
    pub async fn gateway_request_finish(&self, run_id: &str, token: &str, response: Value) {
        let mut params = json!({
            "operation": "finish",
            "id": run_id,
            "token": token,
        });
        if let (Some(target), Value::Object(extra)) = (params.as_object_mut(), response) {
            for (key, value) in extra {
                target.insert(key, value);
            }
        }
        if let Err(error) = self
            .send_call("gatewayRequest", params, self.gateway_hooks_begin_timeout())
            .await
        {
            log::debug!("gateway response hook did not run: {error}");
        }
    }

    /// Tell enabled gateway hooks that a provider sign-in expired.
    ///
    /// Fire-and-forget: only the `state: "signed-out"` event is sent — never
    /// a token or credential — and no Bun process is started for a plugin set
    /// that contributes no hooks.
    pub async fn gateway_request_sign_in(&self, event: Value) {
        if !self.has_enabled_gateway_hooks() {
            return;
        }
        if !self.is_process_running().await {
            if let Err(error) = self.ensure_running().await {
                log::debug!("plugin host could not start for a sign-in notice: {error}");
                return;
            }
        }
        let params = json!({ "operation": "signIn", "event": event });
        if let Err(error) = self
            .send_call("gatewayRequest", params, self.gateway_hooks_begin_timeout())
            .await
        {
            log::debug!("gateway sign-in hook did not run: {error}");
        }
    }

    /// Release an abandoned run (streaming reply, early failure or error).
    pub async fn gateway_request_close(&self, run_id: &str, token: &str) {
        let params = json!({
            "operation": "close",
            "id": run_id,
            "token": token,
        });
        if !self.is_process_running().await {
            return;
        }
        if let Err(error) = self
            .send_call("gatewayRequest", params, GATEWAY_NOTIFY_TIMEOUT)
            .await
        {
            log::debug!("gateway hook run could not be closed: {error}");
        }
    }

    /// Whether the plugin host process is currently alive. Checking this
    /// never starts Bun.
    pub async fn is_running(&self) -> bool {
        self.is_process_running().await
    }

    /// Hook diagnostics from an already running host. Opening Settings must
    /// never start Bun just to display them.
    pub async fn gateway_states(&self) -> Result<Value, String> {
        if !self.is_process_running().await {
            return Ok(json!({}));
        }
        self.send_call("gatewayStates", json!({}), GATEWAY_STATES_TIMEOUT)
            .await
    }

    // ---- lifecycle ---------------------------------------------------------

    pub async fn ensure_running(&self) -> Result<(), String> {
        let _guard = self.start_lock.lock().await;
        self.start_locked().await
    }

    async fn start_locked(&self) -> Result<(), String> {
        {
            let mut inner = self.inner.lock().await;
            let running = match inner.process.as_mut() {
                Some(process) => {
                    process.child.try_wait().ok().flatten().is_none()
                        && process.alive.load(Ordering::SeqCst)
                }
                None => false,
            };
            if running {
                // A request that found the host already running is activity
                // too; the idle monitor re-checks this timestamp under
                // `start_lock` before it may stop the process.
                inner.note_activity();
                return Ok(());
            }
            if inner.circuit_open {
                return Err(format!(
                    "The plugin host crashed {MAX_CONSECUTIVE_CRASHES} times in a row; restart it from the plugins settings"
                ));
            }
            if let Some(until) = inner.backoff_until {
                let now = Instant::now();
                if now < until {
                    let remaining = (until - now).as_millis().max(1);
                    return Err(format!(
                        "The plugin host is restarting; retry in {remaining} ms"
                    ));
                }
            }
            // Any process still here is dead or being replaced; bump the
            // generation so its reader cannot report a second crash.
            inner.generation = inner.generation.wrapping_add(1);
            inner.process = None;
            inner.loaded_signature = None;
            inner.loaded_gateway_addr = None;
            inner.model_tags.clear();
            inner.backoff_until = None;
            inner.last_activity = None;
            inner.oauth_grace_until = None;
        }

        let bun = self.bun.ensure().await?;
        self.paths.ensure_dirs()?;
        self.materialize_magpie_compat_dir()?;
        let runtime_files = assets::materialize(&self.paths.runtime_host_dir())?;
        let host_paths = assets::RuntimeHostPaths::new(&self.paths.runtime_host_dir());
        log::info!(
            "starting plugin host with Bun {} ({} files)",
            bun.version,
            runtime_files.files.len()
        );

        let items = self.host_plugin_items()?;
        let options = provider_options_map(&self.db);
        let signature = json!({ "plugins": items.clone(), "options": options.clone() });
        let init_params = self.init_params(&host_paths.pi, items, options);
        // A page service asks the gateway where it lives through this value;
        // it must be captured when the process starts, not read per call.
        let gateway_addr = self.effective_gateway_addr();
        let proxy_url = self.resolve_plugin_host_proxy_url().await;
        let gateway_host_token = super::gateway_host_token();

        let mut command = tokio::process::Command::new(&bun.path);
        command
            .arg("run")
            .arg("--preload")
            .arg(&host_paths.opens)
            .arg(&host_paths.host)
            .current_dir(self.paths.magpie_compat_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_remove("BUN_OPTIONS")
            .env_remove("NODE_OPTIONS")
            // Bun reads plain *_PROXY once and applies it to every fetch; the
            // host's per-fetch proxy selection reads MAGPIE_*_PROXY instead.
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("NO_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy")
            .env_remove("no_proxy")
            .env_remove("MAGPIE_HTTP_PROXY")
            .env_remove("MAGPIE_HTTPS_PROXY")
            .env_remove("MAGPIE_ALL_PROXY")
            .env_remove("MAGPIE_NO_PROXY")
            .env_remove("MAGPIE_EXE")
            .env_remove("MAGPIE_KEY")
            .env_remove("MAGPIE_LOCAL_KEY")
            .env("DO_NOT_TRACK", "1")
            // Where a plugin's host code may keep persistent data.
            .env("AI_TOOLBOX_PLUGINS_DATA_DIR", self.paths.data_dir())
            // The local gateway a page service calls back into.
            .env("MAGPIE_ADDR", &gateway_addr)
            // A page service may reach it while plugin API key auth is on.
            // The host removes this from its environment before plugins load.
            .env("AI_TOOLBOX_GATEWAY_HOST_TOKEN", gateway_host_token)
            // Magpie-compatible names for plugins that read them; opens.js
            // captures and removes them before any plugin code runs.
            .env("MAGPIE_KEY", gateway_host_token)
            .env("MAGPIE_LOCAL_KEY", gateway_host_token);
        if let Ok(exe) = std::env::current_exe() {
            command.env("MAGPIE_EXE", exe);
        }
        if let Some(proxy_url) = proxy_url.as_deref() {
            command
                .env("MAGPIE_HTTP_PROXY", proxy_url)
                .env("MAGPIE_HTTPS_PROXY", proxy_url)
                .env("MAGPIE_ALL_PROXY", proxy_url);
        }
        if let Some(no_proxy) = std::env::var("NO_PROXY")
            .ok()
            .or_else(|| std::env::var("no_proxy").ok())
            .filter(|value| !value.trim().is_empty())
        {
            command.env("MAGPIE_NO_PROXY", no_proxy);
        }
        apply_create_no_window_tokio(&mut command);
        // Own the whole process tree before the host starts: on Unix the host
        // leads its own process group, on Windows it is tied to a Job Object.
        proc_tree::configure_command(&mut command);

        let mut child = command.spawn().map_err(|error| {
            format!(
                "Failed to start the plugin host with '{}': {error}",
                bun.path
            )
        })?;
        let tree = proc_tree::attach(&child);
        let pid = child.id().unwrap_or(0);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Plugin host stdin was not captured".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Plugin host stdout was not captured".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Plugin host stderr was not captured".to_string())?;

        let (stdin_tx, stdin_rx) = mpsc::unbounded_channel();
        let alive = Arc::new(AtomicBool::new(true));
        let stderr_tail = Arc::new(StdMutex::new(VecDeque::new()));
        let generation = {
            let inner = self.inner.lock().await;
            inner.generation
        };

        {
            let mut inner = self.inner.lock().await;
            inner.process = Some(HostProcess {
                child,
                tree,
                pid,
                stdin_tx,
                generation,
                alive: alive.clone(),
                stderr_tail: stderr_tail.clone(),
                stdin_task: None,
                stdout_task: None,
                stderr_task: None,
            });
            inner.started_at = Some(chrono::Local::now().to_rfc3339());
            inner.last_error = None;
            inner.loaded_gateway_addr = Some(gateway_addr);
        }

        let stdin_task = tokio::spawn(write_stdin(
            stdin,
            stdin_rx,
            self.inner.clone(),
            self.logs.clone(),
            generation,
        ));
        let stdout_task = tokio::spawn(read_stdout(
            stdout,
            self.inner.clone(),
            self.logs.clone(),
            generation,
        ));
        let stderr_task = tokio::spawn(read_stderr(stderr, self.logs.clone(), stderr_tail));
        {
            let mut inner = self.inner.lock().await;
            if let Some(process) = inner.process.as_mut() {
                if process.generation == generation {
                    process.stdin_task = Some(stdin_task);
                    process.stdout_task = Some(stdout_task);
                    process.stderr_task = Some(stderr_task);
                } else {
                    stdin_task.abort();
                    stdout_task.abort();
                    stderr_task.abort();
                }
            } else {
                stdin_task.abort();
                stdout_task.abort();
                stderr_task.abort();
            }
        }

        if !alive.load(Ordering::SeqCst) {
            // The reader already recorded the exit and its backoff.
            return Err("The plugin host exited immediately after starting".to_string());
        }

        match self.send_call("init", init_params, INIT_TIMEOUT).await {
            Ok(result) => {
                let plugins = result
                    .get("plugins")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let mut inner = self.inner.lock().await;
                let (tool_sets, search_sets, errors) =
                    collect_loaded_plugin_sets(plugins, &inner.tools, &inner.searches);
                for (spec, error) in &errors {
                    self.logs
                        .push("event", "error", &format!("{spec}: {error}"));
                }
                inner.tools = tool_sets;
                inner.searches = search_sets;
                inner.loaded_signature = Some(signature);
                inner.crashes = 0;
                inner.note_activity();
                Ok(())
            }
            Err(error) => {
                self.stop_with_error(&error).await;
                Err(error)
            }
        }
    }

    fn host_plugin_items_with_fingerprints(&self) -> Result<(Vec<Value>, Vec<Value>), String> {
        let records = store::list_installed_plugins(&self.db)?;
        let mut items = Vec::new();
        let mut fingerprints = Vec::new();
        for record in records {
            // The Bun host loads a provider entry, an asynchronous gateway
            // hook, or a plugin whose `runner: "host"` task may be called. A
            // pure rquickjs middleware, a page or a panel has nothing to load
            // here and must never start Bun. Including a host-task package
            // only prepares the item: nothing starts Bun until `runTask`.
            if !record.enabled
                || !(record.has_provider_entry
                    || record.contributions.has_hooks
                    || record.has_host_tasks())
            {
                continue;
            }
            if record.is_page_only() && !record.has_host_tasks() {
                continue;
            }
            let target = installer::plugin_target_path(&self.paths, &record);
            if !target.exists() {
                self.logs.push(
                    "event",
                    "warn",
                    &format!("{} is installed but its files are missing", record.spec),
                );
                continue;
            }
            let mut item = json!({
                "spec": record.spec,
                "target": target.to_string_lossy(),
                "options": super::page_bridge::effective_runtime_options_for_plugin(&self.db, &record),
                "path": record.source_type == "local",
            });
            let mut hooks_path_resolved: Option<String> = None;
            if record.contributions.has_hooks {
                match gateway_entry_path(&target, &record.contributions.hooks_entry) {
                    Ok(hooks_path) => {
                        item["gateway"] = Value::String(hooks_path.clone());
                        hooks_path_resolved = Some(hooks_path);
                    }
                    Err(error) => {
                        self.logs
                            .push("event", "warn", &format!("{}: {error}", record.spec));
                        // A hook-only item without its gateway file would make
                        // `host.js` reject the package as "no OpenCode plugin
                        // function", so leave it out entirely.
                        if !record.has_provider_entry {
                            continue;
                        }
                    }
                }
            }
            fingerprints.push(plugin_content_fingerprint(
                &record,
                &target,
                hooks_path_resolved.as_deref(),
            ));
            items.push(item);
        }
        Ok((items, fingerprints))
    }

    pub(crate) fn host_plugin_items(&self) -> Result<Vec<Value>, String> {
        self.host_plugin_items_with_fingerprints()
            .map(|(items, _)| items)
    }

    /// The `modelsDevPath` the host should read the models.dev catalog from.
    ///
    /// The app-data cache maintained by `free_models` wins while it exists so
    /// catalog refreshes reach the host without a restart. Before that file is
    /// written (first isolated start or tests), an atomic snapshot of the
    /// effective catalog is seeded under the plugin cache directory.
    fn resolve_models_dev_path(&self) -> String {
        self.resolve_models_dev_path_with_cache(
            crate::coding::open_code::free_models::get_models_cache_path(),
        )
    }

    /// Resolve the `modelsDevPath` against an explicit app-data cache path.
    ///
    /// Tests pass `None` or a temporary file so they do not depend on the
    /// process-wide `free_models` cache directory.
    fn resolve_models_dev_path_with_cache(&self, cache_path: Option<PathBuf>) -> String {
        if let Some(cache_path) = cache_path.filter(|path| path.is_file()) {
            return cache_path.to_string_lossy().to_string();
        }
        let snapshot_path = self
            .paths
            .root()
            .join("cache")
            .join(MODELS_DEV_SNAPSHOT_FILE_NAME);
        if snapshot_path.is_file() {
            return snapshot_path.to_string_lossy().to_string();
        }
        let Some(catalog) =
            crate::coding::open_code::free_models::load_effective_models_dev_catalog()
        else {
            log::warn!("No models.dev catalog is available; the plugin host will run without one");
            return String::new();
        };
        let payload = json!({ "providers": catalog.providers });
        match write_models_dev_snapshot(&snapshot_path, &payload) {
            Ok(()) => snapshot_path.to_string_lossy().to_string(),
            Err(error) => {
                log::warn!(
                    "Failed to write the plugin host models.dev snapshot to {}: {error}",
                    snapshot_path.display()
                );
                String::new()
            }
        }
    }

    fn init_params(&self, pi_path: &PathBuf, items: Vec<Value>, options: Value) -> Value {
        json!({
            "authPath": self.paths.auth_path().to_string_lossy(),
            "modelsDevPath": self.resolve_models_dev_path(),
            "piPath": pi_path.to_string_lossy(),
            // Magpie plugins treat `directory` as the config root that holds
            // plugins.json and library.json. The npm/GitHub package workspace
            // is handed separately so module resolution stays on packages/.
            "directory": self.paths.magpie_compat_dir().to_string_lossy(),
            "packagesDir": self.paths.packages_dir().to_string_lossy(),
            "config": {},
            "prefer": {},
            "options": options,
            "plugins": items,
            "lineMax": MAX_WIRE_LINE,
            "loadMillis": 15_000,
            "listMillis": 15_000,
            "heavy": {
                "mb": 2048,
                "afterMillis": 60_000,
                "everyMillis": 60_000,
            },
        })
    }

    async fn stop_with_error(&self, error: &str) {
        let process = {
            let mut inner = self.inner.lock().await;
            inner.generation = inner.generation.wrapping_add(1);
            let process = inner.process.take();
            if let Some(process) = process.as_ref() {
                process.alive.store(false, Ordering::SeqCst);
            }
            inner.loaded_signature = None;
            inner.loaded_gateway_addr = None;
            inner.model_tags.clear();
            inner.last_activity = None;
            inner.oauth_grace_until = None;
            inner.last_error = Some(error.to_string());
            // A start that fails during `init` is as unusable as a crash; count
            // it so an always-failing plugin set cannot retry forever.
            inner.crashes = inner.crashes.saturating_add(1);
            match next_backoff(inner.crashes) {
                Some(backoff) => inner.backoff_until = Some(Instant::now() + backoff),
                None => inner.circuit_open = true,
            }
            for (_, pending) in inner.pending.drain() {
                pending.fail(error);
            }
            process
        };
        if let Some(process) = process {
            process.terminate(HOST_PROCESS_EXIT_TIMEOUT).await;
        }
    }

    /// Kill the host and start it again. Used after plugin changes and by the
    /// settings pane.
    pub async fn restart(&self) -> Result<(), String> {
        self.refresh_gateway_hooks_flag();
        let _guard = self.start_lock.lock().await;
        let old_process = {
            let mut inner = self.inner.lock().await;
            inner.generation = inner.generation.wrapping_add(1);
            let old_process = inner.process.take();
            if let Some(process) = old_process.as_ref() {
                process.alive.store(false, Ordering::SeqCst);
            }
            for (_, pending) in inner.pending.drain() {
                pending.fail("The plugin host was restarted");
            }
            inner.loaded_signature = None;
            inner.loaded_gateway_addr = None;
            inner.model_tags.clear();
            inner.crashes = 0;
            inner.circuit_open = false;
            inner.backoff_until = None;
            inner.last_error = None;
            inner.started_at = None;
            inner.last_activity = None;
            inner.oauth_grace_until = None;
            old_process
        };
        // Wait for the old process tree to exit and let go of its files and
        // ports (a page service binds a fixed port) before the replacement
        // starts. Dropping the handle only requests a kill.
        if let Some(process) = old_process {
            process.terminate(HOST_PROCESS_EXIT_TIMEOUT).await;
        }
        self.start_locked().await
    }

    /// The exact `{ plugins, fingerprints, options }` signature the host would
    /// load now. Including each plugin's `version`, `updatedAt` and entry file
    /// stamps ensures npm updates and local edits trigger a restart even when
    /// the package directory path stays identical.
    fn desired_host_signature(&self) -> Result<(Vec<Value>, Value), String> {
        let (items, fingerprints) = self.host_plugin_items_with_fingerprints()?;
        let options = provider_options_map(&self.db);
        let signature = json!({
            "plugins": items.clone(),
            "fingerprints": fingerprints,
            "options": options,
        });
        Ok((items, signature))
    }

    /// Wait until no host request is pending, or until `max_wait` expires.
    ///
    /// A plugin change should not interrupt an in-flight stream, but the wait
    /// is deliberately bounded: a stream that never ends must not lock the
    /// management operation that is trying to apply the change.
    async fn drain_pending_before_restart(&self, max_wait: Duration) {
        let deadline = Instant::now() + max_wait;
        loop {
            if self.inner.lock().await.pending.is_empty() {
                return;
            }
            if Instant::now() >= deadline {
                log::warn!(
                    "Plugin host still has pending requests after the {} ms drain window; \
                     restarting anyway",
                    max_wait.as_millis()
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Stop the Bun host ahead of a backup restore.
    ///
    /// Restoring `plugins/packages` fails on Windows while the host process
    /// holds plugin files open, so restore stops the runtime first. This never
    /// starts an empty replacement; the next plugin request lazily starts a
    /// fresh host from the restored records.
    pub async fn stop_for_restore(&self) {
        self.stop_idle().await;
    }

    /// Stop the Bun host and wait for it (and its child processes) to exit so
    /// the files of a plugin being uninstalled are no longer held open. The
    /// next request lazily starts a host from the remaining records.
    pub async fn stop_for_plugin_removal(&self) {
        self.stop_idle().await;
    }

    /// Close a running host without starting an empty replacement, waiting
    /// (bounded) for its process tree to exit.
    async fn stop_idle(&self) {
        let _guard = self.start_lock.lock().await;
        let process = {
            let mut inner = self.inner.lock().await;
            inner.generation = inner.generation.wrapping_add(1);
            let process = inner.process.take();
            if let Some(process) = process.as_ref() {
                process.alive.store(false, Ordering::SeqCst);
            }
            inner.loaded_signature = None;
            inner.loaded_gateway_addr = None;
            inner.model_tags.clear();
            inner.started_at = None;
            inner.last_activity = None;
            inner.oauth_grace_until = None;
            for (_, pending) in inner.pending.drain() {
                pending.fail("The plugin host was stopped");
            }
            process
        };
        if let Some(process) = process {
            process.terminate(HOST_PROCESS_EXIT_TIMEOUT).await;
        }
    }

    /// Restart only when the running host would actually load a different
    /// plugin set.
    ///
    /// A pure reader / agent / rquickjs middleware / page / panel change never
    /// appears in the `{ plugins, options }` payload, so the running host is
    /// left untouched and every in-flight stream keeps flowing. Installing a
    /// plugin must also not pay for a Bun download or start a host nobody
    /// asked for: a stopped host returns immediately.
    pub async fn notify_plugins_changed(&self) -> Result<(), String> {
        self.notify_plugins_changed_inner(false).await
    }

    /// Like [`Self::notify_plugins_changed`], but always drains and restarts a
    /// running host when it serves at least one Bun plugin (used by explicit
    /// full reloads where transitive local module files may have been edited).
    pub async fn notify_plugins_changed_force(&self) -> Result<(), String> {
        self.notify_plugins_changed_inner(true).await
    }

    async fn notify_plugins_changed_inner(&self, force_restart: bool) -> Result<(), String> {
        // The cached hooks flag belongs to the plugin list, not the process.
        self.refresh_gateway_hooks_flag();
        let running = {
            let inner = self.inner.lock().await;
            inner
                .process
                .as_ref()
                .is_some_and(|process| process.alive.load(Ordering::SeqCst))
        };
        if !running {
            return Ok(());
        }
        let (items, signature) = self.desired_host_signature()?;
        let unchanged = {
            let inner = self.inner.lock().await;
            inner.loaded_signature.as_ref() == Some(&signature)
        };
        if unchanged && !(force_restart && !items.is_empty()) {
            return Ok(());
        }
        self.drain_pending_before_restart(GRACEFUL_RESTART_DRAIN_TIMEOUT)
            .await;
        if items.is_empty() {
            // Nothing the host could serve remains; do not start an empty one.
            self.stop_idle().await;
            Ok(())
        } else {
            self.restart().await
        }
    }

    pub async fn status(&self) -> BunHostStatus {
        let mut inner = self.inner.lock().await;
        let mut running = false;
        let mut pid = None;
        if let Some(process) = inner.process.as_mut() {
            let exited = process.child.try_wait().ok().flatten();
            if exited.is_none() && process.alive.load(Ordering::SeqCst) {
                running = true;
                pid = Some(process.pid);
            }
        }
        let retry_in_millis = inner
            .backoff_until
            .map(|until| until.saturating_duration_since(Instant::now()).as_millis() as u64)
            .unwrap_or(0);
        BunHostStatus {
            running,
            pid,
            pending_requests: inner.pending.len(),
            crashes: inner.crashes,
            circuit_open: inner.circuit_open,
            retry_in_millis,
            last_error: inner.last_error.clone(),
            started_at: inner.started_at.clone(),
            log_entries: self.logs.len(),
        }
    }

    // ---- RPC ---------------------------------------------------------------

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.call_with_timeout(method, params, RPC_TIMEOUT).await
    }

    /// Call one RPC with an explicit timeout.
    ///
    /// Scheduled tasks bound the host by their own `timeoutSecs`, which may be
    /// shorter or longer than [`RPC_TIMEOUT`]; everything else keeps using
    /// [`Self::call`].
    pub async fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.ensure_running().await?;
        self.send_call(method, params, timeout).await
    }

    /// Run one plugin-declared scheduled task inside the Bun host.
    ///
    /// Only a due `runner: "host"` task calls this, so a package that just
    /// declares sandbox/event tasks never starts Bun. The host bounds the run
    /// itself with `timeout_ms`; the RPC budget leaves room for that reply.
    pub async fn run_task(
        &self,
        spec: &str,
        task_id: &str,
        ctx: Value,
        proxy: &str,
        timeout_ms: u64,
        abort: Arc<AtomicBool>,
        abort_notify: Arc<Notify>,
    ) -> Result<Value, String> {
        self.ensure_running().await?;
        let rpc_timeout = Duration::from_millis(timeout_ms.saturating_add(5_000));
        self.send_call_inner(
            "runTask",
            json!({
                "spec": spec,
                "taskId": task_id,
                "ctx": ctx,
                "proxy": proxy,
                "ms": timeout_ms,
            }),
            rpc_timeout,
            Some((abort, abort_notify)),
        )
        .await
    }

    async fn send_call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.send_call_inner(method, params, timeout, None).await
    }

    async fn send_call_inner(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        abort: Option<(Arc<AtomicBool>, Arc<Notify>)>,
    ) -> Result<Value, String> {
        if abort
            .as_ref()
            .is_some_and(|(flag, _)| flag.load(Ordering::SeqCst))
        {
            return Err("The task was stopped".to_string());
        }
        let (id, receiver, stdin_tx) = {
            let mut inner = self.inner.lock().await;
            let stdin_tx = inner.stdin_sender()?;
            let id = inner.allocate_id();
            let (tx, rx) = oneshot::channel();
            inner.pending.insert(
                id,
                Pending::Call {
                    method: method.to_string(),
                    tx,
                },
            );
            inner.note_activity();
            (id, rx, stdin_tx)
        };

        if stdin_tx.send(encode_request(id, method, &params)).is_err() {
            let mut inner = self.inner.lock().await;
            inner.pending.remove(&id);
            inner.note_activity();
            return Err("The plugin host stopped before the request was sent".to_string());
        }

        let wait = tokio::time::timeout(timeout, receiver);
        tokio::pin!(wait);
        let result = match abort.as_ref() {
            None => wait.await,
            Some((flag, notify)) => loop {
                if flag.load(Ordering::SeqCst) {
                    let mut inner = self.inner.lock().await;
                    inner.pending.remove(&id);
                    inner.note_activity();
                    drop(inner);
                    let _ = stdin_tx.send(encode_abort(id));
                    return Err("The task was stopped".to_string());
                }
                tokio::select! {
                    result = &mut wait => break result,
                    _ = notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            },
        };
        let outcome = match result {
            Ok(Ok(value)) => value,
            Ok(Err(_)) => Err(format!("The plugin host dropped the '{method}' request")),
            Err(_) => {
                let mut inner = self.inner.lock().await;
                inner.pending.remove(&id);
                inner.note_activity();
                drop(inner);
                let _ = stdin_tx.send(encode_abort(id));
                if abort
                    .as_ref()
                    .is_some_and(|(flag, _)| flag.load(Ordering::SeqCst))
                {
                    Err("The task was stopped".to_string())
                } else {
                    Err(format!(
                        "The plugin host did not answer '{method}' within {} seconds",
                        timeout.as_secs()
                    ))
                }
            }
        };
        self.inner.lock().await.note_activity();
        outcome
    }

    // ---- streaming fetch ---------------------------------------------------

    pub async fn fetch(&self, params: Value) -> Result<PluginFetchResponse, String> {
        self.ensure_running().await?;

        let (id, head_rx, chunk_rx, chunk_tx, stdin_tx, finished) = {
            let mut inner = self.inner.lock().await;
            let stdin_tx = inner.stdin_sender()?;
            let id = inner.allocate_id();
            let (head_tx, head_rx) = oneshot::channel();
            let (chunk_tx, chunk_rx) = mpsc::channel(CHUNK_QUEUE);
            let finished = Arc::new(AtomicBool::new(false));
            inner.pending.insert(
                id,
                Pending::Head {
                    method: "fetch".to_string(),
                    tx: head_tx,
                    chunk_tx: chunk_tx.clone(),
                    finished: finished.clone(),
                    wire_request: None,
                },
            );
            inner.note_activity();
            (id, head_rx, chunk_rx, chunk_tx, stdin_tx, finished)
        };
        drop(chunk_tx);

        let mut params = params;
        if let Some(object) = params.as_object_mut() {
            object.insert("window".to_string(), json!(STREAM_WINDOW));
        }
        if stdin_tx.send(encode_request(id, "fetch", &params)).is_err() {
            let mut inner = self.inner.lock().await;
            inner.pending.remove(&id);
            inner.note_activity();
            return Err("The plugin host stopped before the fetch was sent".to_string());
        }

        let abort_guard =
            FetchAbort::new(id, stdin_tx.clone(), finished.clone(), self.inner.clone());
        let reply = match tokio::time::timeout(FETCH_HEAD_TIMEOUT, head_rx).await {
            Ok(Ok(Ok(reply))) => reply,
            Ok(Ok(Err(error))) => {
                self.inner.lock().await.pending.remove(&id);
                return Err(error);
            }
            Ok(Err(_)) => {
                self.inner.lock().await.pending.remove(&id);
                return Err("The plugin host dropped the fetch".to_string());
            }
            Err(_) => {
                self.inner.lock().await.pending.remove(&id);
                return Err(format!(
                    "The plugin host did not answer the fetch within {} seconds",
                    FETCH_HEAD_TIMEOUT.as_secs()
                ));
            }
        };
        // The body owns the abort from here on.
        abort_guard.disarm();

        let body = Box::pin(FetchBodyStream::new(
            id,
            chunk_rx,
            stdin_tx,
            finished,
            self.inner.clone(),
        ));
        Ok(PluginFetchResponse {
            status: reply.head.status,
            headers: reply.head.headers,
            body,
            wire_request: reply.wire_request,
        })
    }

    // ---- plugin tools -------------------------------------------------------

    /// Whether any enabled plugin contributes host code at all. A page-only
    /// or middleware-only installation must never start Bun just to list
    /// tools it cannot have.
    fn has_enabled_provider_plugin(&self) -> Result<bool, String> {
        Ok(store::list_installed_plugins(&self.db)?
            .into_iter()
            .any(|record| record.enabled && record.has_provider_entry))
    }

    /// The tools the enabled provider plugins give, as cached from the host's
    /// `init` reply. Returns an empty list without starting Bun when no
    /// provider plugin is enabled.
    pub async fn list_tools(&self) -> Result<Vec<PluginToolSet>, String> {
        #[cfg(test)]
        if let Some(override_tools) = self
            .test_tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            return Ok(override_tools.tools.clone());
        }
        if !self.has_enabled_provider_plugin()? {
            return Ok(Vec::new());
        }
        let running = {
            let inner = self.inner.lock().await;
            inner
                .process
                .as_ref()
                .is_some_and(|process| process.alive.load(Ordering::SeqCst))
        };
        if !running {
            self.ensure_running().await?;
        }
        Ok(self.inner.lock().await.tools.clone())
    }

    /// Run one plugin tool in the host. The host itself bounds the run with
    /// `timeout_ms`; this call only has to outlive it.
    pub async fn run_tool(
        &self,
        spec: &str,
        name: &str,
        args: Value,
        timeout_ms: u64,
        agent: Option<&str>,
    ) -> Result<Value, String> {
        #[cfg(test)]
        if let Some(override_tools) = self
            .test_tools
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            return override_tools.result.clone();
        }
        let reads_skills = {
            let inner = self.inner.lock().await;
            inner
                .tools
                .iter()
                .any(|set| set.spec == spec && set.reads_skills)
        };
        let (skills, skills_error) = if reads_skills {
            match self.collect_tool_skills().await {
                Ok(list) => (Value::Array(list), String::new()),
                Err(error) => (Value::Null, error),
            }
        } else {
            (Value::Null, String::new())
        };
        let rpc_timeout = Duration::from_millis(timeout_ms.saturating_add(5_000));
        self.call_with_timeout(
            "tool",
            json!({
                "spec": spec,
                "name": name,
                "args": args,
                "ms": timeout_ms,
                "agent": agent.unwrap_or(""),
                "skills": skills,
                "skillsError": skills_error,
            }),
            rpc_timeout,
        )
        .await
    }

    // ---- plugin web search / page read --------------------------------------

    /// Whether any enabled plugin contributes host code that `host.js` loads.
    /// Listing search APIs must never start Bun when nothing can declare one.
    fn has_enabled_host_plugin(&self) -> Result<bool, String> {
        Ok(store::list_installed_plugins(&self.db)?
            .into_iter()
            .any(|record| {
                record.enabled
                    && (record.has_provider_entry
                        || record.contributions.has_hooks
                        || record.has_host_tasks())
                    && !(record.is_page_only() && !record.has_host_tasks())
            }))
    }

    /// The search APIs the enabled plugins' `search` hooks declare, as cached
    /// from the host's `init` reply (where `host.js::searchList` reported
    /// them). Returns an empty list without starting Bun when no enabled host
    /// plugin exists.
    pub async fn list_searches(&self) -> Result<Vec<PluginSearchSet>, String> {
        if !self.has_enabled_host_plugin()? {
            return Ok(Vec::new());
        }
        let running = {
            let inner = self.inner.lock().await;
            inner
                .process
                .as_ref()
                .is_some_and(|process| process.alive.load(Ordering::SeqCst))
        };
        if !running {
            self.ensure_running().await?;
        }
        Ok(self.inner.lock().await.searches.clone())
    }

    /// Run one plugin search entry through the host's `search` RPC
    /// (`host.js::runSearch`). `timeout_ms` bounds the hook inside the host;
    /// the RPC keeps a small slack beyond it so the host's own timeout wins.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_search(
        &self,
        spec: &str,
        search_id: &str,
        query: &str,
        count: usize,
        key: &str,
        url: &str,
        account: Option<&str>,
        timeout_ms: u64,
    ) -> Result<PluginSearchReply, String> {
        let mut params = json!({
            "spec": spec,
            "id": search_id,
            "query": query,
            "count": count,
            "key": key,
            "url": url,
            "ms": timeout_ms.max(1),
        });
        if let Some(account) = account.map(str::trim).filter(|account| !account.is_empty()) {
            params["account"] = Value::String(account.to_string());
        }
        let rpc_timeout = Duration::from_millis(timeout_ms.saturating_add(5_000));
        let value = self
            .call_with_timeout("search", params, rpc_timeout)
            .await?;
        parse_search_reply(&value)
    }

    /// Run one plugin search entry's `read` hook through the host's `read` RPC
    /// (`host.js::runRead`).
    #[allow(clippy::too_many_arguments)]
    pub async fn run_read(
        &self,
        spec: &str,
        search_id: &str,
        page_url: &str,
        key: &str,
        url: &str,
        account: Option<&str>,
        timeout_ms: u64,
    ) -> Result<PluginReadReply, String> {
        let mut params = json!({
            "spec": spec,
            "id": search_id,
            "page": page_url,
            "key": key,
            "url": url,
            "ms": timeout_ms.max(1),
        });
        if let Some(account) = account.map(str::trim).filter(|account| !account.is_empty()) {
            params["account"] = Value::String(account.to_string());
        }
        let rpc_timeout = Duration::from_millis(timeout_ms.saturating_add(5_000));
        let value = self.call_with_timeout("read", params, rpc_timeout).await?;
        parse_read_reply(&value)
    }

    /// The central Skills library given to tools whose package asked for
    /// `skills:read`: a read-only list of `{name, description, source, manual,
    /// file}`. Only `SKILL.md` files inside the central repo are listed, so
    /// the host's `ctx.readSkill(name)` can only open those files.
    async fn collect_tool_skills(&self) -> Result<Vec<Value>, String> {
        use crate::coding::skills::{central_repo, frontmatter, skill_store};

        let central = central_repo::resolve_central_repo_path_without_app(&self.db)?;
        if !central.exists() {
            return Ok(Vec::new());
        }
        let central_canonical = std::fs::canonicalize(&central)
            .map_err(|error| format!("Failed to resolve the skills directory: {error}"))?;
        let skills = skill_store::get_managed_skills(&self.db).await?;
        let mut listed = Vec::new();
        for skill in skills {
            if !skill.management_enabled {
                continue;
            }
            let name = skill.name.trim();
            if name.is_empty() {
                continue;
            }
            let folder =
                central_repo::resolve_skill_central_path(&skill.central_path, &central);
            let Ok(folder_canonical) = std::fs::canonicalize(&folder) else {
                continue;
            };
            if !folder_canonical.starts_with(&central_canonical) {
                continue;
            }
            let Ok(file_canonical) = std::fs::canonicalize(folder_canonical.join("SKILL.md"))
            else {
                continue;
            };
            if !file_canonical.starts_with(&central_canonical) || !file_canonical.is_file() {
                continue;
            }
            let (_, description) = frontmatter::parse_skill_md_frontmatter(&file_canonical);
            listed.push(json!({
                "name": name,
                "description": description.unwrap_or_default(),
                "source": skill.source_type,
                "manual": false,
                "file": display_path(&file_canonical),
            }));
        }
        Ok(listed)
    }

    // ---- provider-specific helpers ----------------------------------------

    /// List the providers the enabled provider plugins declare. Returns an
    /// empty array without downloading Bun or starting an empty host process
    /// when no provider plugin is enabled.
    pub async fn providers(&self, params: Value) -> Result<Value, String> {
        if !self.has_enabled_provider_plugin()? {
            return Ok(json!([]));
        }
        self.call("providers", params).await
    }

    /// Ask the host for one account's `auth.loader()` options (`baseURL`,
    /// `apiKey`, `headers` and whether it supplies a custom `fetch`).
    pub async fn load_provider_options(&self, params: Value) -> Result<Value, String> {
        self.call("load", params).await
    }

    pub async fn login_prompt(&self, params: Value) -> Result<Value, String> {
        self.call("prompt", params).await
    }

    pub async fn validate(&self, params: Value) -> Result<Value, String> {
        self.call("validate", params).await
    }

    pub async fn authorize(&self, params: Value) -> Result<Value, String> {
        let result = self.call("authorize", params).await?;
        // A browser sign-in can pause between `authorize` and `callback` while
        // the user finishes the vendor page; keep the idle monitor away.
        self.inner.lock().await.oauth_grace_until = Some(Instant::now() + OAUTH_SIGN_IN_GRACE);
        Ok(result)
    }

    pub async fn callback(&self, params: Value) -> Result<Value, String> {
        let result = self.call("callback", params).await;
        self.inner.lock().await.oauth_grace_until = None;
        result
    }

    pub async fn api_key(&self, params: Value) -> Result<Value, String> {
        self.call("apiKey", params).await
    }

    pub async fn import_files(&self, params: Value) -> Result<Value, String> {
        self.call("importFiles", params).await
    }

    pub async fn sign_out(&self, params: Value) -> Result<Value, String> {
        self.call("signOut", params).await
    }

    /// Drop what the host cached of one account's sign-in (its loader and
    /// auth), so the next request re-reads `plugin-auth.json`. This never
    /// restarts the Bun process.
    pub async fn reload_account(
        &self,
        provider: &str,
        account: Option<&str>,
    ) -> Result<(), String> {
        self.call(
            "reload",
            json!({ "provider": provider, "account": account }),
        )
        .await
        .map(|_| ())
    }

    pub async fn usage(&self, params: Value) -> Result<Value, String> {
        self.call("usage", params).await
    }

    /// Run one card action the provider declared (`auth.action`).
    pub async fn action(&self, params: Value) -> Result<Value, String> {
        self.call("action", params).await
    }

    pub async fn checkin(&self, params: Value) -> Result<Value, String> {
        let result = self.call("checkin", params).await?;
        Ok(normalize_checkin_result(result, chrono::Utc::now()))
    }

    /// Renew one OAuth account if it is due (`keepSignedIn`). The host itself
    /// honours the plugin's `auth.keepAlive !== false` and does nothing when
    /// the token is not near expiry.
    ///
    /// A due sign-in that did not renew is announced to gateway hooks as
    /// `state: "ending"` with its `endsAt`, once per token expiry.
    pub async fn keep_signed_in(self: &Arc<Self>, params: Value) -> Result<Value, String> {
        let result = self.call("keepSignedIn", params.clone()).await?;
        self.announce_sign_in_ending(&params, &result);
        Ok(result)
    }

    fn announce_sign_in_ending(self: &Arc<Self>, params: &Value, result: &Value) {
        let due = result.get("due").and_then(Value::as_bool).unwrap_or(false);
        let renewed = result
            .get("renewed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let gone = result.get("gone").and_then(Value::as_bool).unwrap_or(false);
        if !due || renewed || gone || !self.has_enabled_gateway_hooks() {
            return;
        }
        let Some(provider) = params.get("provider").and_then(Value::as_str) else {
            return;
        };
        let requested_account = params
            .get("account")
            .and_then(Value::as_str)
            .unwrap_or("");
        let accounts = match auth::list_accounts(&self.db, &self.paths) {
            Ok(accounts) => accounts,
            Err(error) => {
                log::debug!("could not read accounts for sign-in ending notice: {error}");
                return;
            }
        };
        let account_key = if requested_account.trim().is_empty() {
            provider.to_string()
        } else {
            requested_account.trim().to_string()
        };
        let Some(account) = accounts
            .iter()
            .find(|account| account.account == account_key && account.provider == provider)
        else {
            return;
        };
        let Some(expires_at) = account.expires_at.filter(|expires| *expires > 0) else {
            return;
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        if expires_at <= now_ms {
            return;
        }
        {
            let mut notified = self
                .notified_sign_in_ending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !notified.insert((
                provider.to_string(),
                account.account.clone(),
                expires_at,
            )) {
                return;
            }
            // One expiry per account is remembered; an older token's entry is
            // dropped once a newer expiry is announced.
            notified.retain(|(known_provider, known_account, known_expires)| {
                !(known_provider == provider
                    && known_account == &account.account
                    && *known_expires != expires_at)
            });
        }
        let provider_name = store::list_installed_plugins(&self.db)
            .ok()
            .and_then(|records| {
                records.into_iter().find_map(|record| {
                    if !record.providers.iter().any(|id| id == provider) {
                        return None;
                    }
                    let display = record.display_name.trim();
                    if !display.is_empty() {
                        Some(display.to_string())
                    } else {
                        let package = record.package_name.trim();
                        (!package.is_empty()).then(|| package.to_string())
                    }
                })
            })
            .unwrap_or_else(|| provider.to_string());
        let label = [&account.display_name, &account.email, &account.user]
            .into_iter()
            .map(|text| text.trim())
            .find(|text| !text.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| account.account.clone());
        let ends_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(expires_at)
            .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
            .unwrap_or_default();
        if ends_at.is_empty() {
            return;
        }
        let event = json!({
            "provider": provider,
            "providerName": provider_name,
            "account": label,
            "state": "ending",
            "endsAt": ends_at,
        });
        let host = Arc::clone(self);
        tokio::spawn(async move {
            host.gateway_request_sign_in(event).await;
        });
    }

    pub async fn check(&self, params: Value) -> Result<Value, String> {
        self.call("check", params).await
    }

    /// Abort every sign-in step currently waiting. Returns how many were
    /// cancelled.
    pub async fn abort_signin(&self) -> usize {
        let mut inner = self.inner.lock().await;
        inner.oauth_grace_until = None;
        let ids: Vec<u64> = inner
            .pending
            .iter()
            .filter(|(_, pending)| SIGNIN_METHODS.contains(&pending.method()))
            .map(|(id, _)| *id)
            .collect();
        if ids.is_empty() {
            return 0;
        }
        let stdin_tx = inner
            .process
            .as_ref()
            .map(|process| process.stdin_tx.clone());
        for id in &ids {
            if let Some(stdin_tx) = &stdin_tx {
                let _ = stdin_tx.send(encode_abort(*id));
            }
            if let Some(pending) = inner.pending.remove(id) {
                pending.fail("The sign-in was cancelled");
            }
        }
        ids.len()
    }

    /// Push the current provider options to a running host without a
    /// restart: the plugin reads them on its next request. A host that is
    /// not running already reads them from the database at `init`.
    pub async fn set_provider_options(&self, options: Value) -> Result<(), String> {
        let running = {
            let inner = self.inner.lock().await;
            inner
                .process
                .as_ref()
                .is_some_and(|process| process.alive.load(Ordering::SeqCst))
        };
        if !running {
            return Ok(());
        }
        self.call("setProviderOptions", json!({ "options": options }))
            .await
            .map(|_| ())
    }

    // ---- logs --------------------------------------------------------------

    pub fn logs(&self, limit: usize) -> Vec<RuntimeLogEntry> {
        self.logs.snapshot(limit.clamp(1, LOG_CAPACITY))
    }

    /// Record a host-level message without starting the Bun process.
    pub fn record_log(&self, source: &str, level: &str, message: &str) {
        self.logs.push(source, level, message);
    }

    pub fn clear_logs(&self) {
        self.logs.clear();
    }
}

/// Whether the installed plugin list currently has an enabled package that
/// contributes asynchronous gateway hooks.
fn installed_gateway_hooks(db: &SqliteDbState) -> bool {
    store::list_installed_plugins(db)
        .map(|records| {
            records.iter().any(|record| {
                record.enabled
                    && record.contributions.has_hooks
                    && !record.contributions.hooks_entry.trim().is_empty()
            })
        })
        .unwrap_or(false)
}

/// A whole JSON number, as JavaScript's `Number.isInteger` takes it.
fn whole_number(value: Option<&Value>) -> Option<f64> {
    let number = value?.as_f64()?;
    (number.is_finite() && number.fract() == 0.0).then_some(number)
}

/// One hook's timeout in milliseconds, mirroring `host.js::gatewayTimeout`
/// and Magpie's `gateway.go`: the user's saved `gatewayTimeoutMs` clamped to
/// 100 ms–5 min, else the package's declared `magpie.options.gatewayTimeoutMs`
/// clamped to 100 ms–30 s, else 1 s.
fn gateway_hook_timeout_ms(options: Option<&Value>, declared_options: Option<&Value>) -> u64 {
    let own = whole_number(options.and_then(|value| value.get("gatewayTimeoutMs")));
    let (most, ms) = match own {
        Some(ms) => (GATEWAY_HOOK_MOST_MS, Some(ms)),
        None => (
            GATEWAY_HOOK_DECLARED_MOST_MS,
            whole_number(declared_options.and_then(|value| value.get("gatewayTimeoutMs"))),
        ),
    };
    match ms {
        Some(ms) => ms.clamp(GATEWAY_HOOK_LEAST_MS, most) as u64,
        None => GATEWAY_HOOK_DEFAULT_MS,
    }
}

/// The hook chain's budget in milliseconds, mirroring `host.js::gatewayBudget`
/// and Magpie's `gateway.go`: the timeouts summed within 2–10 s, or the
/// longest one when that is longer.
fn gateway_budget_ms(timeouts_ms: &[u64]) -> u64 {
    let sum = timeouts_ms
        .iter()
        .fold(0u64, |sum, timeout| sum.saturating_add(*timeout));
    let chain = sum.clamp(2_000, 10_000);
    timeouts_ms
        .iter()
        .copied()
        .fold(chain, u64::max)
}

/// A package's `magpie.options` block from `<target>/package.json`, when the
/// target is a directory with one. A single hook file has none.
fn declared_gateway_options(target: &Path) -> Option<Value> {
    if !target.is_dir() {
        return None;
    }
    let bytes = std::fs::read(target.join("package.json")).ok()?;
    let package: Value = serde_json::from_slice(&bytes).ok()?;
    package
        .get("magpie")?
        .get("options")
        .filter(|options| options.is_object())
        .cloned()
}

/// The absolute file `host.js` imports as a plugin's `gateway` entry.
///
/// A single-file hooks plugin is its own target; a package resolves
/// `magpie.hooks` inside its folder, refusing paths that leave it.
fn gateway_entry_path(target: &Path, hooks_entry: &str) -> Result<String, String> {
    let path = if target.is_file() {
        std::fs::canonicalize(target).map_err(|error| {
            format!(
                "Failed to resolve the hooks file '{}': {error}",
                target.display()
            )
        })?
    } else {
        installer::resolve_hooks_entry(target, hooks_entry)?
    };
    Ok(path.to_string_lossy().to_string())
}

/// Delay before the next automatic start, or `None` when the consecutive
/// crash count opens the circuit.
fn next_backoff(crashes: u32) -> Option<Duration> {
    if crashes >= MAX_CONSECUTIVE_CRASHES {
        return None;
    }
    let index = (crashes.saturating_sub(1) as usize).min(BACKOFF_SECONDS.len() - 1);
    Some(Duration::from_secs(BACKOFF_SECONDS[index]))
}

/// One plugin's `init` entry as a tool set: its `tools` array (name,
/// description and the JSON Schema `host.js` calls `schema`). Entries with
/// no tool are dropped so they never reach the MCP server.
fn parse_plugin_tool_set(plugin: &Value) -> Option<PluginToolSet> {
    let spec = plugin.get("spec").and_then(Value::as_str)?.trim();
    if spec.is_empty() {
        return None;
    }
    let tools = plugin
        .get("tools")?
        .as_array()?
        .iter()
        .filter_map(|tool| {
            let name = tool.get("name").and_then(Value::as_str)?.trim();
            if name.is_empty() {
                return None;
            }
            let description = tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let parameters = tool
                .get("schema")
                .filter(|schema| schema.is_object())
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            Some(PluginToolDef {
                name: name.to_string(),
                description: description.to_string(),
                parameters,
            })
        })
        .collect::<Vec<_>>();
    if tools.is_empty() {
        return None;
    }
    Some(PluginToolSet {
        spec: spec.to_string(),
        tools,
        reads_skills: plugin
            .get("readsSkills")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// One plugin's `init` entry as a search set: the `searches` array
/// `host.js::searchList` attached (`id`, `name`, `keysURL`, `keyOptional`,
/// `needURL`, `auth`, `searches`, `reads`, `defaultFallbackOnly`,
/// `defaultModes`, `readPriority`). Entries without an id are dropped.
fn parse_plugin_search_set(plugin: &Value) -> Option<PluginSearchSet> {
    let spec = plugin.get("spec").and_then(Value::as_str)?.trim();
    if spec.is_empty() {
        return None;
    }
    let searches = plugin
        .get("searches")?
        .as_array()?
        .iter()
        .filter_map(|search| {
            let id = search.get("id").and_then(Value::as_str)?.trim();
            if id.is_empty() {
                return None;
            }
            let name = search
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            Some(PluginSearchDef {
                id: id.to_string(),
                name: name.to_string(),
                keys_url: search
                    .get("keysURL")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                key_optional: search
                    .get("keyOptional")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                no_key: search
                    .get("noKey")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                need_url: search
                    .get("needURL")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                auth: search
                    .get("auth")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                // Older hosts/listings omit `searches`: default to true so a
                // normal search entry keeps working.
                searches: search
                    .get("searches")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                reads: search.get("reads").and_then(Value::as_bool).unwrap_or(false),
                default_fallback_only: search
                    .get("defaultFallbackOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                default_modes: search
                    .get("defaultModes")
                    .and_then(Value::as_array)
                    .map(|modes| {
                        modes
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|mode| !mode.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                read_priority: search
                    .get("readPriority")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect::<Vec<_>>();
    if searches.is_empty() {
        return None;
    }
    Some(PluginSearchSet {
        spec: spec.to_string(),
        searches,
    })
}

/// Parse the host's `init` `plugins` list into tool and search sets.
///
/// `keepNoted` (mirroring Magpie's `search.go` / `tools.go`): a plugin whose
/// entry carries a non-empty `error` keeps whatever it gave the last time it
/// loaded, so one failed load does not make its search APIs and tools vanish.
/// A plugin that loaded successfully drops what it no longer exports, and a
/// plugin that is disabled or uninstalled is no longer in the list at all.
/// Returns the load errors for logging as `(spec, error)` pairs.
fn collect_loaded_plugin_sets(
    plugins: &[Value],
    previous_tools: &[PluginToolSet],
    previous_searches: &[PluginSearchSet],
) -> (
    Vec<PluginToolSet>,
    Vec<PluginSearchSet>,
    Vec<(String, String)>,
) {
    let mut tool_sets = Vec::new();
    let mut search_sets = Vec::new();
    let mut errors = Vec::new();
    let mut errored_specs: HashSet<String> = HashSet::new();
    for plugin in plugins {
        let spec = plugin
            .get("spec")
            .and_then(Value::as_str)
            .unwrap_or("plugin");
        if let Some(error) = plugin.get("error").and_then(Value::as_str) {
            errors.push((spec.to_string(), error.to_string()));
            let trimmed = spec.trim();
            if !trimmed.is_empty() {
                errored_specs.insert(trimmed.to_string());
            }
            continue;
        }
        if let Some(tool_set) = parse_plugin_tool_set(plugin) {
            tool_sets.push(tool_set);
        }
        if let Some(search_set) = parse_plugin_search_set(plugin) {
            search_sets.push(search_set);
        }
    }
    for spec in errored_specs {
        if !tool_sets.iter().any(|set| set.spec == spec) {
            if let Some(previous) = previous_tools.iter().find(|set| set.spec == spec) {
                tool_sets.push(previous.clone());
            }
        }
        if !search_sets.iter().any(|set| set.spec == spec) {
            if let Some(previous) = previous_searches.iter().find(|set| set.spec == spec) {
                search_sets.push(previous.clone());
            }
        }
    }
    (tool_sets, search_sets, errors)
}

/// Parse the host's answer to a `search` RPC: `{pages: [...]}` or the refusal
/// `{status, error, retryAfter}` produced by `host.js::searchHook`.
fn parse_search_refusal(value: &Value) -> Option<PluginSearchReply> {
    let status = value.get("status").and_then(Value::as_u64).unwrap_or(0);
    if status == 0 {
        return None;
    }
    let error = value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let retry_after = value
        .get("retryAfter")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let message = if retry_after.is_empty() {
        error
    } else if error.is_empty() {
        format!("retry after {retry_after}")
    } else {
        format!("{error} (retry after {retry_after})")
    };
    Some(PluginSearchReply::Refused {
        status: status.min(u16::MAX as u64) as u16,
        error: message,
    })
}

fn parse_search_reply(value: &Value) -> Result<PluginSearchReply, String> {
    if let Some(refusal) = parse_search_refusal(value) {
        return Ok(refusal);
    }
    let Some(pages) = value.get("pages").and_then(Value::as_array) else {
        return Err("The plugin search reply has no pages".to_string());
    };
    let text_field = |page: &Value, field: &str| {
        page.get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let pages = pages
        .iter()
        .map(|page| PluginSearchPage {
            title: text_field(page, "title"),
            url: text_field(page, "url"),
            text: text_field(page, "text"),
            age: text_field(page, "age"),
        })
        .collect();
    Ok(PluginSearchReply::Pages(pages))
}

fn parse_read_reply(value: &Value) -> Result<PluginReadReply, String> {
    if let Some(PluginSearchReply::Refused { status, error }) = parse_search_refusal(value) {
        return Ok(PluginReadReply::Refused { status, error });
    }
    let Some(page) = value.get("page").filter(|page| page.is_object()) else {
        return Err("The plugin read reply has no page".to_string());
    };
    let text_field = |field: &str| {
        page.get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Ok(PluginReadReply::Page(PluginReadPage {
        title: text_field("title"),
        url: text_field("url"),
        text: text_field("text"),
    }))
}

fn provider_options_map(db: &SqliteDbState) -> Value {
    let mut map = serde_json::Map::new();
    for option in store::list_provider_options(db).unwrap_or_default() {
        map.insert(option.provider_id, option.options);
    }
    Value::Object(map)
}

/// The loopback form of a gateway listen address.
///
/// A wildcard bind (`0.0.0.0` / `::`) reaches the same listener at loopback;
/// a plugin page service runs on this machine, so it always uses that form.
fn normalize_gateway_addr(addr: std::net::SocketAddr) -> String {
    let port = addr.port();
    match addr.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => format!("127.0.0.1:{port}"),
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => format!("127.0.0.1:{port}"),
        std::net::IpAddr::V6(ip) => format!("[{ip}]:{port}"),
        std::net::IpAddr::V4(ip) => format!("{ip}:{port}"),
    }
}

// ---- reader / writer -------------------------------------------------------

async fn write_stdin(
    mut stdin: ChildStdin,
    mut receiver: mpsc::UnboundedReceiver<String>,
    state: Arc<Mutex<HostInner>>,
    logs: Arc<RuntimeLogRing>,
    generation: u64,
) {
    while let Some(line) = receiver.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() {
            break;
        }
        if stdin.flush().await.is_err() {
            break;
        }
    }
    on_process_gone(&state, &logs, generation, "stdin closed").await;
}

async fn read_stdout(
    stdout: ChildStdout,
    state: Arc<Mutex<HostInner>>,
    logs: Arc<RuntimeLogRing>,
    generation: u64,
) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        match read_bounded_line(&mut reader, &mut line).await {
            Ok(Some(())) => {
                let text = String::from_utf8_lossy(&line);
                handle_host_line(&text, &state, &logs).await;
                line.clear();
            }
            Ok(None) => break,
            Err(error) => {
                logs.push("stdout", "error", &error);
                break;
            }
        }
    }
    on_process_gone(&state, &logs, generation, "stdout closed").await;
}

async fn read_stderr(
    stderr: tokio::process::ChildStderr,
    logs: Arc<RuntimeLogRing>,
    tail: Arc<StdMutex<VecDeque<String>>>,
) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        match read_bounded_line(&mut reader, &mut line).await {
            Ok(Some(())) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end();
                if !text.is_empty() {
                    logs.push("stderr", "info", text);
                    push_stderr_tail(&tail, text);
                    log::debug!("plugin host stderr: {}", redact_secrets(text));
                }
                line.clear();
            }
            Ok(None) => break,
            Err(error) => {
                logs.push("stderr", "error", &error);
                push_stderr_tail(&tail, &error);
                break;
            }
        }
    }
    // A closed stderr alone is not a crash; the stdout reader decides.
}

/// Read one newline-terminated line without letting a host that never writes
/// a newline grow the buffer without bound.
async fn read_bounded_line(
    reader: &mut BufReader<impl tokio::io::AsyncRead + Unpin>,
    line: &mut Vec<u8>,
) -> Result<Option<()>, String> {
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|error| format!("Failed to read plugin host output: {error}"))?;
        if available.is_empty() {
            return Ok(None);
        }
        match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                line.extend_from_slice(&available[..=index]);
                reader.consume(index + 1);
                if line.len() > MAX_WIRE_LINE {
                    return Err(format!(
                        "Plugin host wrote a line longer than {MAX_WIRE_LINE} bytes"
                    ));
                }
                return Ok(Some(()));
            }
            None => {
                line.extend_from_slice(available);
                let consumed = available.len();
                reader.consume(consumed);
                if line.len() > MAX_WIRE_LINE {
                    return Err(format!(
                        "Plugin host wrote a line longer than {MAX_WIRE_LINE} bytes"
                    ));
                }
            }
        }
    }
}

async fn handle_host_line(line: &str, state: &Arc<Mutex<HostInner>>, logs: &Arc<RuntimeLogRing>) {
    match parse_host_line(line) {
        HostMessage::Response { id, result } => {
            let pending = {
                let mut inner = state.lock().await;
                inner.note_activity();
                inner.pending.remove(&id)
            };
            match pending {
                Some(Pending::Call { tx, .. }) => {
                    let _ = tx.send(Ok(result));
                }
                Some(Pending::Stream {
                    chunk_tx, finished, ..
                }) => {
                    finished.store(true, Ordering::SeqCst);
                    drop(chunk_tx);
                }
                Some(Pending::Head { tx, .. }) => {
                    let _ = tx.send(Err(
                        "The plugin host finished a fetch without sending a head".to_string(),
                    ));
                }
                None => {}
            }
        }
        HostMessage::Failure { id, message } => {
            let pending = {
                let mut inner = state.lock().await;
                inner.note_activity();
                inner.pending.remove(&id)
            };
            if let Some(pending) = pending {
                pending.fail(&message);
            }
        }
        HostMessage::WireRequest { id, request } => {
            let mut inner = state.lock().await;
            inner.note_activity();
            // The frame is only useful between the fetch request and its
            // head; anything else (an aborted request, a late frame) is
            // dropped rather than failing the fetch.
            if let Some(Pending::Head { wire_request, .. }) = inner.pending.get_mut(&id) {
                *wire_request = Some(request);
            }
        }
        HostMessage::Head { id, head } => {
            let mut inner = state.lock().await;
            inner.note_activity();
            let pending = inner.pending.remove(&id);
            match pending {
                Some(Pending::Head {
                    method,
                    tx,
                    chunk_tx,
                    finished,
                    wire_request,
                }) => {
                    inner.pending.insert(
                        id,
                        Pending::Stream {
                            method,
                            chunk_tx,
                            finished,
                        },
                    );
                    drop(inner);
                    let _ = tx.send(Ok(FetchHeadReply { head, wire_request }));
                }
                Some(other) => {
                    drop(inner);
                    other.fail("The plugin host sent a head for a non-fetch request");
                }
                None => {}
            }
        }
        HostMessage::Chunk { id, data } => {
            let mut inner = state.lock().await;
            inner.note_activity();
            if let Some(Pending::Stream { chunk_tx, .. }) = inner.pending.get(&id) {
                if chunk_tx.try_send(Ok(Bytes::from(data))).is_err() {
                    // Should be impossible: the credit window bounds the host
                    // to far fewer frames than the queue holds. Failing the
                    // stream loudly is better than silently truncating it.
                    if let Some(pending) = inner.pending.remove(&id) {
                        pending.fail("The fetch body queue overflowed");
                    }
                }
            }
        }
        HostMessage::Event(event) => {
            let mut inner = state.lock().await;
            inner.note_activity();
            if let HostEvent::Other { kind } = &event {
                if kind == "tag" {
                    if let Some((provider, tags)) = parse_model_tag_event(line) {
                        inner.note_model_tags(&provider, &tags);
                    }
                }
            }
            drop(inner);
            handle_host_event(event, logs);
        }
        HostMessage::Invalid(message) => {
            logs.push("protocol", "warn", &message);
        }
    }
}

/// A canonicalized path without Windows' `\\?\` verbatim prefix, so the
/// Bun host can open it like any ordinary path.
fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return rest.replace('\\', "/");
        }
    }
    text.to_string()
}

/// `checkin` results: `action_required` stands until the next Beijing day
/// (as `captcha` does), so when the plugin gave no `until` it gets the next
/// Beijing midnight. Without it the background pass would ask again on every
/// tick, since it only knows the outcomes it was written with.
fn normalize_checkin_result(result: Value, now: chrono::DateTime<chrono::Utc>) -> Value {
    let mut result = result;
    let Some(object) = result.as_object_mut() else {
        return result;
    };
    let outcome = object.get("outcome").and_then(Value::as_str).unwrap_or("");
    if outcome != "action_required" {
        return result;
    }
    let has_until = object
        .get("until")
        .and_then(Value::as_str)
        .is_some_and(|until| !until.trim().is_empty());
    if has_until {
        return result;
    }
    if let Some(until) = next_beijing_midnight_rfc3339(now) {
        object.insert("until".to_string(), Value::String(until));
    }
    result
}

/// RFC 3339 of the next midnight in Beijing (UTC+8), the day boundary the
/// plugin check-in schedule uses.
fn next_beijing_midnight_rfc3339(now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    use chrono::{FixedOffset, TimeZone};
    let zone = FixedOffset::east_opt(8 * 3600)?;
    let next_date = now.with_timezone(&zone).date_naive().succ_opt()?;
    let midnight = zone
        .from_local_datetime(&next_date.and_hms_opt(0, 0, 0)?)
        .single()?;
    Some(midnight.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
}

/// Decode a `tag` event's provider and pushed tags from its raw line.
/// `protocol.rs` discards unknown event payloads, so the line is read again
/// here: `tags` maps model ids to a cleaned string (or null to drop the push).
fn parse_model_tag_event(line: &str) -> Option<(String, Vec<(String, Option<String>)>)> {
    let value: Value = serde_json::from_str(line).ok()?;
    let provider = value.get("provider").and_then(Value::as_str)?;
    let object = value.get("tags").and_then(Value::as_object)?;
    let mut tags = Vec::with_capacity(object.len());
    for (model_id, tag) in object {
        match tag {
            Value::Null => tags.push((model_id.clone(), None)),
            Value::String(text) => tags.push((model_id.clone(), Some(text.clone()))),
            _ => {}
        }
    }
    Some((provider.to_string(), tags))
}

fn handle_host_event(event: HostEvent, logs: &Arc<RuntimeLogRing>) {
    match event {
        HostEvent::Log { level, message } => logs.push("event", &level, &message),
        HostEvent::Toast { level, message } => {
            logs.push("toast", &level, &format!("toast: {message}"))
        }
        HostEvent::Auth { provider, account } => logs.push(
            "event",
            "info",
            &format!("auth changed: {provider} {account}"),
        ),
        HostEvent::SignIn {
            provider,
            account,
            said,
        } => logs.push(
            "event",
            "warn",
            &format!("sign-in {said}: {provider} {account}"),
        ),
        HostEvent::Heavy { count } => {
            logs.push("event", "warn", &format!("plugin host holds {count} MiB"))
        }
        HostEvent::Other { kind } => logs.push("event", "debug", &format!("event: {kind}")),
    }
}

async fn on_process_gone(
    state: &Arc<Mutex<HostInner>>,
    logs: &Arc<RuntimeLogRing>,
    generation: u64,
    reason: &str,
) {
    let mut inner = state.lock().await;
    let was_alive = match inner.process.as_ref() {
        Some(process) if process.generation == generation => {
            process.alive.swap(false, Ordering::SeqCst)
        }
        _ => return,
    };
    // Both the stdout reader and the stdin writer may report the same exit;
    // only the first report counts as a crash.
    if !was_alive || inner.generation != generation {
        return;
    }
    // The host's pipes closed or it exited on its own. Its children may still
    // be running unref'd in the same job / process group; reclaim them now
    // and stop tracking the tree so the later drop cannot signal a recycled
    // process-group id.
    if let Some(process) = inner.process.as_mut() {
        if process.generation == generation {
            process.tree.kill();
            process.tree.disarm();
        }
    }
    let exit = inner
        .process
        .as_mut()
        .and_then(|process| process.child.try_wait().ok().flatten());
    let stderr_tail = inner
        .process
        .as_ref()
        .filter(|process| process.generation == generation)
        .map(|process| {
            process
                .stderr_tail
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    inner.crashes = inner.crashes.saturating_add(1);
    let mut message = match exit {
        Some(status) => format!("plugin host exited ({status})"),
        None => format!("plugin host stopped: {reason}"),
    };
    if !stderr_tail.is_empty() {
        message.push_str("; stderr: ");
        message.push_str(&stderr_tail.join(" | "));
    }
    logs.push("process", "error", &message);
    inner.last_error = Some(message.clone());
    inner.loaded_signature = None;
    inner.model_tags.clear();
    match next_backoff(inner.crashes) {
        Some(backoff) => inner.backoff_until = Some(Instant::now() + backoff),
        None => {
            inner.circuit_open = true;
            logs.push(
                "process",
                "error",
                &format!(
                    "plugin host crashed {MAX_CONSECUTIVE_CRASHES} times in a row; stopping retries"
                ),
            );
        }
    }
    for (_, pending) in inner.pending.drain() {
        pending.fail(&message);
    }
}

// ---- redaction -------------------------------------------------------------

struct RedactionRule {
    pattern: Regex,
    replacement: &'static str,
}

fn redaction_rules() -> &'static [RedactionRule] {
    static RULES: OnceLock<Vec<RedactionRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        [
            (
                r#"(?i)(authorization\s*:\s*bearer\s+)[^\s"',}]+"#,
                "$1***",
            ),
            (
                r#"(?i)("(?:access|refresh|api[_-]?key|secret|password|token|key)"\s*:\s*")[^"]*(")"#,
                "$1***$2",
            ),
            (
                r"(?i)\b(sk-|ghp_|github_pat_|xox[abp]-)[A-Za-z0-9_-]{8,}",
                "$1***",
            ),
            (
                r#"(?i)\b(api[_-]?key|access[_-]?token|refresh[_-]?token|secret|password)\s*[:=]\s*[^\s,;"'}]+"#,
                "$1=***",
            ),
        ]
        .into_iter()
        .filter_map(|(pattern, replacement)| {
            Regex::new(pattern)
                .ok()
                .map(|pattern| RedactionRule {
                    pattern,
                    replacement,
                })
        })
        .collect()
    })
}

pub fn redact_secrets(text: &str) -> String {
    let mut redacted = text.to_string();
    for rule in redaction_rules() {
        redacted = rule
            .pattern
            .replace_all(&redacted, rule.replacement)
            .into_owned();
    }
    redacted
}

fn file_stamp(path: &std::path::Path) -> Value {
    let Ok(meta) = std::fs::metadata(path) else {
        return Value::Null;
    };
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().to_string())
        .unwrap_or_default();
    json!([meta.len(), mtime_nanos])
}

/// Content fingerprint for one Bun-hosted plugin so npm updates and local file
/// edits invalidate `loaded_signature` even when `target` keeps the same path.
fn plugin_content_fingerprint(
    record: &crate::plugins::types::InstalledPluginRecord,
    target: &std::path::Path,
    hooks_path: Option<&str>,
) -> Value {
    let entry_stamp = if target.is_file() {
        file_stamp(target)
    } else {
        let pkg_path = target.join("package.json");
        let pkg_stamp = file_stamp(&pkg_path);
        let main_stamp = std::fs::read_to_string(&pkg_path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|pkg| pkg.get("main").and_then(Value::as_str).map(str::to_string))
            .map(|main| file_stamp(&target.join(main)))
            .unwrap_or(Value::Null);
        let fallback_stamps: Vec<Value> = ["index.js", "index.mjs", "index.ts", "dist/index.js"]
            .into_iter()
            .map(|rel| file_stamp(&target.join(rel)))
            .collect();
        json!({
            "packageJson": pkg_stamp,
            "main": main_stamp,
            "fallbacks": fallback_stamps,
        })
    };
    json!({
        "id": record.id,
        "version": record.version,
        "updatedAt": record.updated_at,
        "entry": entry_stamp,
        "hooks": hooks_path.map(|path| file_stamp(std::path::Path::new(path))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tasks::types::TaskRunner;
    use crate::plugins::types::{InstalledPluginRecord, PluginTaskManifest};

    fn test_host() -> (tempfile::TempDir, BunHost) {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path());
        let bun = Arc::new(BunRuntime::new(db.clone(), paths.clone()));
        (root, BunHost::new(db, paths, bun))
    }

    #[test]
    fn magpie_addr_normalizes_wildcard_binds_to_loopback() {
        assert_eq!(
            normalize_gateway_addr("0.0.0.0:37123".parse().unwrap()),
            "127.0.0.1:37123"
        );
        assert_eq!(
            normalize_gateway_addr("[::]:37123".parse().unwrap()),
            "127.0.0.1:37123"
        );
        assert_eq!(
            normalize_gateway_addr("127.0.0.1:4000".parse().unwrap()),
            "127.0.0.1:4000"
        );
        assert_eq!(
            normalize_gateway_addr("[::1]:4000".parse().unwrap()),
            "[::1]:4000"
        );
    }

    #[test]
    fn redacts_common_credential_shapes() {
        let text = concat!(
            "authorization: Bearer abcdefghijklmnop\n",
            "{\"access\":\"tok_123456\",\"refresh\":\"ref_98765\"}\n",
            "using sk-1234567890abcdef and ghp_abcdefghijklmnop\n",
            "api_key=super-secret-value\n"
        );
        let redacted = redact_secrets(text);
        for secret in [
            "abcdefghijklmnop",
            "tok_123456",
            "ref_98765",
            "sk-1234567890abcdef",
            "ghp_abcdefghijklmnop",
            "super-secret-value",
        ] {
            assert!(!redacted.contains(secret), "{secret} leaked in {redacted}");
        }
        assert!(redacted.contains("***"));
    }

    #[test]
    fn log_ring_keeps_the_latest_entries_and_caps_itself() {
        let ring = RuntimeLogRing::new();
        for index in 0..(LOG_CAPACITY + 25) {
            ring.push("test", "info", &format!("line {index}"));
        }
        assert_eq!(ring.len(), LOG_CAPACITY);
        let entries = ring.snapshot(3);
        assert_eq!(entries.len(), 3);
        assert!(entries[2].message.ends_with("line 524"));
        ring.clear();
        assert_eq!(ring.len(), 0);
    }

    #[tokio::test]
    async fn a_never_started_host_reports_its_state_and_fails_calls_fast() {
        let (_root, host) = test_host();
        let status = host.status().await;
        assert!(!status.running);
        assert_eq!(status.pending_requests, 0);
        assert_eq!(host.logs(10).len(), 0);
        host.clear_logs();
    }

    #[tokio::test]
    async fn abort_signin_with_nothing_pending_is_a_no_op() {
        let (_root, host) = test_host();
        assert_eq!(host.abort_signin().await, 0);
    }

    #[test]
    fn backoff_grows_then_opens_the_circuit() {
        assert_eq!(next_backoff(1), Some(Duration::from_secs(1)));
        assert_eq!(next_backoff(2), Some(Duration::from_secs(2)));
        assert_eq!(next_backoff(3), Some(Duration::from_secs(4)));
        assert_eq!(next_backoff(4), Some(Duration::from_secs(8)));
        assert_eq!(next_backoff(5), None);
        assert_eq!(next_backoff(9), None);
    }

    async fn stream_pending(
        state: &Arc<Mutex<HostInner>>,
        id: u64,
    ) -> (mpsc::Receiver<Result<Bytes, String>>, Arc<AtomicBool>) {
        let (chunk_tx, chunk_rx) = mpsc::channel(4);
        let finished = Arc::new(AtomicBool::new(false));
        state.lock().await.pending.insert(
            id,
            Pending::Stream {
                method: "fetch".to_string(),
                chunk_tx,
                finished: finished.clone(),
            },
        );
        (chunk_rx, finished)
    }

    #[tokio::test]
    async fn host_lines_route_a_streamed_reply() {
        let state = Arc::new(Mutex::new(HostInner::new()));
        let logs = Arc::new(RuntimeLogRing::new());
        let (head_tx, head_rx) = oneshot::channel();
        let (chunk_tx, mut chunk_rx) = mpsc::channel(4);
        let finished = Arc::new(AtomicBool::new(false));
        state.lock().await.pending.insert(
            9,
            Pending::Head {
                method: "fetch".to_string(),
                tx: head_tx,
                chunk_tx,
                finished: finished.clone(),
                wire_request: None,
            },
        );

        handle_host_line(
            r#"{"id":9,"event":"head","status":200,"headers":{"content-type":"text/event-stream"}}"#,
            &state,
            &logs,
        )
        .await;
        let reply = head_rx.await.unwrap().unwrap();
        assert_eq!(reply.head.status, 200);
        assert_eq!(reply.head.headers[0].0, "content-type");
        assert!(reply.wire_request.is_none());

        handle_host_line(
            r#"{"id":9,"event":"chunk","data":"aGVsbG8="}"#,
            &state,
            &logs,
        )
        .await;
        let chunk = chunk_rx.recv().await.unwrap().unwrap();
        assert_eq!(&chunk[..], b"hello");

        handle_host_line(r#"{"id":9,"result":null}"#, &state, &logs).await;
        assert!(chunk_rx.recv().await.is_none());
        assert!(finished.load(Ordering::SeqCst));
        assert!(state.lock().await.pending.is_empty());
    }

    #[tokio::test]
    async fn a_captured_wire_request_rides_along_with_the_head() {
        let state = Arc::new(Mutex::new(HostInner::new()));
        let logs = Arc::new(RuntimeLogRing::new());
        let (head_tx, head_rx) = oneshot::channel();
        let (chunk_tx, _chunk_rx) = mpsc::channel(4);
        let finished = Arc::new(AtomicBool::new(false));
        state.lock().await.pending.insert(
            12,
            Pending::Head {
                method: "fetch".to_string(),
                tx: head_tx,
                chunk_tx,
                finished,
                wire_request: None,
            },
        );

        handle_host_line(
            r#"{"id":12,"event":"wire_request","url":"https://api.example.com/v1/messages","method":"POST","headers":{"content-type":"application/json"},"body":"aGVsbG8=","bodyBytes":5,"truncated":false}"#,
            &state,
            &logs,
        )
        .await;
        handle_host_line(
            r#"{"id":12,"event":"head","status":200,"headers":{}}"#,
            &state,
            &logs,
        )
        .await;

        let reply = head_rx.await.unwrap().unwrap();
        let wire = reply.wire_request.expect("captured request");
        assert_eq!(wire.url, "https://api.example.com/v1/messages");
        assert_eq!(wire.method, "POST");
        assert_eq!(&wire.body.unwrap()[..], b"hello");
        assert_eq!(wire.body_bytes, 5);
    }

    #[tokio::test]
    async fn a_wire_request_without_a_pending_head_is_ignored() {
        let state = Arc::new(Mutex::new(HostInner::new()));
        let logs = Arc::new(RuntimeLogRing::new());
        handle_host_line(
            r#"{"id":99,"event":"wire_request","url":"https://api.example.com/v1/messages","method":"POST"}"#,
            &state,
            &logs,
        )
        .await;
        assert!(state.lock().await.pending.is_empty());
        assert!(logs.snapshot(10).is_empty());
    }

    #[tokio::test]
    async fn a_host_error_fails_the_fetch_body() {
        let state = Arc::new(Mutex::new(HostInner::new()));
        let logs = Arc::new(RuntimeLogRing::new());
        let (mut chunk_rx, finished) = stream_pending(&state, 11).await;

        handle_host_line(
            r#"{"id":11,"error":{"message":"upstream down"}}"#,
            &state,
            &logs,
        )
        .await;

        let item = chunk_rx.recv().await.unwrap();
        assert_eq!(item.unwrap_err(), "upstream down");
        assert!(chunk_rx.recv().await.is_none());
        assert!(finished.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn an_invalid_line_is_logged_and_skipped() {
        let state = Arc::new(Mutex::new(HostInner::new()));
        let logs = Arc::new(RuntimeLogRing::new());
        handle_host_line("this is not json", &state, &logs).await;
        let entries = logs.snapshot(10);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].level, "warn");
        assert!(entries[0].message.contains("invalid JSON"));
    }

    #[tokio::test]
    async fn an_unterminated_line_past_the_wire_limit_is_refused() {
        let data = vec![b'a'; MAX_WIRE_LINE + 16];
        let mut reader = BufReader::new(data.as_slice());
        let mut line = Vec::new();
        let error = read_bounded_line(&mut reader, &mut line).await.unwrap_err();
        assert!(error.contains("longer than"), "{error}");
    }

    fn hooks_record(temp: &tempfile::TempDir, id: &str) -> InstalledPluginRecord {
        let dir = temp.path().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.hooks.js"), "export function onRequest() {}").unwrap();
        InstalledPluginRecord {
            id: id.to_string(),
            spec: id.to_string(),
            package_name: id.to_string(),
            display_name: id.to_string(),
            version: "1.0.0".to_string(),
            kind: crate::plugins::types::PluginKind::Middleware,
            enabled: true,
            source_type: "local".to_string(),
            local_path: dir.to_string_lossy().to_string(),
            contributions: crate::plugins::types::PluginContributions {
                has_hooks: true,
                hooks_entry: "index.hooks.js".to_string(),
                ..Default::default()
            },
            ..InstalledPluginRecord::default()
        }
    }

    #[test]
    fn the_gateway_hooks_flag_tracks_the_installed_plugin_list() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path());
        let bun = Arc::new(BunRuntime::new(db.clone(), paths.clone()));
        let host = BunHost::new(db.clone(), paths.clone(), bun);

        // No hook plugin: the gateway pays one atomic read and nothing else.
        assert!(!host.has_enabled_gateway_hooks());

        store::upsert_installed_plugin(&db, &hooks_record(&root, "hooks-only")).unwrap();
        host.refresh_gateway_hooks_flag();
        assert!(host.has_enabled_gateway_hooks());

        // A fresh host reads the list at construction too.
        let other = BunHost::new(
            db.clone(),
            paths.clone(),
            Arc::new(BunRuntime::new(db.clone(), paths.clone())),
        );
        assert!(other.has_enabled_gateway_hooks());

        store::set_plugin_enabled(&db, "hooks-only", false).unwrap();
        host.refresh_gateway_hooks_flag();
        assert!(!host.has_enabled_gateway_hooks());
    }

    /// Install a live process handle without paying for Bun. The child is a
    /// Node timer that never answers RPCs; the test only needs the lifecycle
    /// fields `notify_plugins_changed` reads.
    async fn start_fake_host(host: &BunHost, loaded_signature: Value) -> bool {
        let Some(node) = crate::coding::cli_resolver::resolve_local_cli_by_name("node") else {
            eprintln!("skipping Bun host lifecycle assertion: Node.js is not on PATH");
            return false;
        };
        let mut child = tokio::process::Command::new(&node.path)
            .args(["-e", "setInterval(() => {}, 1000)"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("fake host process");
        let tree = proc_tree::attach(&child);
        let _stdin = child.stdin.take();
        let (stdin_tx, _stdin_rx) = mpsc::unbounded_channel();
        let pid = child.id().unwrap_or(0);
        let alive = Arc::new(AtomicBool::new(true));
        let mut inner = host.inner.lock().await;
        inner.generation = inner.generation.wrapping_add(1);
        let generation = inner.generation;
        inner.process = Some(HostProcess {
            child,
            tree,
            pid,
            stdin_tx,
            generation,
            alive,
            stderr_tail: Arc::new(StdMutex::new(VecDeque::new())),
            stdin_task: None,
            stdout_task: None,
            stderr_task: None,
        });
        inner.loaded_signature = Some(loaded_signature);
        true
    }

    #[tokio::test]
    async fn notify_plugins_changed_keeps_an_unchanged_host_alive() {
        let (_root, host) = test_host();
        let (_, signature) = host.desired_host_signature().unwrap();
        if !start_fake_host(&host, signature).await {
            return;
        }
        let generation_before = host.inner.lock().await.generation;
        let (tx, mut receiver) = oneshot::channel();
        host.inner.lock().await.pending.insert(
            1,
            Pending::Call {
                method: "providers".to_string(),
                tx,
            },
        );

        host.notify_plugins_changed().await.unwrap();

        let inner = host.inner.lock().await;
        assert_eq!(
            inner.generation, generation_before,
            "an unchanged payload must not restart the host"
        );
        assert!(inner.process.is_some());
        assert_eq!(
            inner.pending.len(),
            1,
            "an in-flight request must not be failed by a no-op change"
        );
        drop(inner);
        assert!(matches!(
            receiver.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        host.stop_idle().await;
    }

    #[tokio::test]
    async fn a_changed_payload_without_host_plugins_stops_instead_of_restarting() {
        let (_root, host) = test_host();
        if !start_fake_host(
            &host,
            json!({ "plugins": [{ "spec": "old" }], "options": {} }),
        )
        .await
        {
            return;
        }
        let generation_before = host.inner.lock().await.generation;

        host.notify_plugins_changed().await.unwrap();

        let inner = host.inner.lock().await;
        assert!(
            inner.process.is_none(),
            "an empty plugin set must not start Bun"
        );
        assert!(inner.loaded_signature.is_none());
        assert!(inner.tools.is_empty());
        assert_ne!(inner.generation, generation_before);
    }

    #[tokio::test]
    async fn a_changed_payload_waits_for_pending_work_before_stopping() {
        let (_root, host) = test_host();
        if !start_fake_host(
            &host,
            json!({ "plugins": [{ "spec": "old" }], "options": {} }),
        )
        .await
        {
            return;
        }
        let (tx, _receiver) = oneshot::channel();
        host.inner.lock().await.pending.insert(
            1,
            Pending::Call {
                method: "fetch".to_string(),
                tx,
            },
        );
        let state = Arc::clone(&host.inner);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            state.lock().await.pending.remove(&1);
        });

        let started = Instant::now();
        host.notify_plugins_changed().await.unwrap();

        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "the change must wait for the in-flight request"
        );
        let inner = host.inner.lock().await;
        assert!(inner.process.is_none());
        assert!(inner.pending.is_empty());
    }

    fn save_idle_sleep_settings(db: &SqliteDbState, enabled: bool, minutes: u64) {
        let settings = crate::plugins::types::PluginSettings {
            host_idle_sleep_enabled: enabled,
            host_idle_sleep_minutes: minutes,
            ..crate::plugins::types::PluginSettings::default()
        };
        store::save_plugin_settings(db, &settings).unwrap();
    }

    async fn start_fake_host_with_activity(host: &BunHost, activity: Instant) -> bool {
        if !start_fake_host(host, json!({ "plugins": [], "options": {} })).await {
            return false;
        }
        host.inner.lock().await.last_activity = Some(activity);
        true
    }

    #[tokio::test]
    async fn idle_sleep_does_nothing_when_the_host_is_not_running() {
        let (_root, host) = test_host();
        save_idle_sleep_settings(&host.db, true, 1);
        let now = Instant::now();
        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(3600))
                .await
        );
        assert!(!host.is_running().await);
    }

    #[tokio::test]
    async fn idle_sleep_does_nothing_when_disabled() {
        let (_root, host) = test_host();
        let now = Instant::now();
        if !start_fake_host_with_activity(&host, now).await {
            return;
        }
        save_idle_sleep_settings(&host.db, false, 1);
        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(3600))
                .await
        );
        assert!(host.is_running().await);
        host.stop_idle().await;
    }

    #[tokio::test]
    async fn idle_sleep_waits_for_the_threshold() {
        let (_root, host) = test_host();
        save_idle_sleep_settings(&host.db, true, 10);
        let now = Instant::now();
        if !start_fake_host_with_activity(&host, now).await {
            return;
        }
        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(9 * 60))
                .await
        );
        assert!(host.is_running().await);
        host.stop_idle().await;
    }

    #[tokio::test]
    async fn idle_sleep_skips_hosts_with_pending_requests() {
        let (_root, host) = test_host();
        save_idle_sleep_settings(&host.db, true, 1);
        let now = Instant::now();
        if !start_fake_host_with_activity(&host, now).await {
            return;
        }
        let (tx, _receiver) = oneshot::channel();
        host.inner.lock().await.pending.insert(
            7,
            Pending::Call {
                method: "providers".to_string(),
                tx,
            },
        );
        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(120))
                .await
        );
        assert!(host.is_running().await);
        host.inner.lock().await.pending.remove(&7);
        host.stop_idle().await;
    }

    #[tokio::test]
    async fn ensure_running_refreshes_idle_activity_so_a_waking_request_is_not_stopped() {
        let (_root, host) = test_host();
        save_idle_sleep_settings(&host.db, true, 1);
        let now = Instant::now();
        if !start_fake_host_with_activity(&host, now - Duration::from_secs(120)).await {
            return;
        }
        // `ensure_running` is the first step of every RPC. It must refresh the
        // idle clock under `start_lock`; otherwise the monitor can pass its
        // re-check between `ensure_running` returning and the RPC enqueueing
        // its pending entry, and stop the host out from under the request.
        host.ensure_running().await.unwrap();
        assert!(!host.maybe_stop_if_idle_at(now).await);
        assert!(host.is_running().await);
        host.stop_idle().await;
    }

    #[tokio::test]
    async fn idle_sleep_respects_the_oauth_sign_in_grace() {
        let (_root, host) = test_host();
        save_idle_sleep_settings(&host.db, true, 1);
        let now = Instant::now();
        if !start_fake_host_with_activity(&host, now).await {
            return;
        }
        {
            let mut inner = host.inner.lock().await;
            inner.oauth_grace_until = Some(now + Duration::from_secs(10 * 60));
        }
        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(120))
                .await
        );
        assert!(host.is_running().await);

        // Aborting sign-in clears the grace window; the host can then sleep.
        assert_eq!(host.abort_signin().await, 0);
        assert!(host.inner.lock().await.oauth_grace_until.is_none());
        assert!(
            host.maybe_stop_if_idle_at(now + Duration::from_secs(120))
                .await
        );
        assert!(!host.is_running().await);
    }

    #[tokio::test]
    async fn idle_sleep_skips_hosts_with_enabled_gateway_hooks() {
        let (root, host) = test_host();
        save_idle_sleep_settings(&host.db, true, 1);
        let now = Instant::now();
        if !start_fake_host_with_activity(&host, now).await {
            return;
        }
        store::upsert_installed_plugin(&host.db, &hooks_record(&root, "hooks-only")).unwrap();
        host.refresh_gateway_hooks_flag();
        assert!(host.has_enabled_gateway_hooks());
        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(120))
                .await
        );
        assert!(host.is_running().await);
        host.stop_idle().await;
    }

    #[tokio::test]
    async fn idle_sleep_skips_hosts_with_an_enabled_page_service() {
        let (_root, host) = test_host();
        save_idle_sleep_settings(&host.db, true, 1);
        let now = Instant::now();
        if !start_fake_host_with_activity(&host, now).await {
            return;
        }
        let record = InstalledPluginRecord {
            id: "page-service".to_string(),
            spec: "page-service".to_string(),
            package_name: "page-service".to_string(),
            display_name: "Page Service".to_string(),
            version: "1.0.0".to_string(),
            kind: crate::plugins::types::PluginKind::Provider,
            enabled: true,
            source_type: "npm".to_string(),
            has_provider_entry: true,
            pages: vec![crate::plugins::types::PluginPageManifest {
                id: "main".to_string(),
                title: "Main".to_string(),
                entry_file: "index.html".to_string(),
                service_port: Some(3477),
                ..crate::plugins::types::PluginPageManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(&host.db, &record).unwrap();
        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(120))
                .await
        );
        assert!(host.is_running().await);
        host.stop_idle().await;
    }

    #[tokio::test]
    async fn idle_sleep_stops_the_host_when_every_gate_passes() {
        let (_root, host) = test_host();
        save_idle_sleep_settings(&host.db, true, 1);
        let now = Instant::now();
        if !start_fake_host_with_activity(&host, now).await {
            return;
        }
        {
            let mut inner = host.inner.lock().await;
            inner.loaded_gateway_addr = Some("127.0.0.1:37123".to_string());
            inner.started_at = Some("2026-01-01T00:00:00Z".to_string());
            inner
                .model_tags
                .insert("demo".to_string(), HashMap::new());
        }
        let generation_before = host.inner.lock().await.generation;

        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(30))
                .await
        );
        assert!(host.is_running().await);

        assert!(
            host.maybe_stop_if_idle_at(now + Duration::from_secs(60))
                .await
        );

        let inner = host.inner.lock().await;
        assert!(inner.process.is_none());
        assert!(inner.loaded_signature.is_none());
        assert!(inner.loaded_gateway_addr.is_none());
        assert!(inner.model_tags.is_empty());
        assert!(inner.started_at.is_none());
        assert!(inner.last_activity.is_none());
        assert!(inner.oauth_grace_until.is_none());
        assert_ne!(inner.generation, generation_before);
        drop(inner);
        assert!(!host.is_running().await);
        // A second pass is a no-op once the process is gone.
        assert!(
            !host
                .maybe_stop_if_idle_at(now + Duration::from_secs(120))
                .await
        );
    }

    #[tokio::test]
    async fn stop_idle_clears_idle_tracking_state() {
        let (_root, host) = test_host();
        if !start_fake_host(&host, json!({ "plugins": [], "options": {} })).await {
            return;
        }
        {
            let mut inner = host.inner.lock().await;
            inner.last_activity = Some(Instant::now());
            inner.oauth_grace_until = Some(Instant::now() + OAUTH_SIGN_IN_GRACE);
        }
        host.stop_idle().await;
        let inner = host.inner.lock().await;
        assert!(inner.last_activity.is_none());
        assert!(inner.oauth_grace_until.is_none());
    }

    #[tokio::test]
    async fn host_frames_refresh_the_idle_activity_timestamp() {
        let state = Arc::new(Mutex::new(HostInner::new()));
        let logs = Arc::new(RuntimeLogRing::new());
        assert!(state.lock().await.last_activity.is_none());

        handle_host_line(r#"{"id":1,"result":null}"#, &state, &logs).await;
        assert!(state.lock().await.last_activity.is_some());

        state.lock().await.last_activity = None;
        handle_host_line(
            r#"{"event":"toast","level":"info","message":"hi"}"#,
            &state,
            &logs,
        )
        .await;
        assert!(state.lock().await.last_activity.is_some());
    }

    #[tokio::test]
    async fn restart_drain_waits_for_pending_work_and_has_a_deadline() {
        let (_root, host) = test_host();
        let (tx, _receiver) = oneshot::channel();
        host.inner.lock().await.pending.insert(
            1,
            Pending::Call {
                method: "fetch".to_string(),
                tx,
            },
        );
        let state = Arc::clone(&host.inner);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            state.lock().await.pending.remove(&1);
        });
        let started = Instant::now();
        host.drain_pending_before_restart(Duration::from_secs(2))
            .await;
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(host.inner.lock().await.pending.is_empty());

        // A request that never finishes must not lock the drain forever.
        let (tx, _receiver) = oneshot::channel();
        host.inner.lock().await.pending.insert(
            2,
            Pending::Call {
                method: "fetch".to_string(),
                tx,
            },
        );
        let started = Instant::now();
        host.drain_pending_before_restart(Duration::from_millis(100))
            .await;
        assert!(started.elapsed() >= Duration::from_millis(80));
        assert_eq!(host.inner.lock().await.pending.len(), 1);
    }

    #[tokio::test]
    async fn gateway_states_answers_without_starting_bun() {
        let (_root, host) = test_host();
        // Diagnostics come only from an already running host; asking for them
        // must never spawn a process.
        let states = host.gateway_states().await.unwrap();
        assert_eq!(states, json!({}));
        assert!(!host.status().await.running);
    }

    #[test]
    fn resolve_models_dev_path_seeds_a_readable_catalog() {
        let (_root, host) = test_host();
        let path = host.resolve_models_dev_path_with_cache(None);
        assert!(!path.is_empty(), "models.dev path should be seeded");
        let snapshot = host
            .paths
            .root()
            .join("cache")
            .join(MODELS_DEV_SNAPSHOT_FILE_NAME);
        assert_eq!(std::path::PathBuf::from(&path), snapshot);

        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read snapshot"))
                .expect("snapshot is valid JSON");
        let providers = value.get("providers").unwrap_or(&value);
        let copilot = providers
            .get("github-copilot")
            .expect("github-copilot provider");
        assert!(copilot
            .get("api")
            .and_then(Value::as_str)
            .is_some_and(|api| !api.is_empty()));
        assert!(copilot
            .get("npm")
            .and_then(Value::as_str)
            .is_some_and(|npm| !npm.is_empty()));
        assert!(copilot
            .get("models")
            .and_then(Value::as_object)
            .is_some_and(|models| !models.is_empty()));

        let params = host.init_params(&PathBuf::from("pi.js"), Vec::new(), json!({}));
        let effective_path = params["modelsDevPath"]
            .as_str()
            .expect("init params carry a models.dev path");
        assert!(
            std::path::Path::new(effective_path).is_file(),
            "modelsDevPath must point at an existing file"
        );
    }

    #[test]
    fn resolve_models_dev_path_reuses_an_existing_snapshot() {
        let (_root, host) = test_host();
        let snapshot = host
            .paths
            .root()
            .join("cache")
            .join(MODELS_DEV_SNAPSHOT_FILE_NAME);
        std::fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        let sentinel = r#"{"providers":{"demo":{"api":"https://demo.example","npm":"@ai-sdk/openai-compatible","models":{"m":{}}}}}"#;
        std::fs::write(&snapshot, sentinel).unwrap();

        let path = host.resolve_models_dev_path_with_cache(None);
        assert_eq!(std::path::PathBuf::from(&path), snapshot);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), sentinel);
    }

    #[test]
    fn resolve_models_dev_path_prefers_an_existing_app_data_cache() {
        let (root, host) = test_host();
        let cache_path = root.path().join("app-data").join("models.json");
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        std::fs::write(&cache_path, r#"{"providers":{}}"#).unwrap();

        let path = host.resolve_models_dev_path_with_cache(Some(cache_path.clone()));
        assert_eq!(std::path::PathBuf::from(path), cache_path);

        // A configured cache path whose file is not written yet still falls
        // back to the seeded snapshot.
        let missing = root.path().join("app-data").join("missing.json");
        let snapshot = host
            .paths
            .root()
            .join("cache")
            .join(MODELS_DEV_SNAPSHOT_FILE_NAME);
        let path = host.resolve_models_dev_path_with_cache(Some(missing));
        assert_eq!(std::path::PathBuf::from(path), snapshot);
    }

    #[test]
    fn host_items_carry_hook_only_packages_and_skip_ui_only_ones() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path());
        let bun = Arc::new(BunRuntime::new(db.clone(), paths.clone()));
        let host = BunHost::new(db.clone(), paths.clone(), bun);

        store::upsert_installed_plugin(&db, &hooks_record(&root, "hooks-only")).unwrap();

        // A page-only record contributes no host item.
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "page-only".to_string(),
                spec: "page-only".to_string(),
                package_name: "page-only".to_string(),
                enabled: true,
                source_type: "local".to_string(),
                local_path: root.path().join("page-only").to_string_lossy().to_string(),
                pages: vec![crate::plugins::types::PluginPageManifest {
                    id: "default".to_string(),
                    entry_file: "index.html".to_string(),
                    ..Default::default()
                }],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        // A host-task-only package is prepared for `runTask`; a sandbox-task
        // package has nothing for the Bun host and must stay out.
        let task_target = root.path().join("task-host");
        std::fs::create_dir_all(&task_target).unwrap();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "task-host".to_string(),
                spec: "task-host".to_string(),
                package_name: "task-host".to_string(),
                enabled: true,
                source_type: "local".to_string(),
                local_path: task_target.to_string_lossy().to_string(),
                tasks: vec![PluginTaskManifest {
                    id: "sync".to_string(),
                    runner: TaskRunner::Host,
                    ..PluginTaskManifest::default()
                }],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "task-sandbox".to_string(),
                spec: "task-sandbox".to_string(),
                package_name: "task-sandbox".to_string(),
                enabled: true,
                source_type: "local".to_string(),
                local_path: root
                    .path()
                    .join("task-sandbox")
                    .to_string_lossy()
                    .to_string(),
                tasks: vec![PluginTaskManifest {
                    id: "local".to_string(),
                    runner: TaskRunner::Sandbox,
                    ..PluginTaskManifest::default()
                }],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let items = host.host_plugin_items().unwrap();
        assert_eq!(items.len(), 2);
        let item = items
            .iter()
            .find(|item| item["spec"] == "hooks-only")
            .expect("hooks item");
        let gateway = item["gateway"].as_str().expect("gateway path");
        assert!(gateway.ends_with("index.hooks.js"), "{gateway}");
        assert!(items.iter().any(|item| item["spec"] == "task-host"));
        assert!(!items.iter().any(|item| item["spec"] == "task-sandbox"));
    }

    #[test]
    fn host_signature_invalidates_on_version_or_entry_file_change() {
        let (root, host) = test_host();
        let mut record = hooks_record(&root, "hooks-up");
        record.version = "1.0.0".to_string();
        store::upsert_installed_plugin(&host.db, &record).unwrap();

        let (_, sig_v1) = host.desired_host_signature().unwrap();

        // A version bump at the exact same directory path must change the signature.
        record.version = "2.0.0".to_string();
        store::upsert_installed_plugin(&host.db, &record).unwrap();
        let (_, sig_v2) = host.desired_host_signature().unwrap();
        assert_ne!(sig_v1, sig_v2);

        // Editing the local hooks file in place (same version & path) also changes it.
        let hooks_file = root.path().join("hooks-up").join("index.hooks.js");
        std::fs::write(
            &hooks_file,
            "export function onRequest() { return null; }\n",
        )
        .unwrap();
        let (_, sig_edited) = host.desired_host_signature().unwrap();
        assert_ne!(sig_v2, sig_edited);
    }

    #[test]
    fn compat_plugins_json_matches_magpie_store_shape() {
        let local_dir = PathBuf::from("/plugins/local-demo");
        let records = vec![
            InstalledPluginRecord {
                id: "local-demo".to_string(),
                spec: "./local-demo".to_string(),
                package_name: "local-demo".to_string(),
                enabled: true,
                source_type: "local".to_string(),
                local_path: local_dir.to_string_lossy().to_string(),
                options: json!({ "greeting": "hi" }),
                installed_at: "2026-12-01T10:00:00+00:00".to_string(),
                ..InstalledPluginRecord::default()
            },
            InstalledPluginRecord {
                id: "npm-demo".to_string(),
                spec: "magpie-github-sync-plugin".to_string(),
                package_name: "magpie-github-sync-plugin".to_string(),
                enabled: false,
                source_type: "npm".to_string(),
                options: json!({}),
                ..InstalledPluginRecord::default()
            },
            InstalledPluginRecord {
                id: "npm-enabled".to_string(),
                spec: "magpie-claude-zh".to_string(),
                package_name: "magpie-claude-zh".to_string(),
                enabled: true,
                source_type: "npm".to_string(),
                options: json!({}),
                ..InstalledPluginRecord::default()
            },
        ];

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let document = magpie_compat_plugins_document(&db, &records);
        let plugins = document["plugins"].as_array().expect("plugins array");
        assert_eq!(plugins.len(), 3);

        let local = &plugins[0];
        assert_eq!(local["spec"], local_dir.to_string_lossy().as_ref());
        assert_eq!(local["options"], json!({ "greeting": "hi" }));
        assert_eq!(local["addedAt"], "2026-12-01T10:00:00+00:00");
        assert!(local.get("off").is_none(), "enabled entries omit off");
        assert_eq!(local.as_object().unwrap().len(), 3);

        let disabled = &plugins[1];
        assert_eq!(disabled["spec"], "magpie-github-sync-plugin");
        assert_eq!(disabled["off"], true);
        assert!(disabled.get("options").is_none(), "empty options are omitted");
        assert!(disabled.get("addedAt").is_none(), "empty addedAt is omitted");

        let enabled = &plugins[2];
        assert_eq!(enabled["spec"], "magpie-claude-zh");
        assert!(enabled.get("off").is_none());
        assert!(enabled.get("options").is_none());
    }

    #[test]
    fn host_plugin_items_and_compat_document_carry_moved_service_port_options() {
        let (root, host) = test_host();
        let make_record = |id: &str, sort_order: i64| {
            let local_path = root.path().join(id);
            std::fs::create_dir_all(&local_path).unwrap();
            InstalledPluginRecord {
                id: id.to_string(),
                spec: id.to_string(),
                package_name: id.to_string(),
                display_name: id.to_string(),
                version: "1.0.0".to_string(),
                kind: crate::plugins::types::PluginKind::Provider,
                enabled: true,
                source_type: "local".to_string(),
                local_path: local_path.to_string_lossy().to_string(),
                has_provider_entry: true,
                sort_order: Some(sort_order),
                pages: vec![crate::plugins::types::PluginPageManifest {
                    id: "default".to_string(),
                    title: "Service".to_string(),
                    entry_file: "index.html".to_string(),
                    service_port: Some(3498),
                    service_option: Some("port".to_string()),
                    ..Default::default()
                }],
                options: json!({}),
                ..InstalledPluginRecord::default()
            }
        };
        let first = make_record("port-passthrough-a", 0);
        let second = make_record("port-passthrough-b", 1);
        let first_local_path = first.local_path.replace('\\', "/");
        let second_local_path = second.local_path.replace('\\', "/");
        store::upsert_installed_plugin(&host.db, &first).unwrap();
        store::upsert_installed_plugin(&host.db, &second).unwrap();

        let (items, _) = host.host_plugin_items_with_fingerprints().unwrap();
        let item_for = |spec: &str| {
            items
                .iter()
                .find(|item| item["spec"] == spec)
                .unwrap_or_else(|| panic!("missing host item for {spec}: {items:?}"))
        };
        assert_eq!(item_for("port-passthrough-a")["options"], json!({}));
        let moved_port = item_for("port-passthrough-b")["options"]["port"]
            .as_u64()
            .expect("the conflicting plugin's host options carry the moved port");
        assert_ne!(moved_port, 3498);
        assert!(moved_port > 0);

        let records = store::list_installed_plugins(&host.db).unwrap();
        let document = magpie_compat_plugins_document(&host.db, &records);
        let plugins = document["plugins"].as_array().unwrap();
        // Local plugins are listed by their absolute folder in plugins.json.
        let compat_for = |path: &str| {
            plugins
                .iter()
                .find(|item| {
                    item["spec"]
                        .as_str()
                        .is_some_and(|spec| spec.replace('\\', "/") == path)
                })
                .unwrap_or_else(|| panic!("missing compat entry for {path}: {plugins:?}"))
        };
        assert!(compat_for(&first_local_path).get("options").is_none());
        let compat_moved = compat_for(&second_local_path);
        assert_ne!(compat_moved["options"]["port"].as_u64(), Some(3498));
        assert!(compat_moved["options"]["port"].as_u64().is_some_and(|port| port > 0));
    }

    #[test]
    fn materialize_compat_dir_writes_plugins_and_preserves_existing_library() {
        let (root, host) = test_host();
        let local_dir = root.path().join("local-demo");
        std::fs::create_dir_all(&local_dir).unwrap();
        std::fs::write(
            local_dir.join("index.js"),
            "export default async function () { return {} }\n",
        )
        .unwrap();
        store::upsert_installed_plugin(
            &host.db,
            &InstalledPluginRecord {
                id: "local-demo".to_string(),
                spec: local_dir.to_string_lossy().to_string(),
                package_name: "local-demo".to_string(),
                enabled: true,
                source_type: "local".to_string(),
                local_path: local_dir.to_string_lossy().to_string(),
                options: json!({ "mode": "test" }),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        host.materialize_magpie_compat_dir().unwrap();

        let compat_dir = host.paths.magpie_compat_dir();
        assert!(compat_dir.is_dir());
        let plugins_text =
            std::fs::read_to_string(host.paths.magpie_compat_plugins_path()).unwrap();
        let plugins_doc: Value = serde_json::from_str(&plugins_text).unwrap();
        let entries = plugins_doc["plugins"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0]["spec"],
            local_dir.to_string_lossy().as_ref()
        );
        assert_eq!(entries[0]["options"], json!({ "mode": "test" }));
        assert!(entries[0].get("off").is_none());

        let library_path = host.paths.magpie_compat_library_path();
        let library: Value =
            serde_json::from_str(&std::fs::read_to_string(&library_path).unwrap()).unwrap();
        assert_eq!(library["instructions"]["agents"], json!([]));
        assert_eq!(library["mcp"], json!([]));
        assert_eq!(library["skills"], json!([]));

        // A plugin edits library.json between starts; the next start keeps it.
        let sentinel = r#"{"instructions":{"agents":[]},"mcp":[{"name":"demo"}],"skills":[]}"#;
        std::fs::write(&library_path, sentinel).unwrap();
        host.materialize_magpie_compat_dir().unwrap();
        assert_eq!(std::fs::read_to_string(&library_path).unwrap(), sentinel);

        // No temp files are left behind by the atomic write.
        let names: Vec<String> = std::fs::read_dir(&compat_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        let mut names = names;
        names.sort();
        assert_eq!(names, vec!["library.json", "plugins.json"]);
    }

    #[test]
    fn init_params_separates_compat_directory_from_packages_directory() {
        let (_root, host) = test_host();
        let params = host.init_params(&PathBuf::from("pi.js"), Vec::new(), json!({}));

        assert_eq!(
            PathBuf::from(params["directory"].as_str().unwrap()),
            host.paths.magpie_compat_dir()
        );
        assert_eq!(
            PathBuf::from(params["packagesDir"].as_str().unwrap()),
            host.paths.packages_dir()
        );
        assert_eq!(
            PathBuf::from(params["authPath"].as_str().unwrap()),
            host.paths.auth_path()
        );
        assert_eq!(params["lineMax"].as_u64(), Some(MAX_WIRE_LINE as u64));
        assert_ne!(
            params["directory"].as_str().unwrap(),
            params["packagesDir"].as_str().unwrap()
        );
    }

    #[test]
    fn stderr_tail_keeps_the_last_lines_redacted_and_bounded() {
        let tail = StdMutex::new(VecDeque::new());
        for index in 0..(STDERR_TAIL_LINES + 4) {
            push_stderr_tail(&tail, &format!("line {index} authorization: Bearer supersecret"));
        }
        let lines: Vec<String> = tail
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect();
        assert_eq!(lines.len(), STDERR_TAIL_LINES);
        assert!(lines.iter().all(|line| !line.contains("supersecret")));
        assert!(lines.last().unwrap().contains(&format!(
            "line {}",
            STDERR_TAIL_LINES + 3
        )));

        let tail = StdMutex::new(VecDeque::new());
        push_stderr_tail(&tail, &"x".repeat(STDERR_TAIL_LINE_CHARS + 50));
        let line = tail.lock().unwrap().back().cloned().unwrap();
        assert!(line.chars().count() <= STDERR_TAIL_LINE_CHARS + 1);
        assert!(line.ends_with('…'));
    }

    #[test]
    fn host_items_mark_local_path_plugins_for_with_files() {
        let (root, host) = test_host();
        store::upsert_installed_plugin(&host.db, &hooks_record(&root, "hooks-local")).unwrap();

        let npm_target = host
            .paths
            .packages_dir()
            .join("node_modules")
            .join("npm-demo");
        std::fs::create_dir_all(&npm_target).unwrap();
        std::fs::write(npm_target.join("index.js"), "export default async function () {}\n")
            .unwrap();
        store::upsert_installed_plugin(
            &host.db,
            &InstalledPluginRecord {
                id: "npm-demo".to_string(),
                spec: "npm-demo".to_string(),
                package_name: "npm-demo".to_string(),
                enabled: true,
                source_type: "npm".to_string(),
                has_provider_entry: true,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let items = host.host_plugin_items().unwrap();
        let local = items.iter().find(|item| item["spec"] == "hooks-local").unwrap();
        assert_eq!(local["path"], true);
        let npm = items.iter().find(|item| item["spec"] == "npm-demo").unwrap();
        assert_eq!(npm["path"], false);
    }

    #[test]
    fn embedded_assets_carry_compatibility_and_robustness_guards() {
        let host_js = assets::HOST_JS;
        for marker in [
            "x-magpie-parent-subagent",
            "function lineFor",
            "function reportUnhandled",
            "function withFiles",
            "wireLineMax",
            "function sendHostNotification",
            "/v1/magpie/notify",
            "x-ai-toolbox-host-token",
            "notify: (title, body, data) => sendHostNotification(p.spec, title, body, data)",
            "notify: {\n      send: (title, body, data) => sendHostNotification(spec, title, body, data, baseCtx?.task?.id)",
            "const abort = signal ? AbortSignal.any([timeout, signal]) : timeout",
            // skills:read is asked from both permission namespaces (installer.rs merges them).
            "yes = asks(pkg?.magpie?.permissions) || asks(pkg?.aiToolbox?.permissions)",
        ] {
            assert!(host_js.contains(marker), "host.js missing {marker}");
        }
        let opens_js = assets::OPENS_JS;
        for marker in [
            "withPreload",
            "keyedFetch",
            "keyedRequest",
            "x-ai-toolbox-host-token",
            "MAGPIE_LOCAL_KEY",
        ] {
            assert!(opens_js.contains(marker), "opens.js missing {marker}");
        }
    }

    #[test]
    fn pending_failures_reach_the_waiting_caller() {
        let (tx, mut rx) = oneshot::channel();
        let pending = Pending::Call {
            method: "providers".to_string(),
            tx,
        };
        pending.fail("boom");
        let result = rx.try_recv().unwrap();
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "boom");
    }

    #[test]
    fn model_tag_events_are_parsed_cached_and_removed() {
        let line = r#"{"event":"tag","provider":"demo","tags":{"Model-1":"New","Model-2":"","Model-3":null}}"#;
        let (provider, tags) = parse_model_tag_event(line).unwrap();
        assert_eq!(provider, "demo");
        assert_eq!(
            tags,
            vec![
                ("Model-1".to_string(), Some("New".to_string())),
                ("Model-2".to_string(), Some(String::new())),
                ("Model-3".to_string(), None),
            ]
        );

        let mut inner = HostInner::new();
        inner.note_model_tags(&provider, &tags);
        assert_eq!(
            inner.model_tags.get("demo").and_then(|tags| tags.get("model-1")),
            Some(&"New".to_string())
        );
        // An empty pushed tag overrides the listed one; null gives it back.
        assert_eq!(
            inner.model_tags.get("demo").and_then(|tags| tags.get("model-2")),
            Some(&String::new())
        );
        inner.note_model_tags(
            "demo",
            &[("Model-1".to_string(), None), ("Model-2".to_string(), None)],
        );
        assert!(!inner.model_tags.contains_key("demo"));
    }

    #[test]
    fn action_required_checkin_stands_until_the_next_beijing_midnight() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-03-10T15:30:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let result = normalize_checkin_result(
            json!({ "outcome": "action_required", "message": "claim the reward", "until": "" }),
            now,
        );
        assert_eq!(result["outcome"], "action_required");
        assert_eq!(result["until"], "2026-03-11T00:00:00+08:00");

        // A plugin-provided until and non-action_required outcomes stay as sent.
        let with_until = normalize_checkin_result(
            json!({ "outcome": "action_required", "until": "2026-03-11T02:00:00Z" }),
            now,
        );
        assert_eq!(with_until["until"], "2026-03-11T02:00:00Z");
        let failed = normalize_checkin_result(json!({ "outcome": "failed" }), now);
        assert!(failed.get("until").is_none());
    }

    #[test]
    fn display_path_strips_the_windows_verbatim_prefix() {
        assert_eq!(
            display_path(Path::new(r"\\?\C:\data\skills\demo\SKILL.md")),
            if cfg!(windows) {
                "C:/data/skills/demo/SKILL.md"
            } else {
                r"\\?\C:\data\skills\demo\SKILL.md"
            }
        );
        assert_eq!(
            display_path(Path::new("/data/skills/demo/SKILL.md")),
            "/data/skills/demo/SKILL.md"
        );
    }

    #[test]
    fn parse_plugin_search_set_reads_host_js_search_list_entries() {
        let plugin = json!({
            "spec": "@scope/demo",
            "searches": [
                {
                    "id": "web",
                    "name": "Demo Web",
                    "keysURL": "https://example.com/keys",
                    "keyOptional": true,
                    "needURL": true,
                    "auth": "demo-auth",
                    "searches": true,
                    "reads": true,
                    "defaultModes": [" full ", "", "fast"]
                },
                {
                    "id": "reader",
                    "searches": false,
                    "reads": true,
                    "defaultFallbackOnly": true,
                    "readPriority": true
                },
                { "id": "bare" },
                { "id": "keyless", "noKey": true },
                { "name": "no id" }
            ]
        });
        let set = parse_plugin_search_set(&plugin).unwrap();
        assert_eq!(set.spec, "@scope/demo");
        assert_eq!(set.searches.len(), 4);
        assert_eq!(
            set.searches[0],
            PluginSearchDef {
                id: "web".to_string(),
                name: "Demo Web".to_string(),
                keys_url: "https://example.com/keys".to_string(),
                key_optional: true,
                no_key: false,
                need_url: true,
                auth: "demo-auth".to_string(),
                searches: true,
                reads: true,
                default_fallback_only: false,
                default_modes: vec!["full".to_string(), "fast".to_string()],
                read_priority: false,
            }
        );
        assert_eq!(
            set.searches[1],
            PluginSearchDef {
                id: "reader".to_string(),
                name: "reader".to_string(),
                keys_url: String::new(),
                key_optional: false,
                no_key: false,
                need_url: false,
                auth: String::new(),
                searches: false,
                reads: true,
                default_fallback_only: true,
                default_modes: Vec::new(),
                read_priority: true,
            }
        );
        assert_eq!(set.searches[2].id, "bare");
        assert_eq!(set.searches[2].name, "bare");
        assert!(set.searches[2].keys_url.is_empty());
        assert!(!set.searches[2].key_optional);
        assert!(!set.searches[2].no_key);
        assert!(!set.searches[2].need_url);
        assert!(set.searches[2].auth.is_empty());
        assert!(set.searches[2].searches, "missing searches defaults to true");
        assert!(set.searches[3].no_key, "noKey is read from host.js");
        assert!(!set.searches[2].reads);
        assert!(!set.searches[2].default_fallback_only);
        assert!(set.searches[2].default_modes.is_empty());
        assert!(!set.searches[2].read_priority);

        assert!(parse_plugin_search_set(&json!({ "spec": "demo", "searches": [] })).is_none());
        assert!(parse_plugin_search_set(&json!({ "spec": "demo" })).is_none());
        assert!(parse_plugin_search_set(&json!({ "searches": [{"id": "x"}] })).is_none());
    }

    #[test]
    fn parse_search_reply_reads_pages_and_refusals() {
        let pages = parse_search_reply(&json!({
            "pages": [
                { "title": "T", "url": "https://example.com/", "text": "body", "age": "2d" },
                { "title": "U" }
            ]
        }))
        .unwrap();
        assert_eq!(
            pages,
            PluginSearchReply::Pages(vec![
                PluginSearchPage {
                    title: "T".to_string(),
                    url: "https://example.com/".to_string(),
                    text: "body".to_string(),
                    age: "2d".to_string(),
                },
                PluginSearchPage {
                    title: "U".to_string(),
                    url: String::new(),
                    text: String::new(),
                    age: String::new(),
                },
            ])
        );

        let refused = parse_search_reply(&json!({
            "status": 429,
            "error": "rate limited",
            "retryAfter": "30"
        }))
        .unwrap();
        assert_eq!(
            refused,
            PluginSearchReply::Refused {
                status: 429,
                error: "rate limited (retry after 30)".to_string(),
            }
        );
        let bare_refused = parse_search_reply(&json!({ "status": 401, "error": "" })).unwrap();
        assert_eq!(
            bare_refused,
            PluginSearchReply::Refused {
                status: 401,
                error: String::new(),
            }
        );
        assert!(parse_search_reply(&json!({ "unexpected": true })).is_err());
    }

    #[test]
    fn parse_read_reply_reads_pages_and_refusals() {
        let page = parse_read_reply(&json!({
            "page": { "title": "T", "url": "https://example.com/x", "text": "content" }
        }))
        .unwrap();
        assert_eq!(
            page,
            PluginReadReply::Page(PluginReadPage {
                title: "T".to_string(),
                url: "https://example.com/x".to_string(),
                text: "content".to_string(),
            })
        );
        let refused = parse_read_reply(&json!({ "status": 403, "error": "denied" })).unwrap();
        assert_eq!(
            refused,
            PluginReadReply::Refused {
                status: 403,
                error: "denied".to_string(),
            }
        );
        assert!(parse_read_reply(&json!({ "page": "not an object" })).is_err());
        assert!(parse_read_reply(&json!({})).is_err());
    }

    #[tokio::test]
    async fn listing_searches_never_starts_bun_without_a_host_plugin() {
        let (_root, host) = test_host();
        assert!(host.list_searches().await.unwrap().is_empty());
        assert!(!host.status().await.running);
    }

    /// Point the Bun runtime at a path that cannot exist, so an accidental
    /// `bun.ensure()` would either download a managed copy or report a
    /// download failure instead of reusing a real installation.
    fn use_missing_manual_bun(host: &BunHost, root: &tempfile::TempDir) {
        let missing = root.path().join("missing-bun").join("bun");
        let mut settings = store::get_plugin_settings(&host.db).unwrap();
        settings.bun_manual_path = missing.to_string_lossy().to_string();
        store::save_plugin_settings(&host.db, &settings).unwrap();
    }

    /// `providers()` must short-circuit before touching Bun whenever no
    /// enabled provider plugin exists: empty listing, no host process, no Bun
    /// download and no managed runtime directory created.
    async fn assert_providers_never_starts_bun(host: &BunHost, root: &tempfile::TempDir) {
        use_missing_manual_bun(host, root);

        assert_eq!(host.providers(json!({})).await, Ok(json!([])));
        assert!(
            !host.is_running().await,
            "providers() must not start the host process"
        );
        let host_status = host.status().await;
        assert!(!host_status.running);
        assert!(host_status.last_error.is_none(), "{:?}", host_status.last_error);

        let bun_status = host.bun.status().await;
        assert!(!bun_status.downloading, "providers() must not download Bun");
        assert!(
            !host.paths.bun_runtimes_dir().exists(),
            "providers() must not create the managed Bun runtime directory"
        );
        if let Some(error) = &bun_status.last_error {
            // `status()` itself probes the configured path; only its
            // missing-path message is expected, never a download error.
            assert!(
                error.contains("does not exist"),
                "unexpected Bun error after providers(): {error}"
            );
        }
    }

    #[tokio::test]
    async fn providers_returns_empty_without_installed_plugins_and_never_starts_bun() {
        let (root, host) = test_host();
        assert_providers_never_starts_bun(&host, &root).await;
    }

    #[tokio::test]
    async fn providers_returns_empty_with_only_a_disabled_provider_plugin_and_never_starts_bun() {
        let (root, host) = test_host();
        let local_path = root.path().join("disabled-provider");
        std::fs::create_dir_all(&local_path).unwrap();
        store::upsert_installed_plugin(
            &host.db,
            &InstalledPluginRecord {
                id: "disabled-provider".to_string(),
                spec: "disabled-provider".to_string(),
                package_name: "disabled-provider".to_string(),
                display_name: "Disabled Provider".to_string(),
                version: "1.0.0".to_string(),
                kind: crate::plugins::types::PluginKind::Provider,
                enabled: false,
                source_type: "local".to_string(),
                local_path: local_path.to_string_lossy().to_string(),
                has_provider_entry: true,
                providers: vec!["demo".to_string()],
                options: json!({}),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        assert_providers_never_starts_bun(&host, &root).await;
    }

    #[tokio::test]
    async fn providers_returns_empty_with_only_enabled_non_provider_plugins_and_never_starts_bun() {
        let (root, host) = test_host();
        // An enabled middleware plugin with hooks contributes host code but
        // declares no provider entry.
        store::upsert_installed_plugin(&host.db, &hooks_record(&root, "hooks-only")).unwrap();
        // An enabled page-only extension with readers and tasks is UI-only too.
        store::upsert_installed_plugin(
            &host.db,
            &InstalledPluginRecord {
                id: "page-only".to_string(),
                spec: "page-only".to_string(),
                package_name: "page-only".to_string(),
                display_name: "Page Only".to_string(),
                version: "1.0.0".to_string(),
                kind: crate::plugins::types::PluginKind::Page,
                enabled: true,
                source_type: "local".to_string(),
                has_provider_entry: false,
                contributions: crate::plugins::types::PluginContributions {
                    has_readers: true,
                    has_tasks: true,
                    ..Default::default()
                },
                options: json!({}),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        assert_providers_never_starts_bun(&host, &root).await;
    }

    #[test]
    fn gateway_hook_timeouts_follow_user_saved_then_declared_caps() {
        // User-saved option: clamped to 100 ms–5 min.
        assert_eq!(
            gateway_hook_timeout_ms(Some(&json!({ "gatewayTimeoutMs": 500_000 })), None),
            300_000
        );
        assert_eq!(
            gateway_hook_timeout_ms(Some(&json!({ "gatewayTimeoutMs": 50 })), None),
            100
        );
        assert_eq!(
            gateway_hook_timeout_ms(Some(&json!({ "gatewayTimeoutMs": 20_000 })), None),
            20_000
        );
        // Package declared default: clamped to 100 ms–30 s.
        assert_eq!(
            gateway_hook_timeout_ms(None, Some(&json!({ "gatewayTimeoutMs": 60_000 }))),
            30_000
        );
        assert_eq!(
            gateway_hook_timeout_ms(
                Some(&json!({})),
                Some(&json!({ "gatewayTimeoutMs": 5_000 }))
            ),
            5_000
        );
        assert_eq!(
            gateway_hook_timeout_ms(Some(&json!({ "gatewayTimeoutMs": 1_500.5 })), None),
            1_000,
            "non-integer values fall back to the default"
        );
        assert_eq!(gateway_hook_timeout_ms(None, None), 1_000);
        assert_eq!(gateway_hook_timeout_ms(Some(&json!({ "gatewayTimeoutMs": "5000" })), None), 1_000);
    }

    #[test]
    fn gateway_hook_budget_and_begin_timeout_mirror_host_js() {
        assert_eq!(gateway_budget_ms(&[]), 2_000);
        assert_eq!(gateway_budget_ms(&[1_000, 1_000]), 2_000);
        assert_eq!(gateway_budget_ms(&[3_000]), 3_000);
        assert_eq!(gateway_budget_ms(&[5_000, 5_000, 5_000]), 10_000);
        assert_eq!(
            gateway_budget_ms(&[2_000, 20_000]),
            20_000,
            "the longest hook wins when the sum caps lower"
        );

        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = PluginPaths::new(root.path());
        let bun = Arc::new(BunRuntime::new(db.clone(), paths.clone()));
        let host = BunHost::new(db.clone(), paths.clone(), bun);
        assert_eq!(
            host.gateway_hooks_begin_timeout(),
            Duration::from_secs(11),
            "no hooks still waits the gateway start minimum"
        );

        let record = hooks_record(&root, "slow-hooks");
        let dir = PathBuf::from(&record.local_path);
        std::fs::write(
            dir.join("package.json"),
            r#"{"name":"slow-hooks","magpie":{"options":{"gatewayTimeoutMs":60000}}}"#,
        )
        .unwrap();
        store::upsert_installed_plugin(&db, &record).unwrap();
        assert_eq!(
            host.gateway_hooks_begin_timeout(),
            Duration::from_secs(31),
            "a package default caps at 30s, plus the 1s reply allowance"
        );

        let mut with_user_option = record.clone();
        with_user_option.options = json!({ "gatewayTimeoutMs": 600_000 });
        store::upsert_installed_plugin(&db, &with_user_option).unwrap();
        assert_eq!(
            host.gateway_hooks_begin_timeout(),
            Duration::from_secs(301),
            "the user-saved option caps at 5 minutes"
        );

        let mut disabled = with_user_option.clone();
        disabled.enabled = false;
        store::upsert_installed_plugin(&db, &disabled).unwrap();
        assert_eq!(
            host.gateway_hooks_begin_timeout(),
            Duration::from_secs(11),
            "a disabled hook plugin contributes no timeout"
        );
    }

    #[test]
    fn keep_noted_retains_failed_plugin_sets_until_reloaded_or_removed() {
        let previous_tools = vec![PluginToolSet {
            spec: "demo".to_string(),
            tools: vec![PluginToolDef {
                name: "search".to_string(),
                description: "Search".to_string(),
                parameters: json!({ "type": "object" }),
            }],
            reads_skills: true,
        }];
        let previous_searches = vec![PluginSearchSet {
            spec: "demo".to_string(),
            searches: vec![PluginSearchDef {
                id: "web".to_string(),
                name: "Web".to_string(),
                keys_url: String::new(),
                key_optional: false,
                no_key: true,
                need_url: false,
                auth: String::new(),
                searches: true,
                reads: false,
                default_fallback_only: false,
                default_modes: Vec::new(),
                read_priority: false,
            }],
        }];

        // A load error keeps what the plugin gave last time.
        let (tools, searches, errors) = collect_loaded_plugin_sets(
            &[json!({ "spec": "demo", "error": "boom" })],
            &previous_tools,
            &previous_searches,
        );
        assert_eq!(tools, previous_tools);
        assert_eq!(searches, previous_searches);
        assert_eq!(errors, vec![("demo".to_string(), "boom".to_string())]);

        // A successful reload with no exports drops them.
        let (tools, searches, errors) =
            collect_loaded_plugin_sets(&[json!({ "spec": "demo" })], &previous_tools, &previous_searches);
        assert!(tools.is_empty());
        assert!(searches.is_empty());
        assert!(errors.is_empty());

        // A disabled/uninstalled plugin is absent from the list and dropped.
        let (tools, searches, _) =
            collect_loaded_plugin_sets(&[], &previous_tools, &previous_searches);
        assert!(tools.is_empty());
        assert!(searches.is_empty());

        // A successful reload replaces them with the new exports.
        let (tools, searches, _) = collect_loaded_plugin_sets(
            &[json!({
                "spec": "demo",
                "tools": [{ "name": "fresh", "description": "Fresh" }],
                "searches": [{ "id": "fresh", "noKey": true }]
            })],
            &previous_tools,
            &previous_searches,
        );
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tools[0].name, "fresh");
        assert_eq!(searches.len(), 1);
        assert_eq!(searches[0].searches[0].id, "fresh");
        assert!(searches[0].searches[0].no_key);
    }
}
