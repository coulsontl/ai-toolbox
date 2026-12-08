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
use std::collections::HashMap;
use std::io::Read;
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
    with_module_host(entry, |_| Ok(()), action)
}

/// Same as [`with_module`], but installs a host object before the plugin module
/// is evaluated. The installer only runs for the session read-only primitives;
/// `connect` / `projectGateway` / `diagnose` never get a host object.
fn with_module_host<T>(
    entry: &Path,
    install_host: impl for<'js> FnOnce(&Ctx<'js>) -> Result<(), String>,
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
        install_host(&ctx)?;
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
    if deadline.expired() {
        return Err(format!(
            "Agent function '{name}' exceeded {} ms",
            limit.as_millis()
        ));
    }
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| format!("Agent function '{name}' returned invalid JSON: {error}"))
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
    let roots = Rc::new(roots.to_vec());
    with_module_host(
        entry,
        |ctx| install_session_host(ctx, roots, reader),
        |ctx, namespace, deadline| {
            if !has_function(ctx, namespace, fn_name)? {
                return Ok(None);
            }
            call_json_function(ctx, namespace, deadline, fn_name, input, limit)
        },
    )
}

fn install_session_host<'js>(
    ctx: &Ctx<'js>,
    roots: Rc<Vec<SessionHostRoot>>,
    reader: Option<ReaderSessionHandle>,
) -> Result<(), String> {
    let sqlite_roots = roots.clone();
    let sqlite_query = Function::new(
        ctx.clone(),
        move |root_id: String, sql: String, params_json: String| -> String {
            host_json_result(query_sqlite_root(
                &sqlite_roots,
                &root_id,
                &sql,
                &params_json,
            ))
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;

    let list_roots = roots.clone();
    let list_reader = reader.clone();
    let list_files = Function::new(
        ctx.clone(),
        move |root_id: String, rel_dir: String, max_entries: Opt<u32>| -> String {
            let max_entries = max_entries.0.unwrap_or(2000);
            host_json_result(match list_reader.as_ref() {
                Some(reader) => list_reader_files(&list_roots, reader, &root_id, &rel_dir, max_entries),
                None => list_root_files(&list_roots, &root_id, &rel_dir, max_entries),
            })
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;

    let read_roots = roots;
    let read_file = Function::new(
        ctx.clone(),
        move |root_id: String, rel_path: String, max_bytes: Opt<u32>| -> String {
            let max_bytes = max_bytes.0.unwrap_or(8 * 1024 * 1024) as u64;
            host_json_result(match reader.as_ref() {
                Some(reader) => read_reader_text(&read_roots, reader, &root_id, &rel_path, max_bytes),
                None => read_root_text(&read_roots, &root_id, &rel_path, max_bytes),
            })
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
) -> Result<JsonValue, String> {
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
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(|error| format!("Failed to configure session database timeout: {error}"))?;
    let started = Instant::now();
    connection
        .progress_handler(
            10_000,
            Some(move || started.elapsed() >= SQLITE_QUERY_DEADLINE),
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

fn list_root_files(
    roots: &[SessionHostRoot],
    root_id: &str,
    rel_dir: &str,
    max_entries: u32,
) -> Result<JsonValue, String> {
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

    let limit = (max_entries as usize).min(2000);
    let mut files = Vec::new();
    let entries = std::fs::read_dir(&canonical_directory)
        .map_err(|error| format!("Failed to read session directory: {error}"))?;
    for entry in entries.flatten() {
        if files.len() >= limit {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if !root.extensions.is_empty() {
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if !root.extensions.iter().any(|allowed| allowed == &extension) {
                continue;
            }
        }
        let metadata = entry.metadata().ok();
        let size = metadata.as_ref().map(|metadata| metadata.len()).unwrap_or(0);
        let modified_ms = metadata
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0);
        let relative_path = path
            .strip_prefix(&canonical_root)
            .map(|value| value.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| entry.file_name().to_string_lossy().to_string());
        files.push(json!({
            "relPath": relative_path,
            "size": size,
            "modifiedMs": modified_ms,
        }));
    }
    files.sort_by(|left, right| {
        left.get("relPath")
            .and_then(JsonValue::as_str)
            .cmp(&right.get("relPath").and_then(JsonValue::as_str))
    });
    Ok(JsonValue::Array(files))
}

fn read_root_text(
    roots: &[SessionHostRoot],
    root_id: &str,
    rel_path: &str,
    max_bytes: u64,
) -> Result<JsonValue, String> {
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
    let file = std::fs::File::open(&canonical_path)
        .map_err(|error| format!("Failed to open session file '{rel_path}': {error}"))?;
    let mut buffer = Vec::new();
    file.take(limit)
        .read_to_end(&mut buffer)
        .map_err(|error| format!("Failed to read session file '{rel_path}': {error}"))?;
    Ok(JsonValue::String(
        String::from_utf8_lossy(&buffer).into_owned(),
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
/// prefix. Results keep the native shape `{ relPath, size, modifiedMs }` and
/// stay sorted and capped at 2000 entries. A missing root is an empty list;
/// every other reader failure is raised, never silently served from disk.
fn list_reader_files(
    roots: &[SessionHostRoot],
    reader: &ReaderSessionHandle,
    root_id: &str,
    rel_dir: &str,
    max_entries: u32,
) -> Result<JsonValue, String> {
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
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
    let limit = (max_entries as usize).min(2000);
    let mut files: Vec<JsonValue> = discovered
        .into_iter()
        .filter(|file| {
            prefix
                .as_ref()
                .is_none_or(|prefix| file.rel_path.starts_with(prefix))
        })
        .map(|file| {
            json!({
                "relPath": file.rel_path,
                "size": file.size,
                "modifiedMs": file.modified_nanos / 1_000_000,
            })
        })
        .collect();
    files.sort_by(|left, right| {
        left.get("relPath")
            .and_then(JsonValue::as_str)
            .cmp(&right.get("relPath").and_then(JsonValue::as_str))
    });
    files.truncate(limit);
    Ok(JsonValue::Array(files))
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
) -> Result<JsonValue, String> {
    let root = session_root(roots, root_id)?;
    if root.kind != "dir" {
        return Err(format!("Session root '{root_id}' is not a directory root"));
    }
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
    let mut buffer = Vec::new();
    (&mut stream)
        .take(limit)
        .read_to_end(&mut buffer)
        .map_err(|error| format!("Failed to read reader file '{normalized}': {error}"))?;
    // Draining keeps the sidecar synchronized for the next `open_read` and
    // finishes the SHA-256 verification on truncated reads; surface any error
    // instead of returning unverified bytes.
    std::io::copy(&mut stream, &mut std::io::sink())
        .map_err(|error| format!("Failed to verify reader file '{normalized}': {error}"))?;
    Ok(JsonValue::String(
        String::from_utf8_lossy(&buffer).into_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_plugin(dir: &Path, source: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("agent.js"), source).unwrap();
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
        let rows = query_sqlite_root(&roots, "db", "SELECT txt FROM rows", "[]").unwrap();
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
