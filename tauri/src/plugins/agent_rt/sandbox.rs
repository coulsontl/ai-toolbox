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
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{Context, Ctx, Function, Module, Object, Runtime, Value};
use serde_json::Value as JsonValue;

const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
const STACK_LIMIT: usize = 512 * 1024;
const LOAD_LIMIT: Duration = Duration::from_millis(1000);
const CALL_LIMIT: Duration = Duration::from_millis(2000);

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
) -> Result<Option<JsonValue>, String> {
    deadline.arm(CALL_LIMIT);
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
            CALL_LIMIT.as_millis()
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

/// Call `connect(input)` and return its value (or `None` when the module does
/// not export `connect`).
pub fn call_connect(entry: &Path, input: &JsonValue) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "connect", input)
    })
}

/// Call `formatModels(input)` and return its value.
pub fn call_format_models(entry: &Path, input: &JsonValue) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "formatModels", input)
    })
}

/// Call `diagnose(input)` and return its notice array.
pub fn call_diagnose(entry: &Path, input: &JsonValue) -> Result<Option<JsonValue>, String> {
    with_module(entry, |ctx, namespace, deadline| {
        call_json_function(ctx, namespace, deadline, "diagnose", input)
    })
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
