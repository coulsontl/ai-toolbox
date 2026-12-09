//! The in-process JavaScript sandbox for CLI agent plugins.
//!
//! Agent plugins only run at takeover / restore / catalog time, not on the
//! gateway hot path, so every call gets a fresh runtime. That keeps the engine
//! simple and leak-free at the cost of one module compile per call. Limits
//! mirror the Magpie middleware sandbox: 32 MiB memory, 512 KiB stack, and a
//! hard interrupt deadline.
//!
//! Imports are restricted to relative files inside the plugin's own directory;
//! there is no `node_modules` resolution and no host API for files or network.
//! The Rust host performs every read and write after validating the paths the
//! plugin declared.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::ops::Bound;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use rquickjs::function::Opt;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{Context, Ctx, Function, Module, Object, Runtime, Value};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params_from_iter, Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{json, Value as JsonValue};

const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
const STACK_LIMIT: usize = 512 * 1024;
const LOAD_LIMIT: Duration = Duration::from_millis(1000);
/// Interactive session functions (`listSessions` / `loadSessionMessages` /
/// `searchSessions`) keep this budget; usage scans get [`USAGE_CALL_LIMIT`].
pub const CALL_LIMIT: Duration = Duration::from_millis(2000);
/// Usage scans walk every session file a plugin declares, so they get a more
/// generous budget than the interactive session functions. Memory, stack, the
/// read-only host and the path/SQL guards stay identical.
pub const USAGE_CALL_LIMIT: Duration = Duration::from_millis(15_000);

type ModuleSources = Rc<RefCell<HashMap<PathBuf, String>>>;

struct AgentPathResolver {
    root: PathBuf,
}

impl AgentPathResolver {
    fn new(root: &Path) -> Self {
        Self {
            root: root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
        }
    }
}

impl Resolver for AgentPathResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if !(name.starts_with("./") || name.starts_with("../")) {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                "agent plugins may only import relative files inside their own package",
            ));
        }
        let base_dir = Path::new(base)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let joined = base_dir.join(name);
        let canonical = joined.canonicalize().map_err(|error| {
            rquickjs::Error::new_resolving_message(
                base,
                name,
                format!("cannot resolve '{}': {error}", joined.display()),
            )
        })?;
        if !canonical.starts_with(&self.root) {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                "import escapes the agent package directory",
            ));
        }
        if canonical
            .components()
            .any(|component| component.as_os_str().eq_ignore_ascii_case("node_modules"))
        {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                "importing from node_modules is not supported; bundle the dependency",
            ));
        }
        Ok(canonical.to_string_lossy().to_string())
    }
}

struct AgentModuleLoader {
    sources: ModuleSources,
}

impl Loader for AgentModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, rquickjs::module::Declared>> {
        let path = PathBuf::from(name);
        let source = {
            let mut sources = self.sources.borrow_mut();
            match sources.get(&path) {
                Some(source) => source.clone(),
                None => {
                    let source = std::fs::read_to_string(&path).map_err(|error| {
                        rquickjs::Error::new_loading_message(
                            name,
                            format!("cannot read module: {error}"),
                        )
                    })?;
                    sources.insert(path, source.clone());
                    source
                }
            }
        };
        Module::declare(ctx.clone(), name, source)
    }
}

/// Deadline the interrupt handler reads without touching the runtime.
struct CallDeadline {
    started: Instant,
    deadline_millis: AtomicU64,
    expired: AtomicBool,
}

impl CallDeadline {
    fn install(runtime: &Runtime) -> Arc<Self> {
        let deadline = Arc::new(Self {
            started: Instant::now(),
            deadline_millis: AtomicU64::new(u64::MAX),
            expired: AtomicBool::new(false),
        });
        let handler = deadline.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let elapsed = handler.started.elapsed().as_millis() as u64;
            if elapsed >= handler.deadline_millis.load(Ordering::SeqCst) {
                handler.expired.store(true, Ordering::SeqCst);
                true
            } else {
                false
            }
        })));
        deadline
    }

    fn arm(&self, limit: Duration) {
        let now = self.started.elapsed().as_millis() as u64;
        self.deadline_millis.store(
            now.saturating_add(limit.as_millis() as u64).saturating_add(1),
            Ordering::SeqCst,
        );
        self.expired.store(false, Ordering::SeqCst);
    }

    fn expired(&self) -> bool {
        self.expired.load(Ordering::SeqCst)
    }

    /// Compare the real elapsed time against the armed limit.
    ///
    /// The interrupt handler only runs while JavaScript executes; a long host
    /// primitive can overshoot without ever setting the passive flag. Host
    /// primitives therefore ask this instead of [`Self::expired`].
    fn is_expired(&self) -> bool {
        let elapsed = self.started.elapsed().as_millis() as u64;
        if elapsed >= self.deadline_millis.load(Ordering::SeqCst) {
            self.expired.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// Time left before the armed limit, or `None` once it passed.
    fn remaining(&self) -> Option<Duration> {
        if self.is_expired() {
            return None;
        }
        let allotted = Duration::from_millis(self.deadline_millis.load(Ordering::SeqCst));
        Some(allotted.saturating_sub(self.started.elapsed()))
    }

    /// [`Self::remaining`] with a caller-facing timeout message.
    fn check_remaining(&self, context: &str) -> Result<Duration, String> {
        self.remaining()
            .ok_or_else(|| format!("{context} exceeded its deadline"))
    }
}

fn describe_js_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    match error {
        rquickjs::Error::Exception => {
            let caught = ctx.catch();
            let text = caught
                .as_exception()
                .map(|exception| exception.message().unwrap_or_default())
                .or_else(|| {
                    ctx.json_stringify(caught)
                        .ok()
                        .flatten()
                        .and_then(|value| value.to_string().ok())
                })
                .unwrap_or_else(|| "JavaScript exception".to_string());
            text
        }
        other => other.to_string(),
    }
}

fn install_console(ctx: &Ctx<'_>, label: &str) {
    let Ok(console) = Object::new(ctx.clone()) else {
        return;
    };
    for level in ["log", "info", "warn", "error", "debug"] {
        let label = label.to_string();
        let level_owned = level.to_string();
        let Ok(function) = Function::new(ctx.clone(), move |message: String| {
            log::debug!("agent plugin {label} console.{level_owned}: {message}");
        }) else {
            return;
        };
        let _ = console.set(level, function);
    }
    let _ = ctx.globals().set("console", console);
}

/// Create a runtime, load `entry`, and run `action` while every JS handle is
/// still inside the context closure. Only Rust data may escape.
fn with_module<T>(
    entry: &Path,
    action: impl for<'js> FnOnce(
        &Ctx<'js>,
        &Object<'js>,
        &Arc<CallDeadline>,
    ) -> Result<T, String>,
) -> Result<T, String> {
    with_module_host(entry, |_, _| Ok(()), action)
}

/// Same as [`with_module`], but installs a host object before the plugin module
/// is evaluated. The installer only runs for the session read-only primitives;
/// `connect` / `projectGateway` / `diagnose` never get a host object.
fn with_module_host<T>(
    entry: &Path,
    install_host: impl for<'js> FnOnce(&Ctx<'js>, &Arc<CallDeadline>) -> Result<(), String>,
    action: impl for<'js> FnOnce(
        &Ctx<'js>,
        &Object<'js>,
        &Arc<CallDeadline>,
    ) -> Result<T, String>,
) -> Result<T, String> {
    let root = entry.parent().unwrap_or_else(|| Path::new("."));
    let runtime =
        Runtime::new().map_err(|error| format!("Failed to create JS runtime: {error}"))?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    runtime.set_max_stack_size(STACK_LIMIT);
    runtime.set_loader(
        AgentPathResolver::new(root),
        AgentModuleLoader {
            sources: Rc::new(RefCell::new(HashMap::new())),
        },
    );
    let deadline = CallDeadline::install(&runtime);
    deadline.arm(LOAD_LIMIT);
    let context =
        Context::full(&runtime).map_err(|error| format!("Failed to create JS context: {error}"))?;

    context.with(|ctx| {
        install_console(&ctx, "agent");
        install_host(&ctx, &deadline)?;
        let source = std::fs::read_to_string(entry)
            .map_err(|error| format!("Failed to read '{}': {error}", entry.display()))?;
        let (module, promise) =
            Module::declare(ctx.clone(), entry.to_string_lossy().to_string(), source)
                .map_err(|error| describe_js_error(&ctx, error))?
                .eval()
                .map_err(|error| describe_js_error(&ctx, error))?;
        promise
            .finish::<()>()
            .map_err(|error| describe_js_error(&ctx, error))?;
        if deadline.expired() {
            return Err(format!(
                "Agent module load exceeded {} ms",
                LOAD_LIMIT.as_millis()
            ));
        }
        let namespace = module
            .namespace()
            .map_err(|error| describe_js_error(&ctx, error))?;
        action(&ctx, &namespace, &deadline)
    })
}

fn call_json_function<'js>(
    ctx: &Ctx<'js>,
    namespace: &Object<'js>,
    deadline: &Arc<CallDeadline>,
    name: &str,
    input: &JsonValue,
    limit: Duration,
) -> Result<Option<JsonValue>, String> {
    deadline.arm(limit);
    let value: Value = namespace
        .get(name)
        .map_err(|error| describe_js_error(ctx, error))?;
    let Some(function) = value.into_function() else {
        return Ok(None);
    };
    let input_json =
        serde_json::to_string(input).map_err(|error| format!("Failed to encode plugin input: {error}"))?;
    let argument: Value = ctx
        .eval(format!("({input_json})"))
        .map_err(|error| describe_js_error(ctx, error))?;
    let result: Value = function
        .call((argument,))
        .map_err(|error| describe_js_error(ctx, error))?;
    if result.is_undefined() || result.is_null() {
        return Ok(None);
    }
    let json = ctx
        .json_stringify(result)
        .map_err(|error| describe_js_error(ctx, error))?
        .ok_or_else(|| format!("Agent function '{name}' returned a non-serializable value"))?;
    let text = json
        .to_string()
        .map_err(|error| format!("Failed to read JSON from '{name}': {error}"))?;
    if deadline.is_expired() {
        return Err(format!(
            "Agent function '{name}' exceeded {} ms",
            limit.as_millis()
        ));
    }
    let parsed = serde_json::from_str(&text)
        .map_err(|error| format!("Agent function '{name}' returned invalid JSON: {error}"))?;
    // A host primitive can burn the whole budget without the interrupt
    // handler ever running (it only preempts JavaScript). Re-check the real
    // clock after parsing so a fast JS return cannot hide that overrun.
    if deadline.is_expired() {
        return Err(format!(
            "Agent function '{name}' exceeded {} ms",
            limit.as_millis()
        ));
    }
    Ok(Some(parsed))
}

/// Run the module and return its exported `agent` object.
pub fn read_agent_definition(entry: &Path) -> Result<JsonValue, String> {
    with_module(entry, |ctx, namespace, _deadline| {
        let value: Value = namespace
            .get("agent")
            .map_err(|error| describe_js_error(ctx, error))?;
        if value.is_undefined() {
            return Err("The agent module exports no `agent` object".to_string());
        }
        let json = ctx
            .json_stringify(value)
            .map_err(|error| describe_js_error(ctx, error))?
            .ok_or_else(|| "The exported `agent` is not serializable".to_string())?;
        let text = json
            .to_string()
            .map_err(|error| format!("Failed to read the exported `agent`: {error}"))?;
        serde_json::from_str(&text).map_err(|error| format!("Invalid `agent` export: {error}"))
    })
}

fn has_function(
    ctx: &Ctx<'_>,
    namespace: &Object<'_>,
    name: &str,
) -> Result<bool, String> {
    let value: Value = namespace
        .get(name)
        .map_err(|error| describe_js_error(ctx, error))?;
    Ok(value.into_function().is_some())
}

/// Call `connect(input)` and return its value (or `None` when the module does
/// not export `connect`).
pub fn call_connect(entry: &Path, input: &JsonValue) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "connect", input, CALL_LIMIT)
    })
}

/// Call `projectGateway(input)`, falling back to `connect(input)` when the
/// module does not export the newer entry point.
pub fn call_project_gateway(
    entry: &Path,
    input: &JsonValue,
) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        if has_function(ctx, namespace, "projectGateway")? {
            return call_json_function(
                ctx,
                namespace,
                deadline,
                "projectGateway",
                input,
                CALL_LIMIT,
            );
        }
        call_json_function(ctx, namespace, deadline, "connect", input, CALL_LIMIT)
    })
}

/// Call `projectDirect(input)` and return its value.
pub fn call_project_direct(
    entry: &Path,
    input: &JsonValue,
) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "projectDirect", input, CALL_LIMIT)
    })
}

/// Call `parseConfig(input)` and return its value.
pub fn call_parse_config(
    entry: &Path,
    input: &JsonValue,
) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "parseConfig", input, CALL_LIMIT)
    })
}

/// Call `formatModels(input)` and return its value.
pub fn call_format_models(entry: &Path, input: &JsonValue) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "formatModels", input, CALL_LIMIT)
    })
}

/// Call `diagnose(input)` and return its notice array.
pub fn call_diagnose(entry: &Path, input: &JsonValue) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "diagnose", input, CALL_LIMIT)
    })
}

/// Call `inspectAccount({ raw })` and return its display metadata.
///
/// The result only supplies `{ name, email, planType, subject }` for the
/// account list; the host's credential snapshots always move raw bytes, never
/// anything derived from this object.
pub fn call_inspect_account(
    entry: &Path,
    input: &JsonValue,
) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "inspectAccount", input, CALL_LIMIT)
    })
}

/// One declared session root handed to `host.*`.
#[derive(Clone, Debug)]
pub struct SessionHostRoot {
    pub id: String,
    /// `sqlite` | `dir`.
    pub kind: String,
    pub path: PathBuf,
    pub extensions: Vec<String>,
}

/// Owned reader session shared with the JS host closures.
///
/// `rquickjs` requires host functions to be `'js`, so a borrowed session
/// cannot be captured directly. The caller moves its reader into this cell and
/// keeps a clone: JS handles die with the runtime, after which the caller can
/// still borrow the session and call `shutdown()`.
pub type ReaderSessionHandle =
    Rc<RefCell<Box<dyn crate::plugins::reader::SourceReaderSession>>>;

const MAX_SQLITE_ROWS: usize = 2000;
const MAX_CELL_BYTES: usize = 2 * 1024 * 1024;
/// Hard ceiling for one `sqliteQuery` reply. Reading stops at the first row
/// that would exceed it, so a plugin cannot exhaust host memory with `SELECT *`.
const MAX_TOTAL_QUERY_BYTES: usize = 16 * 1024 * 1024;
/// Wall-clock budget for one query. `progress_handler` aborts long-running
/// reads (for example an expensive FTS scan) without blocking the host.
const SQLITE_QUERY_DEADLINE: Duration = Duration::from_millis(2000);
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(2000);
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
/// Hard ceiling for one directory scan (`listFiles` / `listFilesPage`).
const MAX_LIST_SCAN_ENTRIES: usize = 50_000;
const DEFAULT_LIST_PAGE_SIZE: u32 = 500;
const MAX_LIST_PAGE_SIZE: u32 = 2000;

/// One file as returned by `host.listFiles` / `host.listFilesPage`.
#[derive(Clone, Debug)]
struct ListedFile {
    rel_path: String,
    size: u64,
    modified_nanos: u64,
    file_id: Option<String>,
}

impl ListedFile {
    fn to_json(&self) -> JsonValue {
        let file_id = self.file_id.as_deref().unwrap_or("");
        json!({
            "relPath": &self.rel_path,
            "size": self.size,
            "modifiedMs": self.modified_nanos / 1_000_000,
            // Unix nanoseconds exceed `Number.MAX_SAFE_INTEGER`, so the exact
            // value travels as a decimal string.
            "mtimeNanos": self.modified_nanos.to_string(),
            "fileId": &self.file_id,
            "stamp": format!("{}:{}:{}", self.size, self.modified_nanos, file_id),
        })
    }
}

/// Options accepted by `host.listFilesPage`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ListFilesPageOptions {
    cursor: Option<String>,
    limit: Option<i64>,
    recursive: Option<bool>,
}

/// Options accepted by `host.readFileSlice`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ReadFileSliceOptions {
    offset: Option<i64>,
    max_bytes: Option<i64>,
}


const SESSION_HOST_PRELUDE: &str = r#"
const __hostUnwrap = (text) => {
  const payload = JSON.parse(text);
  if (payload && payload.__error) {
    throw new Error(payload.__error);
  }
  return payload.value;
};
globalThis.host = Object.freeze({
  sqliteQuery(rootId, sql, params) {
    return __hostUnwrap(__hostSqliteQuery(
      String(rootId),
      String(sql),
      JSON.stringify(params === undefined ? [] : params),
    ));
  },
  listFiles(rootId, relDir, maxEntries) {
    return __hostUnwrap(__hostListFiles(
      String(rootId),
      String(relDir === undefined ? "" : relDir),
      maxEntries === undefined ? 2000 : maxEntries,
    ));
  },
  readFileText(rootId, relPath, maxBytes) {
    return __hostUnwrap(__hostReadFileText(
      String(rootId),
      String(relPath),
      maxBytes === undefined ? 8388608 : maxBytes,
    ));
  },
  listFilesPage(rootId, relDir, options) {
    return __hostUnwrap(__hostListFilesPage(
      String(rootId),
      String(relDir === undefined ? "" : relDir),
      JSON.stringify(options === undefined ? {} : options),
    ));
  },
  readFileSlice(rootId, relPath, options) {
    return __hostUnwrap(__hostReadFileSlice(
      String(rootId),
      String(relPath),
      JSON.stringify(options === undefined ? {} : options),
    ));
  },
});
"#;

/// Call one of the session parsing functions with a controlled read-only
/// `host` object. Only `listSessions` / `loadSessionMessages` /
/// `searchSessions` / `collectSessionUsage` reach this path; `connect` /
/// `diagnose` must never see it.
pub fn call_session_function(
    entry: &Path,
    roots: &[SessionHostRoot],
    fn_name: &str,
    input: &JsonValue,
) -> Result<Option<JsonValue>, String> {
    call_session_function_with_limit(entry, roots, fn_name, input, CALL_LIMIT)
}

/// [`call_session_function`] with an explicit deadline. Usage scans use
/// [`USAGE_CALL_LIMIT`]; the interactive session functions keep [`CALL_LIMIT`].
pub fn call_session_function_with_limit(
    entry: &Path,
    roots: &[SessionHostRoot],
    fn_name: &str,
    input: &JsonValue,
    limit: Duration,
) -> Result<Option<JsonValue>, String> {
    call_session_function_with_reader(entry, roots, None, fn_name, input, limit)
}

/// [`call_session_function_with_limit`] backed by a `SourceReader` session.
///
/// When `reader` is `Some`, `host.listFiles` / `host.readFileText` serve the
/// declared `dir` roots through the reader instead of the host file system.
/// `host.sqliteQuery` keeps opening the declared SQLite roots directly. A
/// reader error is surfaced to the plugin (and then to the caller); the host
/// never falls back to native disk reads for a bound target.
pub fn call_session_function_with_reader(
    entry: &Path,
    roots: &[SessionHostRoot],
    reader: Option<ReaderSessionHandle>,
    fn_name: &str,
    input: &JsonValue,
    limit: Duration,
) -> Result<Option<JsonValue>, String> {
    with_session_sandbox(entry, roots, reader, |runner| {
        if !runner.has_function(fn_name)? {
            return Ok(None);
        }
        runner.call_json(fn_name, input, limit)
    })
}

/// One compiled plugin module inside a single sandbox runtime.
///
/// Paged callers compile the module once and invoke several functions on it;
/// module-level state (caches, counters) therefore survives across pages while
/// still disappearing with the runtime at the end of the run.
pub struct SessionSandboxRunner<'js> {
    ctx: Ctx<'js>,
    namespace: Object<'js>,
    deadline: Arc<CallDeadline>,
}

impl<'js> SessionSandboxRunner<'js> {
    /// Whether the module exports `name` as a function.
    pub fn has_function(&self, name: &str) -> Result<bool, String> {
        has_function(&self.ctx, &self.namespace, name)
    }

    /// Call `name(input)` and return its serialized value (`None` for
    /// `undefined` / `null`).
    pub fn call_json(
        &self,
        name: &str,
        input: &JsonValue,
        limit: Duration,
    ) -> Result<Option<JsonValue>, String> {
        call_json_function(
            &self.ctx,
            &self.namespace,
            &self.deadline,
            name,
            input,
            limit,
        )
    }
}

/// Create one runtime, install the read-only session host, evaluate the plugin
/// module once, and run `action` against the exported namespace.
pub fn with_session_sandbox<T>(
    entry: &Path,
    roots: &[SessionHostRoot],
    reader: Option<ReaderSessionHandle>,
    action: impl for<'js> FnOnce(&SessionSandboxRunner<'js>) -> Result<T, String>,
) -> Result<T, String> {
    let roots = Rc::new(roots.to_vec());
    with_module_host(
        entry,
        |ctx, deadline| install_session_host(ctx, roots, reader, deadline),
        |ctx, namespace, deadline| {
            let runner = SessionSandboxRunner {
                ctx: ctx.clone(),
                namespace: namespace.clone(),
                deadline: Arc::clone(deadline),
            };
            action(&runner)
        },
    )
}

/// Bounds one reader-backed host primitive by the caller's remaining budget.
///
/// The real worker checks `operation_deadline` between 100 ms receive slices,
/// so a silent sidecar aborts long before its own idle timeout. Dropping the
/// guard always clears the deadline again, even when the primitive fails.
struct ReaderOperationDeadline {
    reader: ReaderSessionHandle,
}

impl ReaderOperationDeadline {
    fn arm(
        reader: &ReaderSessionHandle,
        deadline: &CallDeadline,
        context: &str,
    ) -> Result<Self, String> {
        let remaining = deadline.check_remaining(context)?;
        reader
            .try_borrow_mut()
            .map_err(|_| format!("{context} is already running"))?
            .set_operation_deadline(Some(Instant::now() + remaining));
        Ok(Self {
            reader: reader.clone(),
        })
    }
}

impl Drop for ReaderOperationDeadline {
    fn drop(&mut self) {
        if let Ok(mut session) = self.reader.try_borrow_mut() {
            session.set_operation_deadline(None);
        }
    }
}

fn install_session_host<'js>(
    ctx: &Ctx<'js>,
    roots: Rc<Vec<SessionHostRoot>>,
    reader: Option<ReaderSessionHandle>,
    deadline: &Arc<CallDeadline>,
) -> Result<(), String> {
    let sqlite_roots = roots.clone();
    let sqlite_deadline = Arc::clone(deadline);
    let sqlite_query = Function::new(
        ctx.clone(),
        move |root_id: String, sql: String, params_json: String| -> String {
            host_json_result(query_sqlite_root(
                &sqlite_roots,
                &root_id,
                &sql,
                &params_json,
                &sqlite_deadline,
            ))
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;

    let list_roots = roots.clone();
    let list_reader = reader.clone();
    let list_deadline = Arc::clone(deadline);
    let list_files = Function::new(
        ctx.clone(),
        move |root_id: String, rel_dir: String, max_entries: Opt<u32>| -> String {
            let max_entries = max_entries.0.unwrap_or(2000);
            host_json_result(match list_reader.as_ref() {
                Some(reader) => list_reader_files(
                    &list_roots,
                    reader,
                    &root_id,
                    &rel_dir,
                    max_entries,
                    &list_deadline,
                ),
                None => list_root_files(
                    &list_roots,
                    &root_id,
                    &rel_dir,
                    max_entries,
                    &list_deadline,
                ),
            })
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;

    let page_roots = roots.clone();
    let page_reader = reader.clone();
    let page_deadline = Arc::clone(deadline);
    let list_files_page = Function::new(
        ctx.clone(),
        move |root_id: String, rel_dir: String, options_json: String| -> String {
            host_json_result(match page_reader.as_ref() {
                Some(reader) => list_reader_files_page(
                    &page_roots,
                    reader,
                    &root_id,
                    &rel_dir,
                    &options_json,
                    &page_deadline,
                ),
                None => list_root_files_page(
                    &page_roots,
                    &root_id,
                    &rel_dir,
                    &options_json,
                    &page_deadline,
                ),
            })
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;

    let read_roots = roots.clone();
    let read_reader = reader.clone();
    let read_deadline = Arc::clone(deadline);
    let read_file = Function::new(
        ctx.clone(),
        move |root_id: String, rel_path: String, max_bytes: Opt<u32>| -> String {
            let max_bytes = max_bytes.0.unwrap_or(8 * 1024 * 1024) as u64;
            host_json_result(match read_reader.as_ref() {
                Some(reader) => read_reader_text(
                    &read_roots,
                    reader,
                    &root_id,
                    &rel_path,
                    max_bytes,
                    &read_deadline,
                ),
                None => read_root_text(
                    &read_roots,
                    &root_id,
                    &rel_path,
                    max_bytes,
                    &read_deadline,
                ),
            })
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;

    let slice_roots = roots;
    let slice_deadline = Arc::clone(deadline);
    let slice_file = Function::new(
        ctx.clone(),
        move |root_id: String, rel_path: String, options_json: String| -> String {
            host_json_result(read_file_slice(
                &slice_roots,
                reader.as_ref(),
                &root_id,
                &rel_path,
                &options_json,
                &slice_deadline,
            ))
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;

    let globals = ctx.globals();
    globals
        .set("__hostSqliteQuery", sqlite_query)
        .map_err(|error| describe_js_error(ctx, error))?;
    globals
        .set("__hostListFiles", list_files)
        .map_err(|error| describe_js_error(ctx, error))?;
    globals
        .set("__hostReadFileText", read_file)
        .map_err(|error| describe_js_error(ctx, error))?;
    globals
        .set("__hostListFilesPage", list_files_page)
        .map_err(|error| describe_js_error(ctx, error))?;
    globals
        .set("__hostReadFileSlice", slice_file)
        .map_err(|error| describe_js_error(ctx, error))?;
    ctx.eval::<(), _>(SESSION_HOST_PRELUDE)
        .map_err(|error| describe_js_error(ctx, error))
}

fn host_json_result(result: Result<JsonValue, String>) -> String {
    let payload = match result {
        Ok(value) => json!({ "value": value }),
        Err(error) => json!({ "__error": error }),
    };
    serde_json::to_string(&payload)
        .unwrap_or_else(|_| "{\"__error\":\"Failed to encode host result\"}".to_string())
}

fn session_root<'a>(
    roots: &'a [SessionHostRoot],
    root_id: &str,
) -> Result<&'a SessionHostRoot, String> {
    roots
        .iter()
        .find(|root| root.id == root_id)
        .ok_or_else(|| format!("Unknown session root '{root_id}'"))
}

fn is_select_statement(sql: &str) -> bool {
    let trimmed = sql.trim_start();
    let Some(rest) = trimmed.get(..6) else {
        return false;
    };
    if !rest.eq_ignore_ascii_case("SELECT") {
        return false;
    }
    match trimmed[6..].chars().next() {
        Some(character) => character.is_whitespace() || character == '(',
        None => false,
    }
}

fn contains_forbidden_sql_keyword(sql: &str) -> Option<&'static str> {
    const FORBIDDEN: &[&str] = &[
        "ATTACH", "PRAGMA", "INSERT", "UPDATE", "DELETE", "REPLACE", "DROP", "CREATE",
        "ALTER", "VACUUM",
    ];
    let tokens = sql.split(|character: char| {
        !(character.is_ascii_alphanumeric() || character == '_')
    });
    for token in tokens {
        if let Some(keyword) = FORBIDDEN
            .iter()
            .find(|keyword| keyword.eq_ignore_ascii_case(token))
        {
            return Some(*keyword);
        }
    }
    None
}

fn json_params_to_sql(params_json: &str) -> Result<Vec<SqlValue>, String> {
    let parsed: JsonValue = serde_json::from_str(params_json)
        .map_err(|error| format!("host.sqliteQuery params must be valid JSON: {error}"))?;
    let JsonValue::Array(items) = parsed else {
        return Err("host.sqliteQuery params must be an array".to_string());
    };
    items
        .into_iter()
        .map(|item| match item {
            JsonValue::Null => Ok(SqlValue::Null),
            JsonValue::String(value) => Ok(SqlValue::Text(value)),
            JsonValue::Number(number) => {
                if let Some(value) = number.as_i64() {
                    Ok(SqlValue::Integer(value))
                } else if let Some(value) = number.as_f64() {
                    Ok(SqlValue::Real(value))
                } else {
                    Err("host.sqliteQuery numbers must be finite".to_string())
                }
            }
            _ => Err(
                "host.sqliteQuery params only accept strings, numbers and null".to_string(),
            ),
        })
        .collect()
}

/// Cap TEXT before allocating: slice the borrowed bytes first, then decode.
fn decode_text_cell(bytes: &[u8]) -> JsonValue {
    let capped = &bytes[..bytes.len().min(MAX_CELL_BYTES)];
    JsonValue::String(String::from_utf8_lossy(capped).into_owned())
}

/// BLOB columns are usually UTF-8 text in these stores. Decode transparently
/// (the Antigravity App `c8`/`c9` trap); invalid UTF-8 becomes null. When the
/// byte cap cuts the final character in half, keep the valid prefix instead of
/// treating the whole cell as corrupt.
fn decode_blob_cell(bytes: &[u8]) -> JsonValue {
    let capped = &bytes[..bytes.len().min(MAX_CELL_BYTES)];
    match std::str::from_utf8(capped) {
        Ok(text) => JsonValue::String(text.to_string()),
        Err(error) if bytes.len() > MAX_CELL_BYTES && error.error_len().is_none() => {
            JsonValue::String(String::from_utf8_lossy(capped).into_owned())
        }
        Err(_) => JsonValue::Null,
    }
}

/// Approximate serialized size of one cell, used for the total reply budget
/// without serializing every row twice.
fn cell_json_bytes(value: &JsonValue) -> usize {
    match value {
        JsonValue::String(text) => text.len() + 2,
        JsonValue::Number(_) => 24,
        JsonValue::Null | JsonValue::Bool(_) => 4,
        JsonValue::Array(_) | JsonValue::Object(_) => 64,
    }
}

fn query_sqlite_root(
    roots: &[SessionHostRoot],
    root_id: &str,
    sql: &str,
    params_json: &str,
    deadline: &Arc<CallDeadline>,
) -> Result<JsonValue, String> {
    let remaining = deadline.check_remaining("host.sqliteQuery")?;
    let effective_deadline = SQLITE_QUERY_DEADLINE.min(remaining);
    let root = session_root(roots, root_id)?;
    if root.kind != "sqlite" {
        return Err(format!("Session root '{root_id}' is not a SQLite root"));
    }
    if !is_select_statement(sql) {
        return Err("host.sqliteQuery only accepts SELECT statements".to_string());
    }
    if sql.contains(';') {
        return Err("host.sqliteQuery does not accept semicolons".to_string());
    }
    if let Some(keyword) = contains_forbidden_sql_keyword(sql) {
        return Err(format!(
            "host.sqliteQuery does not accept the '{keyword}' keyword"
        ));
    }
    let params = json_params_to_sql(params_json)?;
    if !root.path.exists() {
        return Ok(JsonValue::Array(Vec::new()));
    }

    let connection = Connection::open_with_flags(
        &root.path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| {
        format!(
            "Failed to open session database '{}' read-only: {error}",
            root.path.display()
        )
    })?;
    connection
        .busy_timeout(SQLITE_BUSY_TIMEOUT.min(remaining))
        .map_err(|error| format!("Failed to configure session database timeout: {error}"))?;
    let started = Instant::now();
    let query_deadline = Arc::clone(deadline);
    connection
        .progress_handler(
            10_000,
            Some(move || {
                started.elapsed() >= effective_deadline || query_deadline.is_expired()
            }),
        )
        .map_err(|error| format!("Failed to install session query deadline: {error}"))?;
    connection
        .execute_batch("PRAGMA query_only = ON;")
        .map_err(|error| format!("Failed to enforce read-only mode: {error}"))?;

    let mut statement = connection
        .prepare(sql)
        .map_err(|error| format!("Failed to prepare session query: {error}"))?;
    let column_names: Vec<String> = statement
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut rows = statement
        .query(params_from_iter(params.iter()))
        .map_err(|error| format!("Failed to run session query: {error}"))?;

    let mut output = Vec::new();
    let mut total_bytes = 0usize;
    while let Some(row) = rows
        .next()
        .map_err(|error| format!("Failed to read session row: {error}"))?
    {
        if output.len() >= MAX_SQLITE_ROWS {
            break;
        }
        let mut object = serde_json::Map::new();
        let mut row_bytes = 0usize;
        for (index, column_name) in column_names.iter().enumerate() {
            let value = match row
                .get_ref(index)
                .map_err(|error| format!("Failed to read column '{column_name}': {error}"))?
            {
                rusqlite::types::ValueRef::Null => JsonValue::Null,
                rusqlite::types::ValueRef::Integer(value) => json!(value),
                rusqlite::types::ValueRef::Real(value) => serde_json::Number::from_f64(value)
                    .map(JsonValue::Number)
                    .unwrap_or(JsonValue::Null),
                rusqlite::types::ValueRef::Text(bytes) => decode_text_cell(bytes),
                rusqlite::types::ValueRef::Blob(bytes) => decode_blob_cell(bytes),
            };
            row_bytes += column_name.len() + 8 + cell_json_bytes(&value);
            object.insert(column_name.clone(), value);
        }
        // Stop at the first row that would overflow the reply budget instead
        // of silently allocating an unbounded result set.
        if total_bytes + row_bytes > MAX_TOTAL_QUERY_BYTES {
            break;
        }
        total_bytes += row_bytes;
        output.push(JsonValue::Object(object));
    }
    Ok(JsonValue::Array(output))
}

fn checked_session_relative_path(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(format!("Session path '{raw}' must be relative"));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            _ => {
                return Err(format!(
                    "Session path '{raw}' must not contain '..' or a root prefix"
                ))
            }
        }
    }
    Ok(normalized)
}

fn metadata_fields(metadata: &std::fs::Metadata) -> (u64, u64, Option<String>) {
    let modified_nanos = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    (metadata.len(), modified_nanos, native_file_id(metadata))
}

#[cfg(unix)]
fn native_file_id(metadata: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    Some(format!("{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn native_file_id(_metadata: &std::fs::Metadata) -> Option<String> {
    None
}

fn extension_allowed(path: &Path, extensions: &[String]) -> bool {
    if extensions.is_empty() {
        return true;
    }
    path.extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| extensions.iter().any(|allowed| allowed == &extension))
}

/// POSIX-style path relative to the canonical root; `None` for non-normal
/// components or the root itself.
fn native_relative_posix(canonical_root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(canonical_root).ok()?;
    let mut segments = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => segments.push(part.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    (!segments.is_empty()).then(|| segments.join("/"))
}

fn listed_file_from_metadata(canonical_root: &Path, path: &Path) -> Option<ListedFile> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let (size, modified_nanos, file_id) = metadata_fields(&metadata);
    Some(ListedFile {
        rel_path: native_relative_posix(canonical_root, path)?,
        size,
        modified_nanos,
        file_id,
    })
}

/// Collect the listing of one native directory.
///
/// `recursive` walks subdirectories while skipping symbolic links; both modes
/// stop after [`MAX_LIST_SCAN_ENTRIES`] visited entries. The returned flag is
/// `true` when the scan hit that ceiling, so pagination can never claim the
/// listing is complete.
fn collect_native_listing(
    canonical_root: &Path,
    directory: &Path,
    extensions: &[String],
    recursive: bool,
    deadline: &CallDeadline,
) -> Result<(BTreeMap<String, ListedFile>, bool), String> {
    let mut files = BTreeMap::new();
    let mut scanned = 0usize;
    let mut hit_limit = false;

    if recursive {
        for entry in walkdir::WalkDir::new(directory).follow_links(false) {
            if scanned % 128 == 0 && deadline.is_expired() {
                return Err("host.listFiles exceeded its deadline".to_string());
            }
            if scanned >= MAX_LIST_SCAN_ENTRIES || files.len() >= MAX_LIST_SCAN_ENTRIES {
                hit_limit = true;
                break;
            }
            scanned += 1;
            let Ok(entry) = entry else {
                continue;
            };
            let file_type = entry.file_type();
            if file_type.is_symlink() || !file_type.is_file() {
                continue;
            }
            if !extension_allowed(entry.path(), extensions) {
                continue;
            }
            let Some(file) = listed_file_from_metadata(canonical_root, entry.path()) else {
                continue;
            };
            files.insert(file.rel_path.clone(), file);
            if files.len() >= MAX_LIST_SCAN_ENTRIES {
                hit_limit = true;
                break;
            }
        }
    } else {
        let entries = std::fs::read_dir(directory)
            .map_err(|error| format!("Failed to read session directory: {error}"))?;
        for entry in entries {
            if scanned % 128 == 0 && deadline.is_expired() {
                return Err("host.listFiles exceeded its deadline".to_string());
            }
            if scanned >= MAX_LIST_SCAN_ENTRIES || files.len() >= MAX_LIST_SCAN_ENTRIES {
                hit_limit = true;
                break;
            }
            scanned += 1;
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // `file_type()` never follows links; a symlink is skipped so it
            // cannot escape the declared root.
            if file_type.is_symlink() || !file_type.is_file() {
                continue;
            }
            if !extension_allowed(&entry.path(), extensions) {
                continue;
            }
            let Some(file) = listed_file_from_metadata(canonical_root, &entry.path()) else {
                continue;
            };
            files.insert(file.rel_path.clone(), file);
            if files.len() >= MAX_LIST_SCAN_ENTRIES {
                hit_limit = true;
                break;
            }
        }
    }
    Ok((files, hit_limit))
}

fn empty_list_page() -> JsonValue {
    json!({
        "entries": [],
        "total": 0,
        "truncated": false,
        "nextCursor": null,
    })
}

fn paginate_list_entries(
    files: BTreeMap<String, ListedFile>,
    scan_hit_limit: bool,
    options: &ListFilesPageOptions,
) -> JsonValue {
    let limit = options
        .limit
        .unwrap_or(i64::from(DEFAULT_LIST_PAGE_SIZE))
        .clamp(1, i64::from(MAX_LIST_PAGE_SIZE)) as usize;
    let total = files.len();
    let start = match options
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|cursor| !cursor.is_empty())
    {
        Some(cursor) => Bound::Excluded(cursor.to_string()),
        None => Bound::Unbounded,
    };
    let mut page: Vec<ListedFile> = files
        .range((start, Bound::Unbounded))
        .take(limit + 1)
        .map(|(_, file)| file.clone())
        .collect();
    let has_more = page.len() > limit;
    page.truncate(limit);
    let truncated = has_more || scan_hit_limit;
    // Only emit a continuation cursor when this window actually holds another
    // entry after `page`; hitting the 50,000-entry scan ceiling sets
    // `truncated = true` without sending the caller on a guaranteed-empty page.
    let next_cursor = has_more
        .then(|| page.last().map(|file| file.rel_path.clone()))
        .flatten();
    json!({
        "entries": page.iter().map(ListedFile::to_json).collect::<Vec<_>>(),
        "total": total,
        "truncated": truncated,
        "nextCursor": next_cursor,
    })
}

fn parse_page_options(options_json: &str) -> Result<ListFilesPageOptions, String> {
    let trimmed = options_json.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(ListFilesPageOptions::default());
    }
    serde_json::from_str(trimmed)
        .map_err(|error| format!("host.listFilesPage options must be a valid object: {error}"))
}

fn list_root_files(
    roots: &[SessionHostRoot],
    root_id: &str,
    rel_dir: &str,
    max_entries: u32,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    deadline.check_remaining("host.listFiles")?;
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
    if !root.path.exists() {
        return Ok(JsonValue::Array(Vec::new()));
    }
    let relative = checked_session_relative_path(rel_dir)?;
    let directory = root.path.join(&relative);
    let Ok(canonical_root) = root.path.canonicalize() else {
        return Ok(JsonValue::Array(Vec::new()));
    };
    let Ok(canonical_directory) = directory.canonicalize() else {
        return Ok(JsonValue::Array(Vec::new()));
    };
    if !canonical_directory.starts_with(&canonical_root) {
        return Err(format!("Session path '{rel_dir}' escapes its declared root"));
    }

    // Scan a bounded, deterministic prefix of the directory before applying
    // the caller limit: a read-dir order `break` used to truncate before the
    // sort and returned an arbitrary subset.
    let (files, _) = collect_native_listing(
        &canonical_root,
        &canonical_directory,
        &root.extensions,
        false,
        deadline,
    )?;
    let limit = (max_entries as usize).min(MAX_LIST_PAGE_SIZE as usize);
    Ok(JsonValue::Array(
        files
            .values()
            .take(limit)
            .map(ListedFile::to_json)
            .collect(),
    ))
}

fn list_root_files_page(
    roots: &[SessionHostRoot],
    root_id: &str,
    rel_dir: &str,
    options_json: &str,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    deadline.check_remaining("host.listFilesPage")?;
    let options = parse_page_options(options_json)?;
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
    let relative = checked_session_relative_path(rel_dir)?;
    let Ok(canonical_root) = root.path.canonicalize() else {
        return Ok(empty_list_page());
    };
    let directory = root.path.join(&relative);
    let Ok(canonical_directory) = directory.canonicalize() else {
        return Ok(empty_list_page());
    };
    if !canonical_directory.starts_with(&canonical_root) {
        return Err(format!("Session path '{rel_dir}' escapes its declared root"));
    }
    if !canonical_directory.is_dir() {
        return Ok(empty_list_page());
    }
    let (files, hit_limit) = collect_native_listing(
        &canonical_root,
        &canonical_directory,
        &root.extensions,
        options.recursive.unwrap_or(true),
        deadline,
    )?;
    Ok(paginate_list_entries(files, hit_limit, &options))
}

/// Host-side reads are copied in 64 KiB slices so the caller deadline is
/// checked between them instead of after a whole-file `read_to_end`.
const HOST_READ_CHUNK_BYTES: usize = 64 * 1024;

fn read_limited_stream(
    reader: &mut impl Read,
    limit: u64,
    deadline: &CallDeadline,
    context: &str,
) -> Result<Vec<u8>, String> {
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; HOST_READ_CHUNK_BYTES];
    while (buffer.len() as u64) < limit {
        if deadline.is_expired() {
            return Err(format!("{context} exceeded its deadline"));
        }
        let want = HOST_READ_CHUNK_BYTES.min((limit - buffer.len() as u64) as usize);
        let read = reader
            .read(&mut chunk[..want])
            .map_err(|error| format!("Failed to read {context}: {error}"))?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    Ok(buffer)
}

fn skip_stream(
    reader: &mut impl Read,
    amount: u64,
    deadline: &CallDeadline,
    context: &str,
) -> Result<u64, String> {
    let mut chunk = vec![0u8; HOST_READ_CHUNK_BYTES];
    let mut skipped = 0u64;
    while skipped < amount {
        if deadline.is_expired() {
            return Err(format!("{context} exceeded its deadline"));
        }
        let want = HOST_READ_CHUNK_BYTES.min((amount - skipped) as usize);
        let read = reader
            .read(&mut chunk[..want])
            .map_err(|error| format!("Failed to read {context}: {error}"))?;
        if read == 0 {
            break;
        }
        skipped += read as u64;
    }
    Ok(skipped)
}

fn drain_stream(
    reader: &mut impl Read,
    deadline: &CallDeadline,
    context: &str,
) -> Result<(), String> {
    let mut chunk = vec![0u8; HOST_READ_CHUNK_BYTES];
    loop {
        if deadline.is_expired() {
            return Err(format!("{context} exceeded its deadline"));
        }
        let read = reader
            .read(&mut chunk)
            .map_err(|error| format!("Failed to read {context}: {error}"))?;
        if read == 0 {
            return Ok(());
        }
    }
}

fn read_root_text(
    roots: &[SessionHostRoot],
    root_id: &str,
    rel_path: &str,
    max_bytes: u64,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    deadline.check_remaining("host.readFileText")?;
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
    let relative = checked_session_relative_path(rel_path)?;
    let path = root.path.join(relative);
    if !path.exists() {
        return Ok(JsonValue::Null);
    }
    let canonical_root = root
        .path
        .canonicalize()
        .map_err(|error| format!("Cannot resolve session root '{}': {error}", root.path.display()))?;
    let canonical_path = path
        .canonicalize()
        .map_err(|error| format!("Cannot resolve session file '{rel_path}': {error}"))?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err(format!("Session path '{rel_path}' escapes its declared root"));
    }

    let limit = max_bytes.min(MAX_READ_BYTES);
    let mut file = std::fs::File::open(&canonical_path)
        .map_err(|error| format!("Failed to open session file '{rel_path}': {error}"))?;
    let buffer = read_limited_stream(
        &mut file,
        limit,
        deadline,
        &format!("session file '{rel_path}'"),
    )?;
    Ok(JsonValue::String(
        String::from_utf8_lossy(&buffer).into_owned(),
    ))
}

/// A slice reply shared by the native and reader-backed implementations.
fn file_slice_json(
    text: String,
    offset: u64,
    bytes_read: u64,
    total_size: u64,
    eof: bool,
) -> JsonValue {
    let next_offset = offset.saturating_add(bytes_read);
    json!({
        "text": text,
        "offset": offset,
        "bytesRead": bytes_read,
        "nextOffset": next_offset,
        "totalSize": total_size,
        "eof": eof,
        "truncated": !eof,
    })
}

/// Drop a trailing incomplete UTF-8 sequence from a non-final slice.
///
/// Only the final 1–3 continuation bytes leading back to a multi-byte lead are
/// Align the trailing bytes of a non-EOF slice to a UTF-8 character boundary.
///
/// Normally an incomplete trailing multi-byte sequence is retracted so the next
/// slice begins on its lead byte. When `maxBytes` was smaller than the first
/// character (1..=3 bytes) so retracting would leave an empty slice, up to 3
/// completion bytes are read from `source` instead so `nextOffset` still lands
/// on a valid character boundary and concatenating slices reproduces the file.
fn align_utf8_slice_tail(
    bytes: &mut Vec<u8>,
    source: &mut impl Read,
    deadline: &CallDeadline,
    label: &str,
) -> Result<(), String> {
    if bytes.is_empty() {
        return Ok(());
    }
    let mut start = bytes.len();
    let mut continuations = 0usize;
    while start > 0 && continuations < 3 && (bytes[start - 1] & 0xC0) == 0x80 {
        start -= 1;
        continuations += 1;
    }
    if start == 0 {
        return Ok(());
    }
    let lead = bytes[start - 1];
    let needed = match lead {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return Ok(()),
    };
    let available = bytes.len() - (start - 1);
    if available < needed {
        let truncate_to = start - 1;
        if truncate_to > 0 {
            bytes.truncate(truncate_to);
        } else {
            let missing = (needed - available) as u64;
            let extra = read_limited_stream(source, missing, deadline, label)?;
            bytes.extend_from_slice(&extra);
        }
    }
    Ok(())
}

fn parse_read_slice_options(options_json: &str) -> Result<(u64, u64), String> {
    let trimmed = options_json.trim();
    let options: ReadFileSliceOptions = if trimmed.is_empty() || trimmed == "null" {
        ReadFileSliceOptions::default()
    } else {
        serde_json::from_str(trimmed).map_err(|error| {
            format!("host.readFileSlice options must be a valid object: {error}")
        })?
    };
    let offset = options.offset.unwrap_or(0);
    if offset < 0 {
        return Err("host.readFileSlice offset must be non-negative".to_string());
    }
    let max_bytes = options
        .max_bytes
        .unwrap_or(MAX_READ_BYTES as i64)
        .clamp(1, MAX_READ_BYTES as i64);
    Ok((offset as u64, max_bytes as u64))
}

fn read_file_slice(
    roots: &[SessionHostRoot],
    reader: Option<&ReaderSessionHandle>,
    root_id: &str,
    rel_path: &str,
    options_json: &str,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    let (offset, max_bytes) = parse_read_slice_options(options_json)?;
    match reader {
        Some(reader) => read_reader_slice(
            roots,
            reader,
            root_id,
            rel_path,
            offset,
            max_bytes,
            deadline,
        ),
        None => read_root_slice(roots, root_id, rel_path, offset, max_bytes, deadline),
    }
}

fn read_root_slice(
    roots: &[SessionHostRoot],
    root_id: &str,
    rel_path: &str,
    offset: u64,
    max_bytes: u64,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    deadline.check_remaining("host.readFileSlice")?;
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
    let relative = checked_session_relative_path(rel_path)?;
    let path = root.path.join(relative);
    if !path.exists() {
        return Ok(JsonValue::Null);
    }
    let canonical_root = root
        .path
        .canonicalize()
        .map_err(|error| format!("Cannot resolve session root '{}': {error}", root.path.display()))?;
    let canonical_path = path
        .canonicalize()
        .map_err(|error| format!("Cannot resolve session file '{rel_path}': {error}"))?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err(format!("Session path '{rel_path}' escapes its declared root"));
    }

    let mut file = std::fs::File::open(&canonical_path)
        .map_err(|error| format!("Failed to open session file '{rel_path}': {error}"))?;
    let total_size = file
        .metadata()
        .map_err(|error| format!("Failed to stat session file '{rel_path}': {error}"))?
        .len();
    if offset >= total_size {
        return Ok(file_slice_json(
            String::new(),
            offset,
            0,
            total_size,
            true,
        ));
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("Failed to seek session file '{rel_path}': {error}"))?;
    let limit = max_bytes.min(MAX_READ_BYTES);
    let label = format!("session file '{rel_path}'");
    let mut buffer = read_limited_stream(&mut file, limit, deadline, &label)?;
    let eof = offset.saturating_add(buffer.len() as u64) >= total_size;
    if !eof {
        align_utf8_slice_tail(&mut buffer, &mut file, deadline, &label)?;
    }
    let bytes_read = buffer.len() as u64;
    Ok(file_slice_json(
        String::from_utf8_lossy(&buffer).into_owned(),
        offset,
        bytes_read,
        total_size,
        eof || offset.saturating_add(bytes_read) >= total_size,
    ))
}

/// POSIX spelling of a checked relative directory (`a/b`, empty for the root).
fn posix_session_dir(raw: &str) -> Result<String, String> {
    let relative = checked_session_relative_path(raw)?;
    Ok(relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/"))
}

/// `host.listFiles` backed by a `SourceReader` session.
///
/// Discovery is recursive by protocol, so an empty `relDir` returns the whole
/// discovered list and a non-empty one keeps entries below that directory
/// prefix. Results keep the native entry shape and stay sorted and capped at
/// 2000 entries. A missing root is an empty list; every other reader failure is
/// raised, never silently served from disk.
fn list_reader_files(
    roots: &[SessionHostRoot],
    reader: &ReaderSessionHandle,
    root_id: &str,
    rel_dir: &str,
    max_entries: u32,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
    let _deadline_guard = ReaderOperationDeadline::arm(reader, deadline, "host.listFiles")?;
    let relative_dir = posix_session_dir(rel_dir)?;
    let extensions: Vec<&str> = root.extensions.iter().map(String::as_str).collect();
    let discovered = match reader.borrow_mut().discover(root_id, &extensions) {
        Ok(files) => files,
        Err(error) if error.code() == "not_found" => return Ok(JsonValue::Array(Vec::new())),
        Err(error) => {
            return Err(format!(
                "Reader '{root_id}' could not list files: {error}"
            ))
        }
    };
    let prefix = (!relative_dir.is_empty()).then(|| format!("{relative_dir}/"));
    let limit = (max_entries as usize).min(MAX_LIST_PAGE_SIZE as usize);
    let mut files: Vec<ListedFile> = discovered
        .into_iter()
        .filter(|file| {
            prefix
                .as_ref()
                .is_none_or(|prefix| file.rel_path.starts_with(prefix))
        })
        .take(MAX_LIST_SCAN_ENTRIES)
        .map(|file| ListedFile {
            rel_path: file.rel_path,
            size: file.size,
            modified_nanos: file.modified_nanos,
            file_id: file.file_id,
        })
        .collect();
    files.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
    files.truncate(limit);
    Ok(JsonValue::Array(
        files.iter().map(ListedFile::to_json).collect(),
    ))
}

/// `host.listFilesPage` backed by a `SourceReader` session.
fn list_reader_files_page(
    roots: &[SessionHostRoot],
    reader: &ReaderSessionHandle,
    root_id: &str,
    rel_dir: &str,
    options_json: &str,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    let options = parse_page_options(options_json)?;
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
    let _deadline_guard =
        ReaderOperationDeadline::arm(reader, deadline, "host.listFilesPage")?;
    let relative_dir = posix_session_dir(rel_dir)?;
    let extensions: Vec<&str> = root.extensions.iter().map(String::as_str).collect();
    let discovered = match reader.borrow_mut().discover(root_id, &extensions) {
        Ok(files) => files,
        Err(error) if error.code() == "not_found" => return Ok(empty_list_page()),
        Err(error) => {
            return Err(format!(
                "Reader '{root_id}' could not list files: {error}"
            ))
        }
    };
    let recursive = options.recursive.unwrap_or(true);
    let prefix = (!relative_dir.is_empty()).then(|| format!("{relative_dir}/"));
    let mut files = BTreeMap::new();
    let mut hit_limit = false;
    for file in discovered {
        if files.len() >= MAX_LIST_SCAN_ENTRIES {
            hit_limit = true;
            break;
        }
        // `discover` is recursive, so a direct-child page has to drop entries
        // that still contain a separator after the (possibly empty) prefix.
        let rest = match prefix.as_deref() {
            None => file.rel_path.as_str(),
            Some(prefix) => match file.rel_path.strip_prefix(prefix) {
                Some(rest) => rest,
                None => continue,
            },
        };
        if !recursive && rest.contains('/') {
            continue;
        }
        files.insert(
            file.rel_path.clone(),
            ListedFile {
                rel_path: file.rel_path,
                size: file.size,
                modified_nanos: file.modified_nanos,
                file_id: file.file_id,
            },
        );
    }
    if files.len() >= MAX_LIST_SCAN_ENTRIES {
        hit_limit = true;
    }
    Ok(paginate_list_entries(files, hit_limit, &options))
}

/// `host.readFileText` backed by a `SourceReader` session.
///
/// The opened stream is read up to `max_bytes` (capped by [`MAX_READ_BYTES`]),
/// then drained so the worker reaches `read_end` and stays usable for the next
/// file in the same plugin call. A `not_found` stream maps to `null` (native
/// semantics); any other error is raised.
fn read_reader_text(
    roots: &[SessionHostRoot],
    reader: &ReaderSessionHandle,
    root_id: &str,
    rel_path: &str,
    max_bytes: u64,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
    let _deadline_guard = ReaderOperationDeadline::arm(reader, deadline, "host.readFileText")?;
    let normalized = posix_session_dir(rel_path)?;
    let mut stream = match reader.borrow_mut().open_read(root_id, &normalized) {
        Ok(stream) => stream,
        Err(error) if error.code() == "not_found" => return Ok(JsonValue::Null),
        Err(error) => {
            return Err(format!(
                "Reader '{root_id}' could not open '{normalized}': {error}"
            ))
        }
    };
    let limit = max_bytes.min(MAX_READ_BYTES);
    let buffer = read_limited_stream(
        &mut stream,
        limit,
        deadline,
        &format!("reader file '{normalized}'"),
    )?;
    // Draining keeps the sidecar synchronized for the next `open_read` and
    // finishes the SHA-256 verification on truncated reads; surface any error
    // instead of returning unverified bytes.
    drain_stream(
        &mut stream,
        deadline,
        &format!("reader file '{normalized}'"),
    )?;
    Ok(JsonValue::String(
        String::from_utf8_lossy(&buffer).into_owned(),
    ))
}

/// `host.readFileSlice` backed by a `SourceReader` session.
fn read_reader_slice(
    roots: &[SessionHostRoot],
    reader: &ReaderSessionHandle,
    root_id: &str,
    rel_path: &str,
    offset: u64,
    max_bytes: u64,
    deadline: &CallDeadline,
) -> Result<JsonValue, String> {
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
    let _deadline_guard = ReaderOperationDeadline::arm(reader, deadline, "host.readFileSlice")?;
    let normalized = posix_session_dir(rel_path)?;
    let limit = max_bytes.min(MAX_READ_BYTES);
    // Request at least 4 bytes from range-capable readers so a tiny `maxBytes`
    // (1..=3) still has the remaining bytes needed to finish a leading
    // multi-byte UTF-8 character cleanly.
    let mut range_stream = match reader.borrow_mut().open_read_range(
        root_id,
        &normalized,
        offset,
        Some(limit.max(4)),
    ) {
        Ok(stream) => stream,
        Err(error) if error.code() == "not_found" => return Ok(JsonValue::Null),
        Err(error) => {
            return Err(format!(
                "Reader '{root_id}' could not open '{normalized}': {error}"
            ))
        }
    };
    let total_size = range_stream.total_size;
    if offset >= total_size {
        // Finish the opened stream so the sidecar stays synchronized and the
        // SHA-256 verification still runs.
        drain_stream(
            &mut range_stream.stream,
            deadline,
            &format!("reader file '{normalized}'"),
        )?;
        return Ok(file_slice_json(String::new(), offset, 0, total_size, true));
    }
    if range_stream.stream_offset < offset {
        let skip = offset - range_stream.stream_offset;
        let skipped = skip_stream(
            &mut range_stream.stream,
            skip,
            deadline,
            &format!("reader file '{normalized}'"),
        )?;
        if skipped < skip {
            return Err(format!(
                "Reader file '{normalized}' ended before the requested offset {offset}"
            ));
        }
    }
    let label = format!("reader file '{normalized}'");
    let mut buffer = read_limited_stream(
        &mut range_stream.stream,
        limit,
        deadline,
        &label,
    )?;
    let eof = offset.saturating_add(buffer.len() as u64) >= total_size;
    if !eof {
        align_utf8_slice_tail(&mut buffer, &mut range_stream.stream, deadline, &label)?;
    }
    // Drain the rest of the opened range so the worker reaches `read_end` and
    // the full SHA-256 verification runs; never swallow a stream error.
    drain_stream(&mut range_stream.stream, deadline, &label)?;
    let bytes_read = buffer.len() as u64;
    Ok(file_slice_json(
        String::from_utf8_lossy(&buffer).into_owned(),
        offset,
        bytes_read,
        total_size,
        eof || offset.saturating_add(bytes_read) >= total_size,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::reader::{
        DiscoveredFile, FileMeta, ReaderError, ReaderRangeStream, ReaderStream, SourceReaderSession,
    };
    use std::fs;
    use std::io::Cursor;
    use std::sync::atomic::AtomicUsize;

    fn write_plugin(dir: &Path, source: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("agent.js"), source).unwrap();
    }

    const LIST_PLUGIN_JS: &str = r#"
        export function list() {
          return host.listFiles("logs", "", 100);
        }
        export function page(options) {
          return host.listFilesPage("logs", "", options);
        }
        export function pageDir({ relDir, options }) {
          return host.listFilesPage("logs", relDir, options);
        }
        export function slice({ relPath, options }) {
          return host.readFileSlice("logs", relPath, options);
        }
        export function read() {
          return host.readFileText("logs", "a.jsonl", 100);
        }
    "#;

    struct FakeReader {
        files: Vec<(String, Vec<u8>)>,
        file_id: Option<String>,
        modified_nanos: u64,
        range_capable: bool,
        discover_calls: Option<Arc<AtomicUsize>>,
        /// Simulates a worker that never answers in time.
        block_for: Option<Duration>,
        operation_deadline: Option<Instant>,
    }

    impl FakeReader {
        fn new(files: &[(&str, &str)]) -> Self {
            Self {
                files: files
                    .iter()
                    .map(|(path, content)| (path.to_string(), content.as_bytes().to_vec()))
                    .collect(),
                file_id: None,
                modified_nanos: 1_700_000_000_123_456_789,
                range_capable: false,
                discover_calls: None,
                block_for: None,
                operation_deadline: None,
            }
        }

        /// Sleep in short slices until the simulated work finishes, but stop
        /// as soon as the sandbox-installed operation deadline passes.
        fn simulate_slow_host_call(&self, context: &str) -> Result<(), ReaderError> {
            let Some(block_for) = self.block_for else {
                return Ok(());
            };
            let started = Instant::now();
            loop {
                if self
                    .operation_deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    return Err(ReaderError::timeout(format!(
                        "{context} exceeded the caller deadline"
                    )));
                }
                if started.elapsed() >= block_for {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn content(&self, rel_path: &str) -> Result<&[u8], ReaderError> {
            self.files
                .iter()
                .find(|(path, _)| path == rel_path)
                .map(|(_, content)| content.as_slice())
                .ok_or_else(|| ReaderError::not_found(format!("missing '{rel_path}'")))
        }
    }

    impl SourceReaderSession for FakeReader {
        fn discover(
            &mut self,
            root_id: &str,
            _extensions: &[&str],
        ) -> Result<Vec<DiscoveredFile>, ReaderError> {
            self.simulate_slow_host_call("Reader discover")?;
            if let Some(calls) = &self.discover_calls {
                calls.fetch_add(1, Ordering::SeqCst);
            }
            Ok(self
                .files
                .iter()
                .map(|(rel_path, content)| DiscoveredFile {
                    root_id: root_id.to_string(),
                    rel_path: rel_path.clone(),
                    logical_path: PathBuf::from(rel_path),
                    size: content.len() as u64,
                    modified_nanos: self.modified_nanos,
                    file_id: self.file_id.clone(),
                })
                .collect())
        }

        fn stat(&mut self, _root_id: &str, rel_path: &str) -> Result<FileMeta, ReaderError> {
            let content = self.content(rel_path)?;
            Ok(FileMeta {
                size: content.len() as u64,
                modified_nanos: self.modified_nanos,
                file_id: self.file_id.clone(),
            })
        }

        fn open_read(
            &mut self,
            _root_id: &str,
            rel_path: &str,
        ) -> Result<ReaderStream, ReaderError> {
            self.simulate_slow_host_call("Reader open_read")?;
            let content = self.content(rel_path)?.to_vec();
            Ok(ReaderStream {
                meta: FileMeta {
                    size: content.len() as u64,
                    modified_nanos: self.modified_nanos,
                    file_id: self.file_id.clone(),
                },
                reader: Box::new(Cursor::new(content)),
            })
        }

        fn open_read_range(
            &mut self,
            root_id: &str,
            rel_path: &str,
            offset: u64,
            max_bytes: Option<u64>,
        ) -> Result<ReaderRangeStream, ReaderError> {
            self.simulate_slow_host_call("Reader open_read_range")?;
            if !self.range_capable {
                let stream = self.open_read(root_id, rel_path)?;
                let total_size = stream.meta.size;
                return Ok(ReaderRangeStream {
                    stream,
                    stream_offset: 0,
                    total_size,
                });
            }
            let content = self.content(rel_path)?.to_vec();
            let total_size = content.len() as u64;
            let start = (offset as usize).min(content.len());
            let end = max_bytes
                .map(|limit| start.saturating_add(limit as usize).min(content.len()))
                .unwrap_or(content.len());
            let segment = content[start..end].to_vec();
            Ok(ReaderRangeStream {
                stream: ReaderStream {
                    meta: FileMeta {
                        size: segment.len() as u64,
                        modified_nanos: self.modified_nanos,
                        file_id: self.file_id.clone(),
                    },
                    reader: Box::new(Cursor::new(segment)),
                },
                stream_offset: offset,
                total_size,
            })
        }

        fn set_operation_deadline(&mut self, deadline: Option<Instant>) {
            self.operation_deadline = deadline;
        }
    }

    fn unlimited_deadline() -> Arc<CallDeadline> {
        Arc::new(CallDeadline {
            started: Instant::now(),
            deadline_millis: AtomicU64::new(u64::MAX),
            expired: AtomicBool::new(false),
        })
    }

    fn reader_handle(reader: FakeReader) -> ReaderSessionHandle {
        Rc::new(RefCell::new(Box::new(reader) as Box<dyn SourceReaderSession>))
    }

    fn logs_root(path: &Path) -> SessionHostRoot {
        SessionHostRoot {
            id: "logs".to_string(),
            kind: "dir".to_string(),
            path: path.to_path_buf(),
            extensions: Vec::new(),
        }
    }

    fn call(
        entry: &Path,
        roots: &[SessionHostRoot],
        reader: Option<ReaderSessionHandle>,
        name: &str,
        input: JsonValue,
    ) -> Result<Option<JsonValue>, String> {
        call_session_function_with_reader(entry, roots, reader, name, &input, CALL_LIMIT)
    }

    #[test]
    fn list_files_page_paginates_in_sorted_order_and_reports_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        for (name, contents) in [("c.jsonl", "ccc"), ("a.jsonl", "alpha"), ("b.jsonl", "bb")] {
            fs::write(logs.join(name), contents).unwrap();
        }
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![logs_root(&logs)];

        let first = call(&entry, &roots, None, "page", json!({ "limit": 2 }))
            .unwrap()
            .unwrap();
        assert_eq!(first["total"], 3);
        assert_eq!(first["truncated"], true);
        assert_eq!(first["nextCursor"], "b.jsonl");
        let entries = first["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["relPath"], "a.jsonl");
        assert_eq!(entries[1]["relPath"], "b.jsonl");

        // Every entry carries the precise metadata shape.
        let alpha = &entries[0];
        assert_eq!(alpha["size"], 5);
        let nanos_text = alpha["mtimeNanos"].as_str().expect("mtimeNanos string");
        let nanos: u64 = nanos_text.parse().unwrap();
        assert!(nanos > 1_600_000_000_000_000_000);
        assert_eq!(alpha["modifiedMs"].as_u64().unwrap(), nanos / 1_000_000);
        let file_id = alpha["fileId"].as_str().unwrap_or("");
        let expected_stamp = format!("5:{}:{}", nanos, file_id);
        assert_eq!(alpha["stamp"], expected_stamp);
        #[cfg(unix)]
        assert_eq!(alpha["fileId"].as_str().unwrap().split(':').count(), 2);
        #[cfg(not(unix))]
        assert!(alpha["fileId"].is_null());

        let second = call(
            &entry,
            &roots,
            None,
            "page",
            json!({ "cursor": "b.jsonl", "limit": 2 }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(second["total"], 3);
        assert_eq!(second["truncated"], false);
        assert!(second["nextCursor"].is_null());
        let entries = second["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["relPath"], "c.jsonl");

        // The legacy `listFiles` reply stays an array and matches the same
        // sorted, metadata-bearing entries.
        let listed = call(&entry, &roots, None, "list", json!({})).unwrap().unwrap();
        let listed = listed.as_array().unwrap();
        let paths: Vec<&str> = listed
            .iter()
            .map(|entry| entry["relPath"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["a.jsonl", "b.jsonl", "c.jsonl"]);
        assert!(listed[0]["mtimeNanos"].is_string());
        assert!(listed[0]["stamp"].is_string());
    }

    #[test]
    fn list_files_page_supports_recursive_and_direct_child_modes() {
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        fs::create_dir_all(logs.join("sub")).unwrap();
        fs::write(logs.join("a.jsonl"), "a").unwrap();
        fs::write(logs.join("sub").join("b.jsonl"), "b").unwrap();
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![logs_root(&logs)];

        let recursive = call(&entry, &roots, None, "page", json!({ "recursive": true }))
            .unwrap()
            .unwrap();
        assert_eq!(recursive["total"], 2);
        let paths: Vec<&str> = recursive["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["relPath"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["a.jsonl", "sub/b.jsonl"]);

        let direct = call(&entry, &roots, None, "page", json!({ "recursive": false }))
            .unwrap()
            .unwrap();
        assert_eq!(direct["total"], 1);
        assert_eq!(direct["entries"][0]["relPath"], "a.jsonl");

        let nested = call(
            &entry,
            &roots,
            None,
            "pageDir",
            json!({ "relDir": "sub", "options": { "recursive": false } }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(nested["total"], 1);
        assert_eq!(nested["entries"][0]["relPath"], "sub/b.jsonl");

        let missing = call(
            &entry,
            &roots,
            None,
            "pageDir",
            json!({ "relDir": "missing" }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(missing["entries"], json!([]));
        assert_eq!(missing["total"], 0);
        assert_eq!(missing["truncated"], false);
        assert!(missing["nextCursor"].is_null());
    }

    #[test]
    fn list_files_page_skips_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("real.jsonl"), "real").unwrap();
        let secret = outside.path().join("secret.jsonl");
        fs::write(&secret, "secret").unwrap();
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&secret, logs.join("link.jsonl")).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&secret, logs.join("link.jsonl")).is_ok();
        if !created {
            eprintln!("skipping symlink assertion: cannot create a symlink in this environment");
            return;
        }
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![logs_root(&logs)];
        let page = call(&entry, &roots, None, "page", json!({ "recursive": true }))
            .unwrap()
            .unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["entries"][0]["relPath"], "real.jsonl");
    }

    #[test]
    fn list_files_page_bridges_reader_discovery_and_keeps_file_ids() {
        let temp = tempfile::tempdir().unwrap();
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![SessionHostRoot {
            id: "logs".to_string(),
            kind: "dir".to_string(),
            path: temp.path().join("logs"),
            extensions: Vec::new(),
        }];
        let mut reader = FakeReader::new(&[
            ("c.jsonl", "c"),
            ("a.jsonl", "a"),
            ("b.jsonl", "b"),
            ("sub/d.jsonl", "d"),
        ]);
        reader.file_id = Some("reader:42".to_string());
        let handle = reader_handle(reader);

        let first = call(
            &entry,
            &roots,
            Some(handle.clone()),
            "page",
            json!({ "limit": 2 }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(first["total"], 4);
        assert_eq!(first["truncated"], true);
        assert_eq!(first["nextCursor"], "b.jsonl");
        assert_eq!(first["entries"][0]["relPath"], "a.jsonl");
        assert_eq!(first["entries"][0]["fileId"], "reader:42");
        assert_eq!(
            first["entries"][0]["stamp"],
            format!(
                "1:{}:reader:42",
                reader_nanos()
            )
        );

        let second = call(
            &entry,
            &roots,
            Some(handle.clone()),
            "page",
            json!({ "cursor": "b.jsonl", "limit": 2 }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(second["truncated"], false);
        let paths: Vec<&str> = second["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["relPath"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["c.jsonl", "sub/d.jsonl"]);

        let direct = call(
            &entry,
            &roots,
            Some(handle),
            "page",
            json!({ "recursive": false }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(direct["total"], 3);
        let paths: Vec<&str> = direct["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["relPath"].as_str().unwrap())
            .collect();
        assert_eq!(paths, vec!["a.jsonl", "b.jsonl", "c.jsonl"]);
    }

    fn reader_nanos() -> u64 {
        1_700_000_000_123_456_789
    }

    #[test]
    fn read_file_slice_aligns_utf8_boundaries_and_reassembles_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        // Multi-slice Chinese text: 4096 is not divisible by the 3-byte code
        // unit, so every full slice would cut a character without retraction.
        let contents = "中文分段读取测试".repeat(2000);
        fs::write(logs.join("text.txt"), &contents).unwrap();
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![logs_root(&logs)];

        let mut offset = 0u64;
        let mut assembled = String::new();
        for _ in 0..100 {
            let slice = call(
                &entry,
                &roots,
                None,
                "slice",
                json!({
                    "relPath": "text.txt",
                    "options": { "offset": offset, "maxBytes": 4096 },
                }),
            )
            .unwrap()
            .unwrap();
            let text = slice["text"].as_str().unwrap();
            assert!(
                !text.contains('\u{FFFD}'),
                "a partial multi-byte character leaked into the slice"
            );
            assembled.push_str(text);
            let bytes_read = slice["bytesRead"].as_u64().unwrap();
            assert_eq!(bytes_read, text.len() as u64);
            let next_offset = slice["nextOffset"].as_u64().unwrap();
            assert_eq!(next_offset, offset + bytes_read);
            assert_eq!(slice["totalSize"].as_u64().unwrap(), contents.len() as u64);
            if slice["eof"].as_bool().unwrap() {
                assert_eq!(slice["truncated"], false);
                break;
            }
            assert_eq!(slice["truncated"], true);
            assert!(bytes_read > 0);
            offset = next_offset;
        }
        assert_eq!(assembled, contents);

        let total_size = contents.len() as u64;
        let past_end = call(
            &entry,
            &roots,
            None,
            "slice",
            json!({
                "relPath": "text.txt",
                "options": { "offset": total_size },
            }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(past_end["text"], "");
        assert_eq!(past_end["bytesRead"], 0);
        assert_eq!(past_end["nextOffset"], total_size);
        assert_eq!(past_end["totalSize"], total_size);
        assert_eq!(past_end["eof"], true);
        assert_eq!(past_end["truncated"], false);

        let missing = call(
            &entry,
            &roots,
            None,
            "slice",
            json!({ "relPath": "missing.txt" }),
        )
        .unwrap();
        assert!(
            missing.is_none(),
            "a missing file maps to JS null, which is None at the host boundary"
        );
    }

    #[test]
    fn read_file_slice_reads_through_a_legacy_reader_stream() {
        let temp = tempfile::tempdir().unwrap();
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![SessionHostRoot {
            id: "logs".to_string(),
            kind: "dir".to_string(),
            path: temp.path().join("logs"),
            extensions: Vec::new(),
        }];
        let handle = reader_handle(FakeReader::new(&[("f.txt", "0123456789abcdef")]));

        let slice = call(
            &entry,
            &roots,
            Some(handle.clone()),
            "slice",
            json!({
                "relPath": "f.txt",
                "options": { "offset": 5, "maxBytes": 4 },
            }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(slice["text"], "5678");
        assert_eq!(slice["totalSize"], 16);
        assert_eq!(slice["nextOffset"], 9);
        assert_eq!(slice["eof"], false);

        let tail = call(
            &entry,
            &roots,
            Some(handle),
            "slice",
            json!({
                "relPath": "f.txt",
                "options": { "offset": 14, "maxBytes": 10 },
            }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(tail["text"], "ef");
        assert_eq!(tail["nextOffset"], 16);
        assert_eq!(tail["eof"], true);
    }

    #[test]
    fn read_file_slice_uses_a_range_capable_reader_segment() {
        let temp = tempfile::tempdir().unwrap();
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![SessionHostRoot {
            id: "logs".to_string(),
            kind: "dir".to_string(),
            path: temp.path().join("logs"),
            extensions: Vec::new(),
        }];
        let mut reader = FakeReader::new(&[("f.txt", "中文分段读取测试")]);
        reader.range_capable = true;
        let handle = reader_handle(reader);

        let slice = call(
            &entry,
            &roots,
            Some(handle),
            "slice",
            json!({
                "relPath": "f.txt",
                "options": { "offset": 6, "maxBytes": 7 },
            }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(slice["text"], "分段");
        assert_eq!(slice["bytesRead"], 6);
        assert_eq!(slice["nextOffset"], 12);
        assert_eq!(slice["totalSize"], 24);
        assert_eq!(slice["eof"], false);
        assert_eq!(slice["truncated"], true);
    }

    #[test]
    fn with_session_sandbox_evaluates_the_module_only_once() {
        let temp = tempfile::tempdir().unwrap();
        write_plugin(
            temp.path(),
            r#"
            const initial = host.listFiles("logs", "", 10);
            export function first() { return { count: initial.length, entry: "first" }; }
            export function second() { return { count: initial.length, entry: "second" }; }
            "#,
        );
        let entry = temp.path().join("agent.js");
        let roots = vec![SessionHostRoot {
            id: "logs".to_string(),
            kind: "dir".to_string(),
            path: temp.path().join("logs"),
            extensions: Vec::new(),
        }];
        let calls = Arc::new(AtomicUsize::new(0));
        let mut reader = FakeReader::new(&[("a.jsonl", "a")]);
        reader.discover_calls = Some(Arc::clone(&calls));
        let handle = reader_handle(reader);

        let output = with_session_sandbox(&entry, &roots, Some(handle), |runner| {
            assert!(runner.has_function("first")?);
            let first = runner.call_json("first", &json!({}), CALL_LIMIT)?.unwrap();
            let second = runner.call_json("second", &json!({}), CALL_LIMIT)?.unwrap();
            Ok(json!([first, second]))
        })
        .unwrap();
        assert_eq!(output[0]["entry"], "first");
        assert_eq!(output[1]["entry"], "second");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the module (and therefore its top-level host calls) must be evaluated once"
        );
    }

    #[test]
    fn reads_the_exported_agent_and_calls_connect() {
        let temp = tempfile::tempdir().unwrap();
        write_plugin(
            temp.path(),
            r#"
            export const agent = {
              id: "demo",
              name: "Demo",
              config: "~/.demo/config.json",
              model: "model",
            };
            export function connect({ gateway, model }) {
              return { "base_url": gateway.v1, "model": model };
            }
            "#,
        );
        let entry = temp.path().join("agent.js");
        let agent = read_agent_definition(&entry).expect("agent export");
        assert_eq!(agent["id"], "demo");
        let output = call_connect(
            &entry,
            &serde_json::json!({"gateway": {"v1": "http://127.0.0.1/v1"}, "model": "m"}),
        )
        .expect("connect")
        .expect("value");
        assert_eq!(output["base_url"], "http://127.0.0.1/v1");
        assert_eq!(output["model"], "m");
    }

    #[test]
    fn an_infinite_loop_is_interrupted() {
        let temp = tempfile::tempdir().unwrap();
        write_plugin(
            temp.path(),
            r#"
            export const agent = { id: "demo", name: "Demo", config: "~/.demo.json" };
            export function connect() { while (true) {} }
            "#,
        );
        let started = Instant::now();
        let error = call_connect(&temp.path().join("agent.js"), &serde_json::json!({}))
            .expect_err("interrupted");
        assert!(!error.is_empty());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_slow_reader_discover_is_interrupted_before_its_idle_timeout() {
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("a.jsonl"), "a").unwrap();
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![logs_root(&logs)];
        let mut reader = FakeReader::new(&[("a.jsonl", "a")]);
        reader.block_for = Some(Duration::from_secs(10));
        let handle = reader_handle(reader);

        let started = Instant::now();
        let error = with_session_sandbox(&entry, &roots, Some(handle), |runner| {
            runner.call_json("list", &json!({}), Duration::from_millis(250))
        })
        .unwrap_err();
        assert!(error.contains("caller deadline"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the slow reader must be stopped by the caller budget, not its 60 s idle timeout"
        );
    }

    #[test]
    fn a_slow_reader_read_is_interrupted_before_its_idle_timeout() {
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("a.jsonl"), "a").unwrap();
        write_plugin(temp.path(), LIST_PLUGIN_JS);
        let entry = temp.path().join("agent.js");
        let roots = vec![logs_root(&logs)];
        let mut reader = FakeReader::new(&[("a.jsonl", "a")]);
        reader.block_for = Some(Duration::from_secs(10));
        let handle = reader_handle(reader);

        let started = Instant::now();
        let error = with_session_sandbox(&entry, &roots, Some(handle), |runner| {
            runner.call_json("read", &json!({}), Duration::from_millis(250))
        })
        .unwrap_err();
        assert!(error.contains("caller deadline"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "a blocking read must not wait for the reader's own idle timeout"
        );
    }

    #[test]
    fn sqlite_queries_honour_the_remaining_call_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("sessions.db");
        {
            let mut conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("CREATE TABLE nums (id INTEGER);").unwrap();
            let transaction = conn.transaction().unwrap();
            {
                let mut statement = transaction
                    .prepare("INSERT INTO nums VALUES (?1)")
                    .unwrap();
                for id in 0..10_000 {
                    statement.execute([id]).unwrap();
                }
            }
            transaction.commit().unwrap();
        }
        let roots = vec![SessionHostRoot {
            id: "db".to_string(),
            kind: "sqlite".to_string(),
            path: db_path,
            extensions: Vec::new(),
        }];
        let deadline = CallDeadline::install(&Runtime::new().unwrap());
        deadline.arm(Duration::from_millis(150));

        let started = Instant::now();
        let error = query_sqlite_root(
            &roots,
            "db",
            "SELECT sum(a.id * b.id) FROM nums a, nums b",
            "[]",
            &deadline,
        )
        .unwrap_err();
        assert!(
            error.contains("interrupted") || error.contains("deadline"),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the query must stop at the remaining caller budget"
        );
    }

    #[test]
    fn project_gateway_prefers_the_new_entry_and_falls_back_to_connect() {
        let temp = tempfile::tempdir().unwrap();
        write_plugin(
            temp.path(),
            r#"
            export const agent = { id: "demo", name: "Demo", config: "~/.demo.json" };
            export function connect({ model }) { return { entry: "connect", model }; }
            export function projectGateway({ model }) { return { entry: "projectGateway", model }; }
            export function projectDirect({ model }) { return { entry: "projectDirect", model }; }
            export function parseConfig({ text }) { return { text }; }
            "#,
        );
        let entry = temp.path().join("agent.js");
        let input = serde_json::json!({ "model": "m", "text": "x" });
        assert_eq!(
            call_project_gateway(&entry, &input).unwrap().unwrap()["entry"],
            "projectGateway"
        );
        assert_eq!(
            call_project_direct(&entry, &input).unwrap().unwrap()["entry"],
            "projectDirect"
        );
        assert_eq!(
            call_parse_config(&entry, &input).unwrap().unwrap()["text"],
            "x"
        );

        let legacy = temp.path().join("legacy");
        write_plugin(
            &legacy,
            r#"
            export const agent = { id: "legacy", name: "Legacy", config: "~/.legacy.json" };
            export function connect({ model }) { return { entry: "connect", model }; }
            "#,
        );
        assert_eq!(
            call_project_gateway(&legacy.join("agent.js"), &input).unwrap().unwrap()["entry"],
            "connect"
        );
        assert!(
            call_project_direct(&legacy.join("agent.js"), &input)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn sqlite_cells_are_capped_before_decoding() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("sessions.db");
        let oversized = "x".repeat(MAX_CELL_BYTES + 4096);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("CREATE TABLE cells (id INTEGER, txt TEXT, blob BLOB, binary BLOB);")
                .unwrap();
            conn.execute(
                "INSERT INTO cells VALUES (1, ?1, ?2, ?3)",
                rusqlite::params![oversized, oversized.as_bytes(), [0xffu8, 0xfe, 0xfd]],
            )
            .unwrap();
        }
        let roots = vec![SessionHostRoot {
            id: "db".to_string(),
            kind: "sqlite".to_string(),
            path: db_path,
            extensions: Vec::new(),
        }];
        let rows = query_sqlite_root(
            &roots,
            "db",
            "SELECT id, txt, blob, binary FROM cells",
            "[]",
            &unlimited_deadline(),
        )
        .unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]["txt"].as_str().unwrap().len(),
            MAX_CELL_BYTES,
            "TEXT cells must be sliced before decoding"
        );
        assert_eq!(
            rows[0]["blob"].as_str().unwrap().len(),
            MAX_CELL_BYTES,
            "BLOB cells must be sliced before decoding"
        );
        assert!(
            rows[0]["binary"].is_null(),
            "truly invalid UTF-8 BLOBs still decode as null"
        );
    }

    #[test]
    fn sqlite_reply_budget_stops_reading_rows() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("sessions.db");
        let chunk = "y".repeat(MAX_CELL_BYTES);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("CREATE TABLE rows (txt TEXT);").unwrap();
            for _ in 0..9 {
                conn.execute("INSERT INTO rows VALUES (?1)", rusqlite::params![&chunk])
                    .unwrap();
            }
        }
        let roots = vec![SessionHostRoot {
            id: "db".to_string(),
            kind: "sqlite".to_string(),
            path: db_path,
            extensions: Vec::new(),
        }];
        let rows = query_sqlite_root(
            &roots,
            "db",
            "SELECT txt FROM rows",
            "[]",
            &unlimited_deadline(),
        )
        .unwrap();
        let rows = rows.as_array().unwrap();
        assert!(!rows.is_empty());
        assert!(
            rows.len() < 9,
            "nine 2 MiB cells must exceed the 16 MiB reply budget"
        );
        let total: usize = rows
            .iter()
            .map(|row| row["txt"].as_str().unwrap().len())
            .sum();
        assert!(total <= MAX_TOTAL_QUERY_BYTES);
    }

    #[test]
    fn read_file_slice_handles_max_bytes_smaller_than_leading_utf8_char() {
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        let original = "你好世界🚀ok";
        fs::write(logs.join("utf8.txt"), original).unwrap();
        let roots = vec![SessionHostRoot {
            id: "logs".to_string(),
            kind: "dir".to_string(),
            path: logs,
            extensions: Vec::new(),
        }];

        for step in [1u64, 2u64] {
            let mut offset = 0u64;
            let mut assembled = String::new();
            for _ in 0..32 {
                let slice = read_root_slice(
                    &roots,
                    "logs",
                    "utf8.txt",
                    offset,
                    step,
                    &unlimited_deadline(),
                )
                .unwrap();
                let text = slice["text"].as_str().unwrap();
                assert!(!text.contains('\u{FFFD}'), "split char at offset {offset}: {text:?}");
                assembled.push_str(text);
                let next = slice["nextOffset"].as_u64().unwrap();
                assert!(next > offset || slice["eof"].as_bool().unwrap());
                offset = next;
                if slice["eof"].as_bool().unwrap() {
                    break;
                }
            }
            assert_eq!(assembled, original);
        }
    }

    #[test]
    fn imports_outside_the_package_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("package");
        write_plugin(
            &package,
            r#"import "../outside.js"; export const agent = { id: "demo", name: "Demo", config: "~/.d.json" };"#,
        );
        fs::write(temp.path().join("outside.js"), "export const x = 1;").unwrap();
        let error = read_agent_definition(&package.join("agent.js")).expect_err("escape");
        assert!(!error.is_empty());
    }
}
