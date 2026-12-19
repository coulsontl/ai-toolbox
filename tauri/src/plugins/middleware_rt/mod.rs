//! The in-process gateway middleware engine.
//!
//! Middleware plugins are plain ESM modules exporting `onRequest`,
//! `onProvider`, `onEvent`, `onResponse` and/or `onUsage`. They run inside the
//! gateway process (rquickjs) rather than in the Bun host: a hook on every
//! streamed event must cost microseconds, not a pipe round trip.
//!
//! Every hook invocation runs in a persistent worker runtime that is shared
//! across requests so module top-level state survives; a hook that throws,
//! runs out of time or corrupts the module cannot affect the next call.
//! Limits are the Magpie ones: 32 MiB / 512 KiB stack, 15 s for request-shaped
//! hooks (`onRequest` / `onProvider` / `onAccount`), 5 s for `onResponse`, 1 s
//! per stream event and per usage row, and 15 s to load the module. A
//! middleware that runs out of time sits out the rest of its request. All
//! failures are fail-open except `ctx.reject`, which turns the request away.
//!
//! Imports are restricted to relative files inside the plugin's own directory.
//! There is no `node_modules` resolution here: a plugin that needs packages
//! must be bundled by its author.

mod bigint;
mod builtins;
pub mod stats;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use ring::rand::SecureRandom;
use rquickjs::function::Opt;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::{Context, Ctx, Function, Module, Object, Runtime, Value};
use serde::Serialize;
use serde_json::{json, Value as JsonValue};
use tokio::sync::mpsc;

use crate::db::SqliteDbState;

use super::installer;
use super::paths::PluginPaths;
use super::store;
use super::types::{InstalledPluginRecord, PluginKind};

use stats::{MiddlewareStateView, MiddlewareStats};

const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
const STACK_LIMIT: usize = 512 * 1024;
const REQUEST_LIMIT: Duration = Duration::from_secs(15);
const RESPONSE_LIMIT: Duration = Duration::from_secs(5);
const EVENT_LIMIT: Duration = Duration::from_secs(1);
const USAGE_LIMIT: Duration = Duration::from_secs(1);
const LOAD_LIMIT: Duration = Duration::from_secs(15);
/// How long one routing strategy may take, waiting for its worker included.
/// A strategy that throws, runs out of time or does not return a permutation of
/// its seats fails open to the listed order (Magpie `strategyLimit`).
pub const STRATEGY_LIMIT: Duration = Duration::from_secs(5);
const USAGE_QUEUE_CAPACITY: usize = 1024;

/// Per-hook time limits. Tests shrink them so timeout and sit-out behaviour
/// can be exercised without waiting out the production limits.
#[derive(Clone, Copy, Debug)]
struct HookLimits {
    request: Duration,
    response: Duration,
    event: Duration,
    strategy: Duration,
}

impl Default for HookLimits {
    fn default() -> Self {
        Self {
            request: REQUEST_LIMIT,
            response: RESPONSE_LIMIT,
            event: EVENT_LIMIT,
            strategy: STRATEGY_LIMIT,
        }
    }
}

/// What a request's hooks are told of it, mirroring Magpie's `gwmw.Info`.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestInfo {
    pub protocol: String,
    pub model: String,
    pub stream: bool,
    pub path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller: Option<JsonValue>,
    /// The protocol the client spoke. `protocol` equals this for
    /// `onRequest` / `onProvider` / `onEvent` / `onResponse`; `onAccount`
    /// runs per outbound account candidate with the provider's target
    /// protocol in `protocol`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_protocol: String,
    /// Inbound headers after [`sanitize_inbound_headers`]: credentials,
    /// cookies and framing headers never cross into JavaScript.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

/// Header names (or fragments) a middleware may never read or write.
///
/// Exact matches are transport or credential headers. Fragments catch the
/// vendor-specific credential spellings (`x-...-token`, `x-...-key`) while
/// ordinary descriptive headers such as `anthropic-beta`, `x-title` or
/// `x-stainless-*` stay available.
pub fn is_restricted_middleware_header(name: &str) -> bool {
    const EXACT: [&str; 15] = [
        "authorization",
        "proxy-authorization",
        "x-api-key",
        "x-goog-api-key",
        "cookie",
        "set-cookie",
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "keep-alive",
        "upgrade",
        "te",
        "trailer",
        "proxy-connection",
    ];
    const FRAGMENTS: [&str; 7] = [
        "token",
        "secret",
        "api-key",
        "apikey",
        "password",
        "credential",
        "auth",
    ];
    let name = name.trim().to_ascii_lowercase();
    EXACT.contains(&name.as_str()) || FRAGMENTS.iter().any(|fragment| name.contains(fragment))
}

/// The read-only header view a middleware sees as `ctx.headers`.
///
/// Names are lower-cased, and restricted headers, empty names and names with
/// control characters are dropped before anything reaches the plugin.
pub fn sanitize_inbound_headers(headers: &[(String, String)]) -> BTreeMap<String, String> {
    let mut sanitized = BTreeMap::new();
    for (name, value) in headers {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty()
            || name
                .chars()
                .any(|character| character.is_control() || character == '\0')
            || is_restricted_middleware_header(&name)
        {
            continue;
        }
        sanitized.insert(name, value.clone());
    }
    sanitized
}

/// Header changes a hook asked for through `ctx.setHeader` /
/// `ctx.deleteHeader`. The gateway applies them to the outbound attempt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderMutations {
    pub set: BTreeMap<String, String>,
    pub delete: Vec<String>,
}

impl HeaderMutations {
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.delete.is_empty()
    }

    /// Apply the mutations to a `reqwest` header map. Invalid or restricted
    /// headers are skipped; the hook could not produce them through the JS
    /// API, but a caller-supplied struct may still be malformed.
    pub fn apply_to(&self, headers: &mut reqwest::header::HeaderMap) {
        for name in &self.delete {
            if is_restricted_middleware_header(name) {
                continue;
            }
            if let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) {
                headers.remove(name);
            }
        }
        for (name, value) in &self.set {
            if is_restricted_middleware_header(name) {
                continue;
            }
            let (Ok(name), Ok(value)) = (
                reqwest::header::HeaderName::from_bytes(name.as_bytes()),
                reqwest::header::HeaderValue::from_str(value),
            ) else {
                continue;
            };
            headers.insert(name, value);
        }
    }

    /// Fold `other` into this set. A later `set` cancels an earlier `delete`
    /// of the same header and vice versa.
    pub fn merge(&mut self, other: HeaderMutations) {
        for name in other.delete {
            self.set.remove(&name);
            if !self.delete.contains(&name) {
                self.delete.push(name);
            }
        }
        for (name, value) in other.set {
            self.delete.retain(|deleted| deleted != &name);
            self.set.insert(name, value);
        }
    }
}

/// Whether a header name is a valid HTTP token of a sane length.
fn is_legal_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|byte| {
            matches!(
                byte,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
                    | b'0'..=b'9'
                    | b'A'..=b'Z'
                    | b'a'..=b'z'
            )
        })
}

/// Whether a header value can be sent as-is.
fn is_legal_header_value(value: &str) -> bool {
    value.len() <= 8192 && !value.contains(['\r', '\n', '\0'])
}

/// Where a middleware actually changed the traffic of one request.
///
/// `onEvent` rewrites (replace or drop) belong to [`Self::Response`]: they
/// are part of the same reply the client receives.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum MiddlewareRewriteStage {
    Request,
    Provider,
    Response,
}

/// `ctx.state` carried across every hook of one request, per middleware.
///
/// Magpie gives each module a state object that survives `onRequest` →
/// `onProvider` → `onEvent` → `onResponse`; the hooks run in short-lived
/// runtimes here, so the object is serialized between calls.
///
/// It also records which middleware actually rewrote the payload at each
/// stage, in call order and without duplicates, so a request can report
/// `request_rewrites` / `provider_rewrites` / `response_rewrites`.
#[derive(Clone, Debug, Default)]
pub struct MiddlewareState {
    values: Arc<StdMutex<BTreeMap<String, JsonValue>>>,
    rewrites: Arc<StdMutex<BTreeMap<MiddlewareRewriteStage, Vec<String>>>>,
    /// The account `onAccount` last saw, per plugin; later hooks of the same
    /// request get it as `ctx.account`, as Magpie does.
    accounts: Arc<StdMutex<BTreeMap<String, JsonValue>>>,
    /// Headers `onRequest` asked to add, replace or drop for the outbound
    /// request. `onProvider` returns its own per-attempt patch separately.
    request_headers: Arc<StdMutex<HeaderMutations>>,
    /// Display name of the prompt persona that rewrote this request, if any.
    /// Recorded by the gateway before any hook runs so the detail survives
    /// even when a later middleware rejects the request.
    persona_rewrite: Arc<StdMutex<Option<String>>>,
    /// Middleware that ran out of time during this request. Magpie's
    /// `Run.out`: a stuck hook sits out the rest of the request instead of
    /// costing the request one limit per later hook, try or event.
    sat_out: Arc<StdMutex<HashSet<String>>>,
}

impl MiddlewareState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Display names of the middleware that changed the payload at `stage`,
    /// in the order they ran.
    pub fn rewrites_for(&self, stage: MiddlewareRewriteStage) -> Vec<String> {
        self.rewrites
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&stage)
            .cloned()
            .unwrap_or_default()
    }

    pub fn request_rewrites(&self) -> Vec<String> {
        self.rewrites_for(MiddlewareRewriteStage::Request)
    }

    pub fn provider_rewrites(&self) -> Vec<String> {
        self.rewrites_for(MiddlewareRewriteStage::Provider)
    }

    pub fn response_rewrites(&self) -> Vec<String> {
        self.rewrites_for(MiddlewareRewriteStage::Response)
    }

    /// Record an asynchronous gateway hook (`magpie.hooks`) as the rewriter
    /// of the request body. Those hooks run in the Bun host rather than in
    /// this engine, but their effect belongs in the same diagnostics list.
    pub fn record_gateway_hook_rewrite(&self, label: &str) {
        self.record_rewrite_label(MiddlewareRewriteStage::Request, label);
    }

    /// Record the prompt persona that rewrote the request body. Empty labels
    /// are ignored; the last non-empty label wins.
    pub fn record_persona_rewrite(&self, label: &str) {
        let label = label.trim();
        if label.is_empty() {
            return;
        }
        *self
            .persona_rewrite
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(label.to_string());
    }

    /// The prompt persona that rewrote this request, if any.
    pub fn persona_rewrite(&self) -> Option<String> {
        self.persona_rewrite
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn record_rewrite(&self, stage: MiddlewareRewriteStage, module: &LoadedMiddleware) {
        self.record_rewrite_label(stage, &rewrite_label(module));
    }

    fn record_rewrite_label(&self, stage: MiddlewareRewriteStage, label: &str) {
        let label = label.trim();
        if label.is_empty() {
            return;
        }
        let mut rewrites = self
            .rewrites
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entries = rewrites.entry(stage).or_default();
        if !entries.iter().any(|entry| entry == label) {
            entries.push(label.to_string());
        }
    }

    fn plugin_state(&self, plugin_id: &str) -> JsonValue {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(plugin_id)
            .cloned()
            .unwrap_or_else(|| json!({}))
    }

    fn set_plugin_state(&self, plugin_id: &str, value: JsonValue) {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(plugin_id.to_string(), value);
    }

    fn account_json(&self, plugin_id: &str) -> Option<JsonValue> {
        self.accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(plugin_id)
            .cloned()
    }

    fn set_account(&self, plugin_id: &str, account: JsonValue) {
        self.accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(plugin_id.to_string(), account);
    }

    /// Forget every account a previous plugin tried.
    ///
    /// The gateway calls this before a provider that is not a plugin, so a
    /// stale `ctx.account` from an earlier plugin provider never leaks into a
    /// later hook of the same request.
    pub fn clear_accounts(&self) {
        self.accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn mark_sat_out(&self, plugin_id: &str) {
        self.sat_out
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(plugin_id.to_string());
    }

    fn is_sat_out(&self, plugin_id: &str) -> bool {
        self.sat_out
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(plugin_id)
    }

    /// Headers `onRequest` collected for the outbound request.
    pub fn request_header_mutations(&self) -> HeaderMutations {
        self.request_headers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn merge_request_headers(&self, mutations: HeaderMutations) {
        self.request_headers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .merge(mutations);
    }

    fn ctx_json(
        &self,
        info_json: &JsonValue,
        module: &LoadedMiddleware,
        extra: JsonValue,
    ) -> JsonValue {
        let mut ctx = build_ctx(
            info_json,
            &module.options,
            self.plugin_state(&module.plugin_id),
            extra,
        );
        if let (Some(account), Some(object)) =
            (self.account_json(&module.plugin_id), ctx.as_object_mut())
        {
            object.insert("account".to_string(), account);
        }
        ctx
    }
}

/// The provider a request is about to be sent to (`gwmw.To`).
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTarget {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub account: String,
    pub model: String,
    /// The `scheme://host[:port]` the try is sent to, with no userinfo, path,
    /// query or fragment (`provider.UpstreamOrigin`). Absent when the
    /// upstream URL is not an http(s) host or is only a transport placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

/// The account a plugin request is about to use, as `onAccount` is told it.
/// The plugin never sees the account's key or sign-in: `account_key` is only
/// the host's lookup key and is hashed into a per-middleware `ref` before it
/// crosses into JavaScript.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCandidate {
    pub provider_id: String,
    pub provider_name: String,
    pub account_key: String,
    /// The upstream channel / subscription kind the account belongs to (for
    /// example a plugin provider id such as `claude` or `codex`), not the
    /// calling CLI; `ctx.agent` carries the caller.
    pub kind: String,
    pub model: String,
}

/// What `onAccount` decided for one account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountOutcome {
    /// No middleware objected: the request may use this account.
    Use,
    /// One middleware returned `{ skip: true }`; `by` names it.
    Skip { by: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum RequestOutcome {
    Continue(Vec<u8>),
    Reject { status: u16, message: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum EventOutcome {
    Keep,
    Replace(Vec<u8>),
    Drop,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Hook {
    OnRequest,
    OnProvider,
    OnAccount,
    OnEvent,
    OnResponse,
    OnUsage,
}

impl Hook {
    fn name(self) -> &'static str {
        match self {
            Self::OnRequest => "onRequest",
            Self::OnProvider => "onProvider",
            Self::OnAccount => "onAccount",
            Self::OnEvent => "onEvent",
            Self::OnResponse => "onResponse",
            Self::OnUsage => "onUsage",
        }
    }
}

#[derive(Clone, Debug, Default)]
struct HookSet {
    on_request: bool,
    on_provider: bool,
    on_account: bool,
    on_event: bool,
    on_response: bool,
    on_usage: bool,
    /// `None` means every event; `Some([])` means no event.
    events: Option<Vec<String>>,
}

impl HookSet {
    fn any(&self) -> bool {
        self.on_request
            || self.on_provider
            || self.on_account
            || self.on_event
            || self.on_response
            || self.on_usage
    }

    fn wants_event(&self, name: &str) -> bool {
        match &self.events {
            None => true,
            Some(events) => events.iter().any(|event| event == name),
        }
    }

    fn names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for (enabled, name) in [
            (self.on_request, "onRequest"),
            (self.on_provider, "onProvider"),
            (self.on_account, "onAccount"),
            (self.on_event, "onEvent"),
            (self.on_response, "onResponse"),
            (self.on_usage, "onUsage"),
        ] {
            if enabled {
                names.push(name.to_string());
            }
        }
        names
    }
}

/// Where `console.*` lines from middleware go: `(source, level, message)`.
pub type MiddlewareLogSink = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Source files of one middleware, kept in memory so a worker never touches
/// the disk after the initial compile (and a save is picked up by a reload).
#[derive(Clone, Debug, Default)]
struct ModuleSources(Arc<StdMutex<HashMap<PathBuf, String>>>);

impl ModuleSources {
    fn get(&self, path: &Path) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .cloned()
    }

    fn insert(&self, path: PathBuf, source: String) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path, source);
    }
}

/// One loaded file and the metadata a change is detected from.
type WatchedFile = (PathBuf, Option<SystemTime>, u64);

/// The result of probing one middleware entry file.
#[derive(Debug)]
struct DiscoveredModule {
    hooks: HookSet,
    /// Validated routing strategy names exported by the module, sorted.
    strategies: Vec<String>,
    sources: ModuleSources,
    watched_files: Vec<WatchedFile>,
}

/// Per-module `console.*` budget: at most 60 log-panel lines per minute.
struct ConsoleThrottle {
    window: StdMutex<(Instant, u32)>,
}

impl ConsoleThrottle {
    fn new() -> Self {
        Self {
            window: StdMutex::new((Instant::now(), 0)),
        }
    }

    fn allow(&self) -> bool {
        let mut window = self
            .window
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if window.0.elapsed() >= Duration::from_secs(60) {
            *window = (Instant::now(), 0);
        }
        if window.1 >= 60 {
            return false;
        }
        window.1 += 1;
        true
    }
}

/// Frames a request-path worker may queue before a hook call waits.
const HOOK_QUEUE_CAPACITY: usize = 64;
/// Request-path workers per middleware. Two let a slow hook overlap the next
/// request without turning every plugin into a thread farm.
const HOOK_WORKERS: usize = 2;

/// Why one hook call failed, and whether it ran out of its time limit.
struct HookFailure {
    message: String,
    timed_out: bool,
}

struct HookJob {
    hook: Hook,
    input: String,
    ctx: String,
    limit: Duration,
    respond: tokio::sync::oneshot::Sender<Result<JsHookOutput, HookFailure>>,
}

/// Read-only fields one middleware's worker threads need.
///
/// A worker must never hold an `Arc<LoadedMiddleware>`: the middleware owns
/// the hook-pool senders and the `onUsage` sender whose receivers live in
/// those threads, so an `Arc<LoadedMiddleware>` in a worker would keep its own
/// parent alive forever and `reload()` would leak one OS thread (and one
/// QuickJS runtime) per swap. This struct carries no channel handles, so
/// dropping a middleware closes its workers' receivers and the threads exit.
struct WorkerConfig {
    name: String,
    entry: PathBuf,
    root: PathBuf,
    options: JsonValue,
    stats: Arc<MiddlewareStats>,
    sources: ModuleSources,
    console_throttle: Arc<ConsoleThrottle>,
    log_sink: Option<MiddlewareLogSink>,
}

/// A small pool of persistent request-path runtimes for one middleware.
///
/// Each worker compiles the module once and re-arms its deadline per call, so
/// module top-level state survives across requests (a sliding window, a
/// counter, a cached token) instead of being thrown away per hook.
struct HookPool {
    senders: StdMutex<Vec<mpsc::Sender<HookJob>>>,
    cursor: AtomicUsize,
}

impl HookPool {
    fn new() -> Self {
        Self {
            senders: StdMutex::new(Vec::new()),
            cursor: AtomicUsize::new(0),
        }
    }

    /// Make sure up to [`HOOK_WORKERS`] live workers exist. Workers that lost
    /// their receiver are dropped and replaced.
    fn ensure_workers(&self, config: &Arc<WorkerConfig>) {
        let mut senders = self
            .senders
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        senders.retain(|sender| !sender.is_closed());
        while senders.len() < HOOK_WORKERS {
            let (sender, receiver) = mpsc::channel(HOOK_QUEUE_CAPACITY);
            let worker = config.clone();
            std::thread::spawn(move || run_hook_worker(worker, receiver));
            senders.push(sender);
        }
    }

    async fn call(
        &self,
        config: &Arc<WorkerConfig>,
        hook: Hook,
        input: String,
        ctx: String,
        limit: Duration,
    ) -> Result<JsHookOutput, HookFailure> {
        self.ensure_workers(config);
        let sender = {
            let senders = self
                .senders
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if senders.is_empty() {
                return Err(HookFailure {
                    message: "No middleware hook worker is available".to_string(),
                    timed_out: false,
                });
            }
            let index = self.cursor.fetch_add(1, Ordering::Relaxed) % senders.len();
            senders[index].clone()
        };
        let (respond, response) = tokio::sync::oneshot::channel();
        sender
            .send(HookJob {
                hook,
                input,
                ctx,
                limit,
                respond,
            })
            .await
            .map_err(|_| HookFailure {
                message: "The middleware hook worker has stopped".to_string(),
                timed_out: false,
            })?;
        response.await.map_err(|_| HookFailure {
            message: "The middleware hook worker dropped the call".to_string(),
            timed_out: false,
        })?
    }
}

/// One seat a routing strategy orders, matching Magpie's `routes.Seat` JSON.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StrategySeat {
    pub key: String,
    pub account: bool,
    pub known: bool,
    pub learns: bool,
    pub used: f64,
    /// When the seat's windows renew, in Unix milliseconds.
    pub soon: Vec<i64>,
    pub pace: f64,
    pub weight: i32,
    pub resting: bool,
    pub tokens: f64,
}

/// One strategy a gateway module exports, as a router's strategy picker lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewareStrategyInfo {
    /// Full routing key `<short plugin name>/<strategy name>`.
    pub id: String,
    /// The strategy's own name inside the module.
    pub name: String,
    /// The plugin's short routing prefix.
    pub plugin: String,
    pub plugin_id: String,
}

struct StrategyJob {
    strategy: String,
    pool_json: String,
    seats_json: String,
    options_json: String,
    limit: Duration,
    respond: std::sync::mpsc::Sender<Result<String, String>>,
}

struct LoadedMiddleware {
    plugin_id: String,
    spec: String,
    name: String,
    /// Sanitized short plugin name used as the `<short>/<name>` routing prefix.
    strategy_prefix: String,
    /// Routing strategy names the module exports (sorted).
    strategies: Vec<String>,
    entry: PathBuf,
    root: PathBuf,
    options: JsonValue,
    hooks: HookSet,
    stats: Arc<MiddlewareStats>,
    sources: ModuleSources,
    watched_files: Vec<WatchedFile>,
    hook_pool: HookPool,
    /// Dedicated `onUsage` queue; `None` when the module has no `onUsage`.
    usage_tx: Option<mpsc::Sender<String>>,
    /// Dedicated routing-strategy queue; `None` when the module exports none.
    strategy_tx: Option<StdMutex<std::sync::mpsc::SyncSender<StrategyJob>>>,
    console_throttle: Arc<ConsoleThrottle>,
    log_sink: Option<MiddlewareLogSink>,
    /// The channel-free snapshot its worker threads own.
    worker_config: Arc<WorkerConfig>,
}

impl LoadedMiddleware {
    /// Full routing key for one of the module's strategies.
    fn strategy_id(&self, name: &str) -> String {
        format!("{}/{name}", self.strategy_prefix)
    }

    /// Whether this module serves `strategy_key`.
    fn has_strategy(&self, strategy_key: &str) -> bool {
        self.strategies
            .iter()
            .any(|name| self.strategy_id(name) == strategy_key)
    }

    /// Whether any source file changed since it was loaded (or vanished).
    fn files_changed(&self) -> bool {
        self.watched_files
            .iter()
            .any(|(path, mtime, size)| match std::fs::metadata(path) {
                Ok(metadata) => {
                    metadata.modified().ok() != *mtime || metadata.len() != *size
                }
                Err(_) => true,
            })
    }

    /// Ask one of this module's strategies for an order of `seats`.
    ///
    /// A passed `Null` options value means the module's configured plugin
    /// options, the same object every hook receives. The returned order is
    /// checked to be a permutation of `seats`; any failure is recorded on the
    /// module's stats and returned so the caller can fail open.
    fn run_strategy(
        &self,
        strategy_key: &str,
        pool_info: &str,
        seats: &[StrategySeat],
        options: &JsonValue,
        limit: Duration,
    ) -> Result<Vec<usize>, String> {
        let Some(strategy_name) = self
            .strategies
            .iter()
            .find(|name| self.strategy_id(name) == strategy_key)
        else {
            return Err(format!(
                "Middleware strategy '{strategy_key}' is not exported by '{}'",
                self.name
            ));
        };
        let Some(sender) = self.strategy_tx.as_ref() else {
            return Err(format!(
                "Middleware strategy '{strategy_key}' has no worker"
            ));
        };
        let effective_options = if options.is_null() {
            &self.options
        } else {
            options
        };
        let pool_json = serde_json::to_string(pool_info)
            .map_err(|error| format!("Failed to encode strategy pool: {error}"))?;
        let seats_json = serde_json::to_string(seats)
            .map_err(|error| format!("Failed to encode strategy seats: {error}"))?;
        let options_json = serde_json::to_string(effective_options)
            .map_err(|error| format!("Failed to encode strategy options: {error}"))?;

        let started = Instant::now();
        let (respond, response) = std::sync::mpsc::channel();
        let job = StrategyJob {
            strategy: strategy_name.clone(),
            pool_json,
            seats_json,
            options_json,
            limit,
            respond,
        };
        let send_result = {
            let sender = sender
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            sender.try_send(job)
        };
        let outcome = match send_result {
            Ok(()) => match response.recv_timeout(limit) {
                Ok(Ok(raw_order)) => parse_strategy_order(&raw_order, seats),
                Ok(Err(message)) => Err(message),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
                    "strategy '{strategy_key}' exceeded its {} ms time limit",
                    limit.as_millis()
                )),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(format!(
                    "strategy '{strategy_key}' worker stopped without an answer"
                )),
            },
            Err(std::sync::mpsc::TrySendError::Full(_)) => Err(format!(
                "strategy '{strategy_key}' runtime was busy past the time a strategy has"
            )),
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => Err(format!(
                "strategy '{strategy_key}' worker has stopped"
            )),
        };
        let micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        self.stats.record_call(micros);
        match outcome {
            Ok(order) => Ok(order),
            Err(message) => {
                self.stats.record_failure(&message);
                log::warn!(
                    "middleware '{}' strategy '{strategy_key}' failed: {message}; keeping the listed order",
                    self.name
                );
                Err(message)
            }
        }
    }
}

/// Parse and validate the JSON a strategy returned as a permutation of
/// `seats`. Both seat indexes and seat keys are accepted; duplicates,
/// unknown keys, out-of-range or fractional indexes, and lists of the wrong
/// length are rejected.
fn parse_strategy_order(raw_order: &str, seats: &[StrategySeat]) -> Result<Vec<usize>, String> {
    let invalid = || {
        let preview: String = raw_order.chars().take(200).collect();
        format!(
            "strategy returned {preview}, not an order of its {} seats",
            seats.len()
        )
    };
    let value: JsonValue = serde_json::from_str(raw_order).map_err(|_| invalid())?;
    let Some(items) = value.as_array() else {
        return Err(invalid());
    };
    if items.len() != seats.len() {
        return Err(invalid());
    }
    let mut order = Vec::with_capacity(seats.len());
    let mut seen = vec![false; seats.len()];
    for item in items {
        let index = match item {
            JsonValue::Number(number) => {
                let Some(value) = number.as_f64() else {
                    return Err(invalid());
                };
                if !value.is_finite()
                    || value.fract() != 0.0
                    || value < 0.0
                    || value >= seats.len() as f64
                {
                    return Err(invalid());
                }
                value as usize
            }
            JsonValue::String(key) => {
                let Some(index) = seats
                    .iter()
                    .enumerate()
                    .find(|(index, seat)| !seen[*index] && seat.key == *key)
                    .map(|(index, _)| index)
                else {
                    return Err(invalid());
                };
                index
            }
            _ => return Err(invalid()),
        };
        if seen[index] {
            return Err(invalid());
        }
        seen[index] = true;
        order.push(index);
    }
    Ok(order)
}

struct LoadError {
    plugin_id: String,
    spec: String,
    name: String,
    path: String,
    error: String,
}

struct Snapshot {
    modules: Vec<Arc<LoadedMiddleware>>,
    errors: Vec<LoadError>,
    has_any: bool,
    has_usage: bool,
    has_request: bool,
    has_provider: bool,
    has_account: bool,
    has_event: bool,
    has_response: bool,
}

impl Snapshot {
    fn empty() -> Self {
        Self {
            modules: Vec::new(),
            errors: Vec::new(),
            has_any: false,
            has_usage: false,
            has_request: false,
            has_provider: false,
            has_account: false,
            has_event: false,
            has_response: false,
        }
    }
}

/// Shared middleware state managed alongside the plugin manager.
pub struct MiddlewareRuntime {
    db: SqliteDbState,
    paths: PluginPaths,
    snapshot: Arc<RwLock<Arc<Snapshot>>>,
    reload_lock: tokio::sync::Mutex<()>,
    /// The HMAC key `onAccount` refs are made with, read from
    /// `account-ref.key` on first use and kept for the process lifetime.
    ref_key: StdMutex<Option<Vec<u8>>>,
    /// `console.*` lines also go to the plugin runtime log, when configured.
    log_sink: Option<MiddlewareLogSink>,
    /// Throttles the mtime sweep to once per second on the hot path.
    last_mtime_check: StdMutex<Instant>,
    hot_reload_pending: AtomicBool,
    /// Set only when the runtime is owned by an `Arc`, so a file change seen
    /// on the hot path can schedule a background reload.
    self_ref: StdMutex<Option<Weak<MiddlewareRuntime>>>,
    limits: HookLimits,
}

/// Every runtime built through `new_shared`, so the model router can reach
/// loaded middleware strategies without holding a middleware handle of its
/// own. Weak references keep test runtimes from leaking.
static STRATEGY_RUNTIMES: std::sync::OnceLock<StdMutex<Vec<Weak<MiddlewareRuntime>>>> =
    std::sync::OnceLock::new();

fn register_strategy_runtime(runtime: &Arc<MiddlewareRuntime>) {
    let registry = STRATEGY_RUNTIMES.get_or_init(|| StdMutex::new(Vec::new()));
    let mut runtimes = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    runtimes.retain(|weak| weak.strong_count() > 0);
    runtimes.push(Arc::downgrade(runtime));
}

/// Run a loaded middleware routing strategy by its `<short>/<name>` key.
///
/// Not loaded, a throw, a timeout and an invalid order all return `Err`;
/// callers fail open by keeping the listed order.
pub fn run_registered_strategy(
    strategy_key: &str,
    pool_info: &str,
    seats: &[StrategySeat],
    options: &JsonValue,
) -> Result<Vec<usize>, String> {
    let runtimes: Vec<Arc<MiddlewareRuntime>> = {
        let registry = STRATEGY_RUNTIMES.get_or_init(|| StdMutex::new(Vec::new()));
        let mut registered = registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registered.retain(|weak| weak.strong_count() > 0);
        registered
            .iter()
            .rev()
            .filter_map(|weak| weak.upgrade())
            .collect()
    };
    for runtime in runtimes {
        if runtime.has_strategy(strategy_key) {
            return runtime.run_strategy(strategy_key, pool_info, seats, options);
        }
    }
    Err(format!(
        "Middleware strategy '{strategy_key}' is not loaded"
    ))
}

impl MiddlewareRuntime {
    pub fn new(db: SqliteDbState, paths: PluginPaths) -> Self {
        Self::build(db, paths, None, None, HookLimits::default())
    }

    /// Build an `Arc`-owned runtime that can schedule its own hot reload when
    /// a local middleware file changes on disk.
    pub fn new_shared(
        db: SqliteDbState,
        paths: PluginPaths,
        log_sink: Option<MiddlewareLogSink>,
    ) -> Arc<Self> {
        let runtime = Arc::new_cyclic(|weak| {
            Self::build(
                db,
                paths,
                log_sink,
                Some(weak.clone()),
                HookLimits::default(),
            )
        });
        register_strategy_runtime(&runtime);
        runtime
    }

    #[cfg(test)]
    fn new_shared_with_limits(
        db: SqliteDbState,
        paths: PluginPaths,
        log_sink: Option<MiddlewareLogSink>,
        limits: HookLimits,
    ) -> Arc<Self> {
        let runtime =
            Arc::new_cyclic(|weak| Self::build(db, paths, log_sink, Some(weak.clone()), limits));
        register_strategy_runtime(&runtime);
        runtime
    }

    fn build(
        db: SqliteDbState,
        paths: PluginPaths,
        log_sink: Option<MiddlewareLogSink>,
        self_ref: Option<Weak<MiddlewareRuntime>>,
        limits: HookLimits,
    ) -> Self {
        Self {
            db,
            paths,
            snapshot: Arc::new(RwLock::new(Arc::new(Snapshot::empty()))),
            reload_lock: tokio::sync::Mutex::new(()),
            ref_key: StdMutex::new(None),
            log_sink,
            last_mtime_check: StdMutex::new(Instant::now()),
            hot_reload_pending: AtomicBool::new(false),
            self_ref: StdMutex::new(self_ref),
            limits,
        }
    }

    /// Route `console.*` output to the plugin runtime log as well.
    pub fn with_log_sink(mut self, sink: MiddlewareLogSink) -> Self {
        self.log_sink = Some(sink);
        self
    }

    fn current(&self) -> Arc<Snapshot> {
        let snapshot = self.current_raw();
        self.maybe_hot_reload(&snapshot);
        snapshot
    }

    fn current_raw(&self) -> Arc<Snapshot> {
        self.snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// At most once a second, compare the loaded files' mtime/size against the
    /// snapshot and schedule a background reload when something changed. This
    /// makes "save the file, next request uses it" work without a manual
    /// reload, while a plugin-free installation pays one `Vec::is_empty`.
    fn maybe_hot_reload(&self, snapshot: &Snapshot) {
        if snapshot.modules.is_empty() {
            return;
        }
        {
            let mut last = self
                .last_mtime_check
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if last.elapsed() < Duration::from_secs(1) {
                return;
            }
            *last = Instant::now();
        }
        if !snapshot.modules.iter().any(|module| module.files_changed()) {
            return;
        }
        if self.hot_reload_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let target = self
            .self_ref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(target) = target else {
            self.hot_reload_pending.store(false, Ordering::SeqCst);
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.hot_reload_pending.store(false, Ordering::SeqCst);
            return;
        };
        handle.spawn(async move {
            if let Some(runtime) = target.upgrade() {
                log::info!("middleware source changed on disk; reloading");
                runtime.reload().await;
            }
        });
    }

    /// Whether any enabled middleware wants a gateway hook. The gateway calls
    /// this before it parses a body, so a plugin-free installation pays
    /// nothing.
    pub fn has_active_middlewares(&self) -> bool {
        self.current().has_any
    }

    /// Per-hook presence checks. The gateway consults these before it pays
    /// for body parsing (`onRequest`), body copies (`onProvider`), response
    /// rewriting (`onResponse`) or SSE framing (`onEvent`).
    pub fn has_request_hooks(&self) -> bool {
        self.current().has_request
    }

    pub fn has_provider_hooks(&self) -> bool {
        self.current().has_provider
    }

    pub fn has_on_account_hooks(&self) -> bool {
        self.current().has_account
    }

    pub fn has_event_hooks(&self) -> bool {
        self.current().has_event
    }

    pub fn has_response_hooks(&self) -> bool {
        self.current().has_response
    }

    pub fn has_usage_hooks(&self) -> bool {
        self.current().has_usage
    }

    fn has_strategy(&self, strategy_key: &str) -> bool {
        self.current_raw()
            .modules
            .iter()
            .any(|module| module.has_strategy(strategy_key))
    }

    /// Every routing strategy the loaded middleware export, sorted by ID.
    pub fn list_strategies(&self) -> Vec<MiddlewareStrategyInfo> {
        let snapshot = self.current();
        let mut strategies = Vec::new();
        for module in &snapshot.modules {
            for name in &module.strategies {
                strategies.push(MiddlewareStrategyInfo {
                    id: module.strategy_id(name),
                    name: name.clone(),
                    plugin: module.strategy_prefix.clone(),
                    plugin_id: module.plugin_id.clone(),
                });
            }
        }
        strategies.sort_by(|left, right| left.id.cmp(&right.id));
        strategies
    }

    /// Run one routing strategy loaded from middleware.
    ///
    /// `strategy_key` is `<short plugin name>/<strategy name>`. The returned
    /// order is a permutation of indexes into `seats`. A missing strategy,
    /// throw, timeout or invalid return is an error; callers fail open by
    /// keeping the listed order.
    pub fn run_strategy(
        &self,
        strategy_key: &str,
        pool_info: &str,
        seats: &[StrategySeat],
        options: &JsonValue,
    ) -> Result<Vec<usize>, String> {
        let snapshot = self.current();
        let Some(module) = snapshot
            .modules
            .iter()
            .find(|module| module.has_strategy(strategy_key))
        else {
            return Err(format!(
                "Middleware strategy '{strategy_key}' is not loaded"
            ));
        };
        module.run_strategy(
            strategy_key,
            pool_info,
            seats,
            options,
            self.limits.strategy,
        )
    }

    /// Re-read installed plugins, compile-check their modules and swap the
    /// active set. Called at startup and after every plugin change.
    pub async fn reload(&self) -> Vec<MiddlewareStateView> {
        let _guard = self.reload_lock.lock().await;
        self.hot_reload_pending.store(false, Ordering::SeqCst);
        *self
            .last_mtime_check
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Instant::now();
        let previous_stats: HashMap<String, Arc<MiddlewareStats>> = self
            .current_raw()
            .modules
            .iter()
            .map(|module| (module.plugin_id.clone(), module.stats.clone()))
            .collect();
        let records = match store::list_installed_plugins(&self.db) {
            Ok(records) => records,
            Err(error) => {
                log::warn!("failed to list plugins for the middleware runtime: {error}");
                return self.states();
            }
        };

        let mut modules = Vec::new();
        let mut errors = Vec::new();
        for record in records {
            if !record.enabled
                || !matches!(record.kind, PluginKind::Middleware | PluginKind::Both)
                || record.middleware_entry.trim().is_empty()
            {
                continue;
            }
            let Some((entry, root)) = entry_and_root(&self.paths, &record) else {
                errors.push(LoadError {
                    plugin_id: record.id.clone(),
                    spec: record.spec.clone(),
                    name: display_name(&record),
                    path: String::new(),
                    error: "The middleware entry file does not exist".to_string(),
                });
                continue;
            };

            let entry_for_discovery = entry.clone();
            let root_for_discovery = root.clone();
            let discovered = tokio::task::spawn_blocking(move || {
                discover_module(&entry_for_discovery, &root_for_discovery)
            })
            .await;
            match discovered {
                Ok(Ok(discovered)) => {
                    // A reload must not reset the counters the settings pane
                    // shows for a plugin that stayed installed.
                    let stats = previous_stats
                        .get(&record.id)
                        .cloned()
                        .unwrap_or_default();
                    let (usage_tx, usage_rx) = if discovered.hooks.on_usage {
                        let (usage_tx, usage_rx) = mpsc::channel(USAGE_QUEUE_CAPACITY);
                        (Some(usage_tx), Some(usage_rx))
                    } else {
                        (None, None)
                    };
                    let (strategy_tx, strategy_rx) = if discovered.strategies.is_empty() {
                        (None, None)
                    } else {
                        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
                        (Some(StdMutex::new(sender)), Some(receiver))
                    };
                    let display_name = display_name(&record);
                    let strategy_prefix = plugin_strategy_prefix(&record);
                    let console_throttle = Arc::new(ConsoleThrottle::new());
                    let worker_config = Arc::new(WorkerConfig {
                        name: display_name.clone(),
                        entry: entry.clone(),
                        root: root.clone(),
                        options: record.options.clone(),
                        stats: stats.clone(),
                        sources: discovered.sources.clone(),
                        console_throttle: console_throttle.clone(),
                        log_sink: self.log_sink.clone(),
                    });
                    let module = Arc::new(LoadedMiddleware {
                        plugin_id: record.id.clone(),
                        spec: record.spec.clone(),
                        name: display_name,
                        strategy_prefix,
                        strategies: discovered.strategies,
                        entry,
                        root,
                        options: record.options.clone(),
                        hooks: discovered.hooks,
                        stats,
                        sources: discovered.sources,
                        watched_files: discovered.watched_files,
                        hook_pool: HookPool::new(),
                        usage_tx,
                        strategy_tx,
                        console_throttle,
                        log_sink: self.log_sink.clone(),
                        worker_config: worker_config.clone(),
                    });
                    if let Some(receiver) = usage_rx {
                        let usage_config = worker_config.clone();
                        std::thread::spawn(move || run_usage_worker(usage_config, receiver));
                    }
                    if let Some(receiver) = strategy_rx {
                        std::thread::spawn(move || run_strategy_worker(worker_config, receiver));
                    }
                    modules.push(module);
                }
                Ok(Err(error)) => errors.push(LoadError {
                    plugin_id: record.id.clone(),
                    spec: record.spec.clone(),
                    name: display_name(&record),
                    path: entry.to_string_lossy().to_string(),
                    error,
                }),
                Err(error) => errors.push(LoadError {
                    plugin_id: record.id.clone(),
                    spec: record.spec.clone(),
                    name: display_name(&record),
                    path: entry.to_string_lossy().to_string(),
                    error: format!("Middleware load task failed: {error}"),
                }),
            }
        }

        let has_any = modules.iter().any(|module| module.hooks.any());
        let has_usage = modules.iter().any(|module| module.hooks.on_usage);
        let has_request = modules.iter().any(|module| module.hooks.on_request);
        let has_provider = modules.iter().any(|module| module.hooks.on_provider);
        let has_account = modules.iter().any(|module| module.hooks.on_account);
        let has_event = modules.iter().any(|module| module.hooks.on_event);
        let has_response = modules.iter().any(|module| module.hooks.on_response);
        let snapshot = Snapshot {
            modules,
            errors,
            has_any,
            has_usage,
            has_request,
            has_provider,
            has_account,
            has_event,
            has_response,
        };
        log::info!(
            "gateway middleware reloaded: {} active, {} failed",
            snapshot.modules.len(),
            snapshot.errors.len()
        );
        *self
            .snapshot
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(snapshot);
        self.states()
    }

    pub fn states(&self) -> Vec<MiddlewareStateView> {
        let snapshot = self.current();
        let mut views = Vec::with_capacity(snapshot.modules.len() + snapshot.errors.len());
        for module in &snapshot.modules {
            views.push(MiddlewareStateView {
                plugin_id: module.plugin_id.clone(),
                spec: module.spec.clone(),
                name: module.name.clone(),
                path: module.entry.to_string_lossy().to_string(),
                hooks: module.hooks.names(),
                events: module.hooks.events.clone(),
                calls: module.stats.calls(),
                failures: module.stats.failures(),
                avg_micros: module.stats.average_micros(),
                last_error: module.stats.last_error(),
                load_error: None,
                usage_rows: module.stats.usage_rows(),
                usage_dropped: module.stats.usage_dropped(),
                strategies: module
                    .strategies
                    .iter()
                    .map(|name| module.strategy_id(name))
                    .collect(),
            });
        }
        for error in &snapshot.errors {
            views.push(MiddlewareStateView {
                plugin_id: error.plugin_id.clone(),
                spec: error.spec.clone(),
                name: error.name.clone(),
                path: error.path.clone(),
                hooks: Vec::new(),
                events: None,
                calls: 0,
                failures: 0,
                avg_micros: 0,
                last_error: None,
                load_error: Some(error.error.clone()),
                usage_rows: 0,
                usage_dropped: 0,
                strategies: Vec::new(),
            });
        }
        views
    }

    // ---- hooks -------------------------------------------------------------

    /// Run `onRequest` on one agent body. A reject ends the chain; every other
    /// failure keeps the previous body (fail-open). A hook that runs out of
    /// time sits out the rest of this request.
    pub async fn run_on_request(
        &self,
        body: &[u8],
        info: &RequestInfo,
        state: &MiddlewareState,
    ) -> RequestOutcome {
        self.run_on_request_with_limit(body, info, state, self.limits.request)
            .await
    }

    async fn run_on_request_with_limit(
        &self,
        body: &[u8],
        info: &RequestInfo,
        state: &MiddlewareState,
        limit: Duration,
    ) -> RequestOutcome {
        let snapshot = self.current();
        let modules: Vec<Arc<LoadedMiddleware>> = snapshot
            .modules
            .iter()
            .filter(|module| module.hooks.on_request)
            .cloned()
            .collect();
        if modules.is_empty() {
            return RequestOutcome::Continue(body.to_vec());
        }
        let Ok(mut current_text) = String::from_utf8(body.to_vec()) else {
            return RequestOutcome::Continue(body.to_vec());
        };
        let mut value: JsonValue = match serde_json::from_str(&current_text) {
            Ok(value) => value,
            Err(_) => return RequestOutcome::Continue(body.to_vec()),
        };
        if !value.is_object() {
            return RequestOutcome::Continue(body.to_vec());
        }
        let original_stream = value.get("stream").cloned();
        let info_json = serde_json::to_value(info).unwrap_or_else(|_| json!({}));

        for module in modules {
            if state.is_sat_out(&module.plugin_id) {
                continue;
            }
            let ctx_json = state.ctx_json(&info_json, &module, json!({}));
            match invoke(&module, Hook::OnRequest, &current_text, &ctx_json, limit).await {
                Ok(output) => {
                    let JsHookOutput {
                        value: hook_value,
                        reject,
                        state: next_state,
                        headers,
                    } = output;
                    if let Some(next_state) = next_state {
                        state.set_plugin_state(&module.plugin_id, next_state);
                    }
                    if !headers.is_empty() {
                        state.merge_request_headers(headers);
                        state.record_rewrite(MiddlewareRewriteStage::Request, &module);
                    }
                    if let Some(reject) = reject {
                        return RequestOutcome::Reject {
                            status: reject.status,
                            message: reject.message,
                        };
                    }
                    match hook_value {
                        JsHookValue::Undefined => {}
                        JsHookValue::Null => {
                            module.stats.record_failure(
                                "onRequest returned null; keeping the request as it was",
                            );
                        }
                        JsHookValue::Object {
                            value: mut next,
                            raw,
                        } => {
                            let next_text =
                                restore_stream_field(&module, &original_stream, &mut next, raw);
                            if next != value {
                                state.record_rewrite(MiddlewareRewriteStage::Request, &module);
                            }
                            value = next;
                            current_text = next_text;
                        }
                    }
                }
                Err(failure) => {
                    // `invoke` already recorded the failure.
                    if failure.timed_out {
                        state.mark_sat_out(&module.plugin_id);
                    }
                }
            }
        }

        RequestOutcome::Continue(current_text.into_bytes())
    }

    /// Run `onProvider` for one provider try. `null`, a rejection, a throw or
    /// a timeout all keep the body as it was.
    pub async fn run_on_provider(
        &self,
        body: &[u8],
        info: &RequestInfo,
        target: &ProviderTarget,
        state: &MiddlewareState,
    ) -> Vec<u8> {
        self.run_on_provider_with_headers(body, info, target, state)
            .await
            .0
    }

    /// `run_on_provider` plus the header patch this attempt's hooks asked for.
    ///
    /// Each provider try is independent, so the patch is returned to the
    /// caller instead of being folded into the request-wide state.
    pub async fn run_on_provider_with_headers(
        &self,
        body: &[u8],
        info: &RequestInfo,
        target: &ProviderTarget,
        state: &MiddlewareState,
    ) -> (Vec<u8>, HeaderMutations) {
        let snapshot = self.current();
        let modules: Vec<Arc<LoadedMiddleware>> = snapshot
            .modules
            .iter()
            .filter(|module| module.hooks.on_provider)
            .cloned()
            .collect();
        if modules.is_empty() {
            return (body.to_vec(), HeaderMutations::default());
        }
        let Ok(mut current_text) = String::from_utf8(body.to_vec()) else {
            return (body.to_vec(), HeaderMutations::default());
        };
        let mut value: JsonValue = match serde_json::from_str::<JsonValue>(&current_text) {
            Ok(value) if value.is_object() => value,
            _ => return (body.to_vec(), HeaderMutations::default()),
        };
        let original_stream = value.get("stream").cloned();
        let request_json = serde_json::to_value(info).unwrap_or_else(|_| json!({}));
        let target_json = serde_json::to_value(target).unwrap_or_else(|_| json!({}));
        let mut mutations = HeaderMutations::default();

        for module in modules {
            if state.is_sat_out(&module.plugin_id) {
                continue;
            }
            let ctx_json =
                state.ctx_json(&request_json, &module, json!({ "provider": target_json }));
            match invoke(
                &module,
                Hook::OnProvider,
                &current_text,
                &ctx_json,
                self.limits.request,
            )
            .await
            {
                Ok(JsHookOutput {
                    value: hook_value,
                    reject,
                    state: next_state,
                    headers,
                }) => {
                    if let Some(next_state) = next_state {
                        state.set_plugin_state(&module.plugin_id, next_state);
                    }
                    if reject.is_some() {
                        // `onProvider` only rewrites one try's body; it is not
                        // allowed to reject the request, so the rejection is
                        // ignored and the body stays as it was (fail-open).
                        module.stats.record_failure(
                            "onProvider called ctx.reject; onProvider cannot reject a request, keeping the body as it was",
                        );
                        continue;
                    }
                    if !headers.is_empty() {
                        mutations.merge(headers);
                        state.record_rewrite(MiddlewareRewriteStage::Provider, &module);
                    }
                    match hook_value {
                        JsHookValue::Object {
                            value: mut next,
                            raw,
                        } => {
                            let next_text =
                                restore_stream_field(&module, &original_stream, &mut next, raw);
                            if next != value {
                                state.record_rewrite(MiddlewareRewriteStage::Provider, &module);
                            }
                            value = next;
                            current_text = next_text;
                        }
                        JsHookValue::Undefined => {}
                        JsHookValue::Null => module
                            .stats
                            .record_failure("onProvider returned null; a request can't be dropped"),
                    }
                }
                Err(failure) => {
                    if failure.timed_out {
                        state.mark_sat_out(&module.plugin_id);
                    }
                }
            }
        }

        (current_text.into_bytes(), mutations)
    }

    /// Ask every `onAccount` middleware about one candidate account, in
    /// order. The first `{ skip: true }` passes the account over; a hook that
    /// throws, times out, returns null/undefined or anything that is not
    /// `{ skip: true }` fails open.
    pub async fn run_on_account(
        &self,
        info: &RequestInfo,
        candidate: &AccountCandidate,
        state: &MiddlewareState,
    ) -> AccountOutcome {
        let snapshot = self.current();
        let modules: Vec<Arc<LoadedMiddleware>> = snapshot
            .modules
            .iter()
            .filter(|module| module.hooks.on_account)
            .cloned()
            .collect();
        if modules.is_empty() {
            return AccountOutcome::Use;
        }
        let info_json = serde_json::to_value(info).unwrap_or_else(|_| json!({}));

        for module in modules {
            if state.is_sat_out(&module.plugin_id) {
                continue;
            }
            // The ref is keyed per middleware: two middleware see different
            // refs for the same account, and neither can turn one back into
            // the account's key without this machine's key.
            let account = json!({
                "ref": self.account_ref(&module, candidate),
                "provider": candidate.provider_id,
                "name": candidate.provider_name,
                "kind": candidate.kind,
                "model": candidate.model,
            });
            state.set_account(&module.plugin_id, account.clone());
            let ctx_json = state.ctx_json(&info_json, &module, json!({}));
            match invoke(
                &module,
                Hook::OnAccount,
                &account.to_string(),
                &ctx_json,
                self.limits.request,
            )
            .await
            {
                Ok(output) => {
                    if let Some(next_state) = output.state {
                        state.set_plugin_state(&module.plugin_id, next_state);
                    }
                    if let JsHookValue::Object { value: said, .. } = output.value {
                        if said.get("skip").and_then(JsonValue::as_bool) == Some(true) {
                            return AccountOutcome::Skip {
                                by: rewrite_label(&module),
                            };
                        }
                    }
                }
                Err(failure) => {
                    // `invoke` already recorded the failure; fail open.
                    if failure.timed_out {
                        state.mark_sat_out(&module.plugin_id);
                    }
                }
            }
        }
        AccountOutcome::Use
    }

    /// The key `onAccount` refs are made with: `account-ref.key` when it can
    /// be read or created, otherwise a per-run random key (with a warning).
    fn ref_key(&self) -> Vec<u8> {
        let mut guard = self
            .ref_key
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(key) = guard.as_ref() {
            return key.clone();
        }
        let key = match load_or_create_ref_key(&self.paths) {
            Ok(key) => key,
            Err(error) => {
                log::warn!("plugin middleware account refs are this run's only: {error}");
                let mut key = vec![0u8; 32];
                let _ = ring::rand::SystemRandom::new().fill(&mut key);
                key
            }
        };
        *guard = Some(key.clone());
        key
    }

    fn account_ref(&self, module: &LoadedMiddleware, candidate: &AccountCandidate) -> String {
        let key = self.ref_key();
        let hmac_key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &key);
        let mut context = ring::hmac::Context::with_key(&hmac_key);
        for part in [
            "ai-toolbox account ref v1",
            middleware_identity(module),
            candidate.provider_id.as_str(),
            candidate.account_key.as_str(),
        ] {
            context.update(part.as_bytes());
            context.update(&[0]);
        }
        hex::encode(&context.sign().as_ref()[..16])
    }

    /// Run `onResponse` on a whole JSON reply. `ctx.status` is the reply's
    /// status. `null`, a throw or a timeout keeps the body as it was.
    pub async fn run_on_response(
        &self,
        body: &[u8],
        info: &RequestInfo,
        status: u16,
        state: &MiddlewareState,
    ) -> Vec<u8> {
        let snapshot = self.current();
        let modules: Vec<Arc<LoadedMiddleware>> = snapshot
            .modules
            .iter()
            .filter(|module| module.hooks.on_response)
            .cloned()
            .collect();
        if modules.is_empty() {
            return body.to_vec();
        }
        let Ok(mut current_text) = String::from_utf8(body.to_vec()) else {
            return body.to_vec();
        };
        let mut value: JsonValue = match serde_json::from_str(&current_text) {
            Ok(value) => value,
            Err(_) => return body.to_vec(),
        };
        let request_json = serde_json::to_value(info).unwrap_or_else(|_| json!({}));
        for module in modules {
            if state.is_sat_out(&module.plugin_id) {
                continue;
            }
            let ctx_json = state.ctx_json(&request_json, &module, json!({ "status": status }));
            match invoke(
                &module,
                Hook::OnResponse,
                &current_text,
                &ctx_json,
                self.limits.response,
            )
            .await
            {
                Ok(output) => {
                    if let Some(next_state) = output.state {
                        state.set_plugin_state(&module.plugin_id, next_state);
                    }
                    match output.value {
                        JsHookValue::Object { value: next, raw } => {
                            if next != value {
                                state.record_rewrite(MiddlewareRewriteStage::Response, &module);
                            }
                            value = next;
                            current_text = raw;
                        }
                        JsHookValue::Undefined => {}
                        JsHookValue::Null => module.stats.record_failure(
                            "onResponse returned null; a whole reply can't be dropped",
                        ),
                    }
                }
                Err(failure) => {
                    if failure.timed_out {
                        state.mark_sat_out(&module.plugin_id);
                    }
                }
            }
        }
        current_text.into_bytes()
    }

    /// Run `onEvent` for one stream event whose data is a JSON object.
    /// `events` on the module is the whitelist; absent means every event.
    pub async fn run_on_event(
        &self,
        event_name: &str,
        data: &[u8],
        info: &RequestInfo,
        state: &MiddlewareState,
    ) -> EventOutcome {
        let snapshot = self.current();
        let modules: Vec<Arc<LoadedMiddleware>> = snapshot
            .modules
            .iter()
            .filter(|module| module.hooks.on_event && module.hooks.wants_event(event_name))
            .cloned()
            .collect();
        if modules.is_empty() {
            return EventOutcome::Keep;
        }
        let Ok(mut current_text) = String::from_utf8(data.to_vec()) else {
            return EventOutcome::Keep;
        };
        let mut value: JsonValue = match serde_json::from_str::<JsonValue>(&current_text) {
            Ok(value) if value.is_object() => value,
            _ => return EventOutcome::Keep,
        };
        let request_json = serde_json::to_value(info).unwrap_or_else(|_| json!({}));
        let mut changed = false;

        for module in modules {
            if state.is_sat_out(&module.plugin_id) {
                continue;
            }
            let ctx_json = state.ctx_json(&request_json, &module, json!({}));
            match invoke(
                &module,
                Hook::OnEvent,
                &current_text,
                &ctx_json,
                self.limits.event,
            )
            .await
            {
                Ok(output) => {
                    if let Some(next_state) = output.state {
                        state.set_plugin_state(&module.plugin_id, next_state);
                    }
                    match output.value {
                        JsHookValue::Undefined => {}
                        JsHookValue::Null => {
                            state.record_rewrite(MiddlewareRewriteStage::Response, &module);
                            return EventOutcome::Drop;
                        }
                        JsHookValue::Object { value: next, raw } => {
                            if next != value {
                                state.record_rewrite(MiddlewareRewriteStage::Response, &module);
                                value = next;
                                current_text = raw;
                                changed = true;
                            }
                        }
                    }
                }
                Err(failure) => {
                    // A normal per-event error only skips this frame; a
                    // timeout sits the plugin out for the rest of the request.
                    if failure.timed_out {
                        state.mark_sat_out(&module.plugin_id);
                    }
                }
            }
        }

        if !changed {
            return EventOutcome::Keep;
        }
        EventOutcome::Replace(current_text.into_bytes())
    }

    /// Compile every `onEvent` module once into a session that lives as long
    /// as one SSE stream. `None` when no module wants stream events.
    pub async fn open_event_session(
        &self,
        info: &RequestInfo,
        state: &MiddlewareState,
    ) -> Option<EventSession> {
        let snapshot = self.current();
        let modules: Vec<Arc<LoadedMiddleware>> = snapshot
            .modules
            .iter()
            .filter(|module| module.hooks.on_event)
            .cloned()
            .collect();
        if modules.is_empty() {
            return None;
        }
        let info_json = serde_json::to_value(info).unwrap_or_else(|_| json!({}));
        let event_limit = self.limits.event;
        let mut workers = Vec::with_capacity(modules.len());
        for module in modules {
            let (tx, rx) = mpsc::channel(EVENT_SESSION_QUEUE);
            let worker_module = module.clone();
            let worker_state = state.clone();
            let worker_info = info_json.clone();
            let label = rewrite_label(&module);
            tokio::task::spawn_blocking(move || {
                run_event_session(worker_module, worker_info, worker_state, rx, event_limit);
            });
            workers.push(EventWorker {
                tx,
                events: module.hooks.events.clone(),
                label,
                plugin_id: module.plugin_id.clone(),
            });
        }
        Some(EventSession {
            workers,
            state: state.clone(),
        })
    }

    /// Queue one usage row. Never waits for a hook; a full queue drops the
    /// row and counts it on every middleware that wanted it.
    ///
    /// Every module has its own persistent worker, so its top-level state
    /// (counters, sliding windows) survives across rows.
    pub fn enqueue_on_usage(&self, row: JsonValue) -> bool {
        let snapshot = self.current();
        if !snapshot.has_usage {
            return true;
        }
        let text = row.to_string();
        let mut delivered = true;
        for module in snapshot
            .modules
            .iter()
            .filter(|module| module.hooks.on_usage)
        {
            let Some(usage_tx) = &module.usage_tx else {
                continue;
            };
            match usage_tx.try_send(text.clone()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    module.stats.record_usage_dropped();
                    delivered = false;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    module.stats.record_usage_dropped();
                    delivered = false;
                }
            }
        }
        delivered
    }
}

fn display_name(record: &InstalledPluginRecord) -> String {
    if record.display_name.trim().is_empty() {
        record.package_name.clone()
    } else {
        record.display_name.clone()
    }
}

/// The `<short plugin name>` prefix of a module's routing strategy IDs,
/// aligned with Magpie's `internal/middleware/points.go` routing().
fn plugin_strategy_prefix(record: &InstalledPluginRecord) -> String {
    let spec = record.spec.trim();
    let raw = if is_path_spec(spec) {
        let trimmed = spec.strip_prefix("file://").unwrap_or(spec);
        let mut base = trimmed
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(trimmed)
            .to_string();
        for ext in [".js", ".mjs", ".cjs", ".middleware", ".gateway"] {
            if let Some(stripped) = base.strip_suffix(ext) {
                base = stripped.to_string();
            }
        }
        base
    } else {
        let package = if record.package_name.trim().is_empty() {
            spec
        } else {
            record.package_name.trim()
        };
        short_package_name(package).to_string()
    };
    let sanitized = sanitize_strategy_prefix(&raw);
    if sanitized.is_empty() {
        "plugin".to_string()
    } else {
        sanitized
    }
}

/// Magpie's `plugin.IsPath`: a file:// URL, a relative marker or an absolute path.
fn is_path_spec(spec: &str) -> bool {
    if spec.starts_with("file://")
        || spec.starts_with('.')
        || spec.starts_with('/')
        || spec.starts_with('\\')
        || Path::new(spec).is_absolute()
    {
        return true;
    }
    let bytes = spec.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// Magpie's `plugin.ShortName`: the bare name without scope, one known
/// prefix and a `-auth` suffix.
fn short_package_name(package: &str) -> &str {
    let mut name = package.rsplit(['/', '\\']).next().unwrap_or(package);
    for prefix in ["middleware-", "opencode-", "tools-", "page-", "agent-"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            if !rest.is_empty() {
                name = rest;
                break;
            }
        }
    }
    name.strip_suffix("-auth").unwrap_or(name)
}

/// Replace every run of characters outside `[A-Za-z0-9._-]` with `-` and
/// trim leading and trailing `-`, as points.go does.
fn sanitize_strategy_prefix(input: &str) -> String {
    let mut out = String::new();
    let mut in_bad_run = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            in_bad_run = false;
        } else if !in_bad_run {
            out.push('-');
            in_bad_run = true;
        }
    }
    out.trim_matches('-').to_string()
}

/// What a rewrite is reported under: the plugin's display name, falling back
/// to its package spec when the display name is empty.
fn rewrite_label(module: &LoadedMiddleware) -> String {
    let name = module.name.trim();
    if name.is_empty() {
        module.spec.trim().to_string()
    } else {
        name.to_string()
    }
}

/// The stable identity a middleware's account refs are keyed by: its package
/// spec (a display name may change or repeat across plugins).
fn middleware_identity(module: &LoadedMiddleware) -> &str {
    let spec = module.spec.trim();
    if spec.is_empty() {
        module.name.trim()
    } else {
        spec
    }
}

/// Read `account-ref.key`, or create it with 32 random bytes the first time.
/// An existing file is never overwritten: every ref a middleware kept would
/// change if the key did.
fn load_or_create_ref_key(paths: &PluginPaths) -> Result<Vec<u8>, String> {
    let path = paths.account_ref_key_path();
    match std::fs::read(&path) {
        Ok(bytes) => decode_ref_key(&bytes, &path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => create_ref_key(&path),
        Err(error) => Err(format!("Failed to read {}: {error}", path.display())),
    }
}

fn decode_ref_key(bytes: &[u8], path: &Path) -> Result<Vec<u8>, String> {
    let text = String::from_utf8_lossy(bytes);
    let not_a_key = || format!("{} is not a key", path.display());
    let key = hex::decode(text.trim()).map_err(|_| not_a_key())?;
    if key.len() != 32 {
        return Err(not_a_key());
    }
    Ok(key)
}

/// Atomically create the key file. `create_new` is the atomic step: when two
/// processes race, exactly one writes and the loser reads the winner's key.
fn create_ref_key(path: &Path) -> Result<Vec<u8>, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }
    let mut key = vec![0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "Failed to make a random account ref key".to_string())?;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            file.write_all(format!("{}\n", hex::encode(&key)).as_bytes())
                .map_err(|error| format!("Failed to write {}: {error}", path.display()))?;
            file.sync_all()
                .map_err(|error| format!("Failed to sync {}: {error}", path.display()))?;
            Ok(key)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let bytes = std::fs::read(path)
                .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
            decode_ref_key(&bytes, path)
        }
        Err(error) => Err(format!("Failed to create {}: {error}", path.display())),
    }
}

fn entry_and_root(
    paths: &PluginPaths,
    record: &InstalledPluginRecord,
) -> Option<(PathBuf, PathBuf)> {
    let entry_name = record.middleware_entry.trim();
    if entry_name.is_empty() {
        return None;
    }
    let target = installer::plugin_target_path(paths, record);
    if target.is_file() {
        let entry = target.canonicalize().ok()?;
        let root = entry.parent()?.to_path_buf();
        return Some((entry, root));
    }
    let entry = target.join(entry_name);
    if !entry.is_file() {
        return None;
    }
    let entry = entry.canonicalize().ok()?;
    let root = target.canonicalize().ok()?;
    Some((entry, root))
}

// ---- context helpers -------------------------------------------------------

fn build_ctx(
    info: &JsonValue,
    options: &JsonValue,
    state: JsonValue,
    extra: JsonValue,
) -> JsonValue {
    let mut ctx = match info {
        JsonValue::Object(map) => JsonValue::Object(map.clone()),
        _ => json!({}),
    };
    let Some(object) = ctx.as_object_mut() else {
        return ctx;
    };
    object.insert("options".to_string(), options.clone());
    object.insert("state".to_string(), state);
    if let Some(extra) = extra.as_object() {
        for (key, value) in extra {
            object.insert(key.clone(), value.clone());
        }
    }
    ctx
}

#[derive(Clone, Debug)]
struct Reject {
    status: u16,
    message: String,
}

enum JsHookValue {
    Undefined,
    Null,
    /// An object result with both its parsed value and the raw JSON text
    /// (after unsafe-integer restoration) so large integer literals survive
    /// the round trip.
    Object {
        value: JsonValue,
        raw: String,
    },
}

struct JsHookOutput {
    value: JsHookValue,
    reject: Option<Reject>,
    /// `ctx.state` after the hook, when the hook replaced or mutated it.
    state: Option<JsonValue>,
    /// Headers the hook changed through `ctx.setHeader` / `ctx.deleteHeader`.
    headers: HeaderMutations,
}

/// Keep the top-level `stream` flag as it was. Returns the raw JSON text to
/// carry forward: the hook's restored text when the flag was untouched, or a
/// re-serialized body after rolling the tampered flag back.
fn restore_stream_field(
    module: &LoadedMiddleware,
    original: &Option<JsonValue>,
    next: &mut JsonValue,
    raw: String,
) -> String {
    let Some(object) = next.as_object_mut() else {
        return raw;
    };
    let current = object.get("stream").cloned();
    if current == *original {
        return raw;
    }
    match original {
        Some(original) => {
            object.insert("stream".to_string(), original.clone());
        }
        None => {
            object.remove("stream");
        }
    }
    module
        .stats
        .record_failure("changed the top-level stream flag; kept the request's original value");
    serde_json::to_string(next).unwrap_or(raw)
}

/// Run one hook on this middleware's persistent worker pool.
///
/// The worker owns the JS runtime, so it records the call duration and the
/// failure; this wrapper only forwards the payload.
async fn invoke(
    module: &Arc<LoadedMiddleware>,
    hook: Hook,
    input_json: &str,
    ctx_json: &JsonValue,
    limit: Duration,
) -> Result<JsHookOutput, HookFailure> {
    module
        .hook_pool
        .call(
            &module.worker_config,
            hook,
            input_json.to_string(),
            ctx_json.to_string(),
            limit,
        )
        .await
}

// ---- JavaScript execution --------------------------------------------------

struct PluginPathResolver {
    root: PathBuf,
}

impl PluginPathResolver {
    fn new(root: &Path) -> Self {
        Self {
            root: root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
        }
    }
}

impl Resolver for PluginPathResolver {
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
                "middleware may only import relative files inside its own plugin",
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
        // npm-installed plugins already live under a `node_modules` directory,
        // so only the part of the path inside the plugin root matters here.
        let Ok(relative) = canonical.strip_prefix(&self.root) else {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                "import escapes the plugin directory",
            ));
        };
        if relative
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

/// Serves module sources from the in-memory cache, falling back to the disk
/// only for a file the cache does not know yet (the first compile after a
/// reload, or a file added between the sweep and the compile).
struct ModuleLoader {
    sources: ModuleSources,
    /// When set, every file the loader actually serves is recorded so the
    /// runtime can watch it for changes and drop it from the hot path.
    record: Option<Arc<StdMutex<Vec<PathBuf>>>>,
}

impl Loader for ModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, rquickjs::module::Declared>> {
        let path = PathBuf::from(name);
        let source = match self.sources.get(&path) {
            Some(source) => source,
            None => {
                let source = std::fs::read_to_string(&path).map_err(|error| {
                    rquickjs::Error::new_loading_message(
                        name,
                        format!("cannot read module: {error}"),
                    )
                })?;
                self.sources.insert(path.clone(), source.clone());
                source
            }
        };
        if let Some(record) = &self.record {
            let mut recorded = record
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !recorded.contains(&path) {
                recorded.push(path);
            }
        }
        Module::declare(ctx.clone(), name, source)
    }
}

fn prepare_runtime(
    root: &Path,
    sources: ModuleSources,
    record: Option<Arc<StdMutex<Vec<PathBuf>>>>,
) -> Result<Runtime, String> {
    let runtime =
        Runtime::new().map_err(|error| format!("Failed to create JS runtime: {error}"))?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    runtime.set_max_stack_size(STACK_LIMIT);
    runtime.set_loader(
        PluginPathResolver::new(root),
        ModuleLoader { sources, record },
    );
    Ok(runtime)
}

/// Create a context and install the Web-platform globals Magpie's runtime
/// provides (`TextEncoder`, `TextDecoder`, `btoa`, `atob`,
/// `structuredClone`, `queueMicrotask`).
fn prepare_context(runtime: &Runtime) -> Result<Context, String> {
    let context =
        Context::full(runtime).map_err(|error| format!("Failed to create JS context: {error}"))?;
    context
        .with(|ctx| builtins::install(&ctx).map_err(|error| describe_js_error(&ctx, error)))
        .map_err(|error| format!("Failed to install middleware globals: {error}"))?;
    Ok(context)
}

/// A deadline the interrupt handler reads without touching the runtime.
///
/// `Runtime::set_interrupt_handler` locks the runtime's inner cell, and
/// `Context::with` holds that same lock for the whole closure, so the handler
/// is installed once before entering the context. Re-arming between the module
/// load and the hook only stores an atomic.
struct HookDeadline {
    started: Instant,
    deadline_millis: std::sync::atomic::AtomicU64,
    expired: AtomicBool,
}

impl HookDeadline {
    fn install(runtime: &Runtime) -> Arc<Self> {
        let deadline = Arc::new(Self {
            started: Instant::now(),
            deadline_millis: std::sync::atomic::AtomicU64::new(u64::MAX),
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
        let deadline = now
            .saturating_add(limit.as_millis() as u64)
            .saturating_add(1);
        self.deadline_millis.store(deadline, Ordering::SeqCst);
        self.expired.store(false, Ordering::SeqCst);
    }

    fn expired(&self) -> bool {
        self.expired.load(Ordering::SeqCst)
    }
}

fn load_module<'js>(
    ctx: &Ctx<'js>,
    entry: &Path,
    sources: &ModuleSources,
) -> Result<Module<'js, rquickjs::module::Evaluated>, String> {
    let source = match sources.get(entry) {
        Some(source) => source,
        None => {
            let source = std::fs::read_to_string(entry)
                .map_err(|error| format!("Failed to read '{}': {error}", entry.display()))?;
            sources.insert(entry.to_path_buf(), source.clone());
            source
        }
    };
    let (module, promise) =
        Module::declare(ctx.clone(), entry.to_string_lossy().to_string(), source)
            .map_err(|error| describe_js_error(ctx, error))?
            .eval()
            .map_err(|error| describe_js_error(ctx, error))?;
    promise
        .finish::<()>()
        .map_err(|error| describe_js_error(ctx, error))?;
    Ok(module)
}

/// The metadata a file change is detected from.
fn watched_file(path: &Path) -> WatchedFile {
    match std::fs::metadata(path) {
        Ok(metadata) => (path.to_path_buf(), metadata.modified().ok(), metadata.len()),
        Err(_) => (path.to_path_buf(), None, 0),
    }
}

fn discover_module(entry: &Path, root: &Path) -> Result<DiscoveredModule, String> {
    let sources = ModuleSources::default();
    let recorded = Arc::new(StdMutex::new(Vec::new()));
    let runtime = prepare_runtime(root, sources.clone(), Some(recorded.clone()))?;
    let deadline = HookDeadline::install(&runtime);
    deadline.arm(LOAD_LIMIT);
    let context = prepare_context(&runtime)?;
    let discover_throttle = Arc::new(ConsoleThrottle::new());
    let (hooks, strategies) = context.with(|ctx| -> Result<(HookSet, Vec<String>), String> {
        // A module may log while it initializes; without `console` that would
        // abort the probe with a `ReferenceError`.
        let _ = install_console(&ctx, "", None, &discover_throttle);
        let module = load_module(&ctx, entry, &sources)?;
        if deadline.expired() {
            return Err(format!(
                "Middleware module load exceeded {} ms",
                LOAD_LIMIT.as_millis()
            ));
        }
        let namespace = module
            .namespace()
            .map_err(|error| describe_js_error(&ctx, error))?;
        let mut hooks = HookSet {
            on_request: export_is_function(&ctx, &namespace, "onRequest")?,
            on_provider: export_is_function(&ctx, &namespace, "onProvider")?,
            on_account: export_is_function(&ctx, &namespace, "onAccount")?,
            on_event: export_is_function(&ctx, &namespace, "onEvent")?,
            on_response: export_is_function(&ctx, &namespace, "onResponse")?,
            on_usage: export_is_function(&ctx, &namespace, "onUsage")?,
            events: export_events(&ctx, &namespace)?,
        };
        // A package may put the hooks on `default` instead of the namespace.
        if !hooks.any() {
            if let Ok(default) = namespace.get::<_, Value>("default") {
                if let Some(object) = default.into_object() {
                    hooks = HookSet {
                        on_request: object_is_function(&ctx, &object, "onRequest")?,
                        on_provider: object_is_function(&ctx, &object, "onProvider")?,
                        on_account: object_is_function(&ctx, &object, "onAccount")?,
                        on_event: object_is_function(&ctx, &object, "onEvent")?,
                        on_response: object_is_function(&ctx, &object, "onResponse")?,
                        on_usage: object_is_function(&ctx, &object, "onUsage")?,
                        events: object_events(&ctx, &object)?,
                    };
                }
            }
        }
        let strategies = discover_strategies(&ctx, &namespace)?;
        if !hooks.any() && strategies.is_empty() {
            return Err(
                "Middleware exports none of onRequest, onProvider, onAccount, onEvent, onResponse, strategies and onUsage"
                    .to_string(),
            );
        }
        Ok((hooks, strategies))
    })?;

    // Watch the entry plus every relative import the resolver loaded. The
    // loader recorded canonical paths, the same ones the worker cache keys.
    let mut files = vec![entry.to_path_buf()];
    {
        let mut recorded = recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for path in recorded.drain(..) {
            if !files.contains(&path) {
                files.push(path);
            }
        }
    }
    let watched_files = files.iter().map(|path| watched_file(path)).collect();
    Ok(DiscoveredModule {
        hooks,
        strategies,
        sources,
        watched_files,
    })
}

fn export_is_function(ctx: &Ctx<'_>, namespace: &Object<'_>, name: &str) -> Result<bool, String> {
    object_is_function(ctx, namespace, name)
}

/// Discover and validate the strategies a module exports, from the named
/// `strategies` object or `default.strategies`. Names are sorted.
fn discover_strategies(ctx: &Ctx<'_>, namespace: &Object<'_>) -> Result<Vec<String>, String> {
    let value = match namespace.get::<_, Value>("strategies") {
        Ok(value) if !value.is_undefined() => Some(value),
        Ok(_) => {
            let default = namespace
                .get::<_, Value>("default")
                .map_err(|error| describe_js_error(ctx, error))?;
            match default.into_object() {
                Some(object) => match object.get::<_, Value>("strategies") {
                    Ok(value) if !value.is_undefined() => Some(value),
                    Ok(_) => None,
                    Err(error) => return Err(describe_js_error(ctx, error)),
                },
                None => None,
            }
        }
        Err(error) => return Err(describe_js_error(ctx, error)),
    };
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if !is_strategies_object(&value) {
        return Err("strategies isn't an object of strategies by name".to_string());
    }
    let object = value
        .into_object()
        .ok_or_else(|| "strategies isn't an object of strategies by name".to_string())?;
    let mut names = Vec::new();
    for key in object.keys::<String>() {
        let name = key.map_err(|error| describe_js_error(ctx, error))?;
        if !is_valid_strategy_name(&name) {
            return Err(format!(
                "strategy \"{name}\": a name is letters, digits, '.', '_' and '-'"
            ));
        }
        names.push(name);
    }
    names.sort();
    for name in &names {
        let member = object
            .get::<_, Value>(name.as_str())
            .map_err(|error| describe_js_error(ctx, error))?;
        if !strategy_member_is_callable(ctx, member)? {
            return Err(format!(
                "strategy \"{name}\" is neither a function nor an object with an order function"
            ));
        }
    }
    Ok(names)
}

fn is_valid_strategy_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

fn strategy_member_is_callable(ctx: &Ctx<'_>, member: Value<'_>) -> Result<bool, String> {
    if member.is_function() {
        return Ok(true);
    }
    if !member.is_object() || member.is_array() {
        return Ok(false);
    }
    let Some(object) = member.into_object() else {
        return Ok(false);
    };
    match object.get::<_, Value>("order") {
        Ok(order) => Ok(order.is_function()),
        Err(error) => Err(describe_js_error(ctx, error)),
    }
}

fn is_strategies_object(value: &Value<'_>) -> bool {
    value.is_object() && !value.is_array() && !value.is_function()
}

fn object_is_function(ctx: &Ctx<'_>, object: &Object<'_>, name: &str) -> Result<bool, String> {
    match object.get::<_, Value>(name) {
        Ok(value) => Ok(value.is_function()),
        Err(error) => Err(describe_js_error(ctx, error)),
    }
}

fn export_events(ctx: &Ctx<'_>, namespace: &Object<'_>) -> Result<Option<Vec<String>>, String> {
    match namespace.get::<_, Value>("events") {
        Ok(value) if !value.is_undefined() => Ok(read_events(&ctx, value)),
        _ => Ok(None),
    }
}

fn object_events(ctx: &Ctx<'_>, object: &Object<'_>) -> Result<Option<Vec<String>>, String> {
    match object.get::<_, Value>("events") {
        Ok(value) if !value.is_undefined() => Ok(read_events(ctx, value)),
        _ => Ok(None),
    }
}

fn read_events(_ctx: &Ctx<'_>, value: Value<'_>) -> Option<Vec<String>> {
    let array = value.into_array()?;
    let mut events = Vec::new();
    for item in array.iter::<Value>() {
        if let Ok(value) = item {
            if let Some(text) = value.as_string() {
                events.push(text.to_string().unwrap_or_default());
            }
        }
    }
    Some(events)
}

fn hook_function<'js>(namespace: &Object<'js>, hook: &str) -> Result<Function<'js>, String> {
    if let Ok(value) = namespace.get::<_, Value>(hook) {
        if let Some(function) = value.into_function() {
            return Ok(function);
        }
    }
    if let Ok(default) = namespace.get::<_, Value>("default") {
        if let Some(object) = default.into_object() {
            if let Ok(value) = object.get::<_, Value>(hook) {
                if let Some(function) = value.into_function() {
                    return Ok(function);
                }
            }
        }
    }
    Err(format!("The middleware exports no {hook} function"))
}

/// How many console lines one hook invocation may write. Matches Magpie's
/// per-middleware budget of 60 lines a minute; the shared throttle below
/// enforces the per-minute cap across invocations.
const CONSOLE_LINE_LIMIT: usize = 60;
const CONSOLE_LINE_CHARS: usize = 2_000;

/// Give the module a `console` object. Magpie middleware use it freely, and
/// without it a single `console.log` would throw `ReferenceError` and make an
/// otherwise healthy hook fail open. Lines are rate limited (60 per minute per
/// middleware), truncated to 2000 characters and redacted before they reach
/// the application log and the runtime log pane.
fn install_console(
    ctx: &Ctx<'_>,
    label: &str,
    log_sink: Option<&MiddlewareLogSink>,
    throttle: &Arc<ConsoleThrottle>,
) -> Option<Rc<RefCell<usize>>> {
    let budget = Rc::new(RefCell::new(0usize));
    let sink = budget.clone();
    let label = label.to_string();
    let log_sink = log_sink.cloned();
    let throttle = throttle.clone();
    let Ok(emit) = Function::new(ctx.clone(), move |level: String, message: String| {
        let mut used = sink.borrow_mut();
        if *used >= CONSOLE_LINE_LIMIT {
            return;
        }
        *used += 1;
        if !throttle.allow() {
            return;
        }
        let level = level.trim().to_string();
        let mut line: String = message.chars().take(CONSOLE_LINE_CHARS).collect();
        if message.chars().count() > CONSOLE_LINE_CHARS {
            line.push('…');
        }
        let line = super::bun_host::redact_secrets(&line);
        log::debug!("plugin middleware {label} console.{level}: {line}");
        if let Some(log_sink) = &log_sink {
            log_sink(
                &format!("middleware:{label}"),
                level.as_str(),
                line.as_str(),
            );
        }
    }) else {
        return None;
    };
    let Ok(console) = Object::new(ctx.clone()) else {
        return None;
    };
    if console.set("__emit", emit).is_err() {
        return None;
    }
    if ctx.globals().set("console", console).is_err() {
        return None;
    }
    let _ = ctx.eval::<(), _>(
        r#"
        (() => {
          const emit = globalThis.console.__emit;
          const text = (value) => {
            try {
              if (typeof value === "string") return value;
              if (value instanceof Error) return value.stack || value.message || String(value);
              if (typeof value === "object" && value !== null) return JSON.stringify(value);
              return String(value);
            } catch {
              return String(value);
            }
          };
          const make = (level) => (...args) => emit(level, args.map(text).join(" "));
          globalThis.console = {
            log: make("log"), info: make("info"), warn: make("warn"),
            error: make("error"), debug: make("debug"),
          };
        })();
        "#,
    );
    Some(budget)
}

/// Reset the per-invocation console budget on a long-lived worker runtime.
fn reset_console_budget(budget: &Option<Rc<RefCell<usize>>>) {
    if let Some(budget) = budget {
        *budget.borrow_mut() = 0;
    }
}

/// Bind `ctx.setHeader` and `ctx.deleteHeader` to one hook call.
///
/// The slots are per call — never shared with another request — so two
/// concurrent hooks can neither see nor overwrite each other's headers. A
/// restricted or malformed call counts as a failure and is ignored.
fn install_header_functions<'js>(
    ctx: &Ctx<'js>,
    ctx_object: &Object<'js>,
    slot: &Rc<RefCell<HeaderMutations>>,
    config: &WorkerConfig,
) -> Result<(), String> {
    let set_slot = slot.clone();
    let set_stats = config.stats.clone();
    let set = Function::new(
        ctx.clone(),
        move |name: Opt<String>, value: Opt<String>| {
            let name = name.0.unwrap_or_default().trim().to_ascii_lowercase();
            if !is_legal_header_name(&name) || is_restricted_middleware_header(&name) {
                set_stats.record_failure(&format!(
                    "ctx.setHeader refused the header name '{}'",
                    name
                ));
                return;
            }
            let value = value.0.unwrap_or_default();
            if !is_legal_header_value(&value) {
                set_stats.record_failure(&format!(
                    "ctx.setHeader refused the value for '{name}'"
                ));
                return;
            }
            let mut mutations = set_slot.borrow_mut();
            mutations.delete.retain(|deleted| deleted != &name);
            mutations.set.insert(name, value);
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;
    ctx_object
        .set("setHeader", set)
        .map_err(|error| describe_js_error(ctx, error))?;

    let delete_slot = slot.clone();
    let delete_stats = config.stats.clone();
    let delete = Function::new(ctx.clone(), move |name: Opt<String>| {
        let name = name.0.unwrap_or_default().trim().to_ascii_lowercase();
        if !is_legal_header_name(&name) || is_restricted_middleware_header(&name) {
            delete_stats.record_failure(&format!(
                "ctx.deleteHeader refused the header name '{}'",
                name
            ));
            return;
        }
        let mut mutations = delete_slot.borrow_mut();
        mutations.set.remove(&name);
        if !mutations.delete.contains(&name) {
            mutations.delete.push(name);
        }
    })
    .map_err(|error| describe_js_error(ctx, error))?;
    ctx_object
        .set("deleteHeader", delete)
        .map_err(|error| describe_js_error(ctx, error))?;
    Ok(())
}

/// Drain pending microtasks queued by `queueMicrotask` / promise reactions.
fn drain_pending_jobs(ctx: &Ctx<'_>, deadline: &HookDeadline) {
    while !deadline.expired() && ctx.execute_pending_job() {}
}

/// Settle a hook's return value: a promise is driven to completion and any
/// microtasks it queued run before the result is read back.
fn settle_hook_result<'js>(
    ctx: &Ctx<'js>,
    deadline: &HookDeadline,
    result: Value<'js>,
) -> Result<Value<'js>, String> {
    let settled = if result.is_promise() {
        result
            .into_promise()
            .ok_or_else(|| "Middleware returned an unreadable promise".to_string())?
            .finish::<Value>()
            .map_err(|error| describe_js_error(ctx, error))?
    } else {
        result
    };
    drain_pending_jobs(ctx, deadline);
    if deadline.expired() {
        return Err("Middleware hook exceeded its time limit".to_string());
    }
    Ok(settled)
}

/// Call one request-shaped hook inside an already-prepared context.
fn call_hook_in_context<'js>(
    ctx: &Ctx<'js>,
    namespace: &Object<'js>,
    config: &WorkerConfig,
    hook: Hook,
    input_json: &str,
    ctx_json: &str,
    deadline: &HookDeadline,
) -> Result<JsHookOutput, String> {
    let function = hook_function(namespace, hook.name())?;
    let unsafe_ints = bigint::scan_unsafe_ints(input_json.as_bytes()).unwrap_or_default();
    let input: Value = ctx
        .json_parse(input_json)
        .map_err(|error| describe_js_error(ctx, error))?;
    let ctx_value: Value = ctx
        .json_parse(ctx_json)
        .map_err(|error| describe_js_error(ctx, error))?;
    let ctx_object = ctx_value
        .into_object()
        .ok_or_else(|| "Middleware ctx is not a JSON object".to_string())?;

    let reject_slot: Rc<RefCell<Option<Reject>>> = Rc::new(RefCell::new(None));
    let slots = reject_slot.clone();
    let reject = Function::new(
        ctx.clone(),
        move |status: Opt<u16>, message: Opt<String>| {
            let status = status
                .0
                .filter(|status| (400..=599).contains(status))
                .unwrap_or(403);
            let message = message
                .0
                .filter(|message| !message.trim().is_empty())
                .unwrap_or_else(|| "turned away by a gateway middleware".to_string());
            let mut slot = slots.borrow_mut();
            if slot.is_none() {
                *slot = Some(Reject { status, message });
            }
        },
    )
    .map_err(|error| describe_js_error(ctx, error))?;
    ctx_object
        .set("reject", reject)
        .map_err(|error| describe_js_error(ctx, error))?;

    let headers: Rc<RefCell<HeaderMutations>> = Rc::new(RefCell::new(HeaderMutations::default()));
    // Header edits are only meaningful on the two hooks the gateway applies
    // them for; other hooks leave the object without the helpers.
    if matches!(hook, Hook::OnRequest | Hook::OnProvider) {
        install_header_functions(ctx, &ctx_object, &headers, config)?;
    }

    let result: Value = function
        .call((input, ctx_object.clone()))
        .map_err(|error| describe_js_error(ctx, error))?;
    let result = settle_hook_result(ctx, deadline, result)?;
    let reject = reject_slot.borrow().clone();
    let state = read_ctx_state(ctx, &ctx_object);
    let headers = headers.borrow().clone();
    finish_hook_result(ctx, result, reject, state, headers, &unsafe_ints)
}

/// Keep one request-path runtime alive for one middleware.
///
/// The module is compiled once and reused for every job, so top-level module
/// state survives across requests. A hook that times out can leave QuickJS
/// mid-exception, so the worker rebuilds the runtime and keeps serving.
fn run_hook_worker(config: Arc<WorkerConfig>, mut jobs: mpsc::Receiver<HookJob>) {
    loop {
        let runtime = match prepare_runtime(&config.root, config.sources.clone(), None) {
            Ok(runtime) => runtime,
            Err(error) => {
                log::warn!("middleware '{}' worker cannot start: {error}", config.name);
                config.stats.record_failure(&error);
                return;
            }
        };
        let deadline = HookDeadline::install(&runtime);
        deadline.arm(LOAD_LIMIT);
        let context = match prepare_context(&runtime) {
            Ok(context) => context,
            Err(message) => {
                log::warn!(
                    "middleware '{}' worker cannot start: {message}",
                    config.name
                );
                config.stats.record_failure(&message);
                return;
            }
        };

        let mut restart = false;
        let outcome = context.with(|ctx| -> Result<(), String> {
            let console_budget = install_console(
                &ctx,
                &config.name,
                config.log_sink.as_ref(),
                &config.console_throttle,
            );
            let loaded = load_module(&ctx, &config.entry, &config.sources)?;
            if deadline.expired() {
                return Err(format!(
                    "Middleware module load exceeded {} ms",
                    LOAD_LIMIT.as_millis()
                ));
            }
            let namespace = loaded
                .namespace()
                .map_err(|error| describe_js_error(&ctx, error))?;

            loop {
                let Some(job) = jobs.blocking_recv() else {
                    return Ok(());
                };
                reset_console_budget(&console_budget);
                deadline.arm(job.limit);
                let started = Instant::now();
                let result = call_hook_in_context(
                    &ctx, &namespace, &config, job.hook, &job.input, &job.ctx, &deadline,
                );
                let micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                config.stats.record_call(micros);
                if let Err(error) = &result {
                    config.stats.record_failure(error);
                }
                let expired = deadline.expired();
                let result = result.map_err(|message| HookFailure {
                    timed_out: expired
                        || message.contains("exceeded its time limit")
                        || message.contains("interrupted"),
                    message,
                });
                let _ = job.respond.send(result);
                if expired {
                    restart = true;
                    return Ok(());
                }
            }
        });

        match outcome {
            Ok(()) if restart => continue,
            Ok(()) => return,
            Err(error) => {
                log::warn!("middleware '{}' worker stopped: {error}", config.name);
                config.stats.record_failure(&error);
                return;
            }
        }
    }
}

/// Run every `onUsage` row of one middleware on its own persistent runtime.
///
/// This is where sliding-window counters and cumulative totals live, so the
/// runtime (and the module's top-level state) is created once and only rebuilt
/// when a timeout leaves it unusable.
fn run_usage_worker(config: Arc<WorkerConfig>, mut rows: mpsc::Receiver<String>) {
    loop {
        let runtime = match prepare_runtime(&config.root, config.sources.clone(), None) {
            Ok(runtime) => runtime,
            Err(error) => {
                log::warn!("onUsage worker for '{}' cannot start: {error}", config.name);
                config.stats.record_failure(&error);
                return;
            }
        };
        let deadline = HookDeadline::install(&runtime);
        deadline.arm(LOAD_LIMIT);
        let context = match prepare_context(&runtime) {
            Ok(context) => context,
            Err(message) => {
                config.stats.record_failure(&message);
                return;
            }
        };

        let mut restart = false;
        let outcome = context.with(|ctx| -> Result<(), String> {
            let console_budget = install_console(
                &ctx,
                &config.name,
                config.log_sink.as_ref(),
                &config.console_throttle,
            );
            let loaded = load_module(&ctx, &config.entry, &config.sources)?;
            if deadline.expired() {
                return Err(format!(
                    "Middleware module load exceeded {} ms",
                    LOAD_LIMIT.as_millis()
                ));
            }
            let namespace = loaded
                .namespace()
                .map_err(|error| describe_js_error(&ctx, error))?;
            let function = hook_function(&namespace, Hook::OnUsage.name())?;
            let options = config.options.to_string();

            loop {
                let Some(row) = rows.blocking_recv() else {
                    return Ok(());
                };
                reset_console_budget(&console_budget);
                deadline.arm(USAGE_LIMIT);
                let started = Instant::now();
                let result = call_usage_hook(&ctx, &function, &options, &row, &deadline);
                let micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                config.stats.record_call(micros);
                match &result {
                    Ok(()) => config.stats.record_usage_row(),
                    Err(error) => config.stats.record_failure(error),
                }
                let expired = deadline.expired();
                if expired {
                    restart = true;
                    return Ok(());
                }
            }
        });

        match outcome {
            Ok(()) if restart => continue,
            Ok(()) => return,
            Err(error) => {
                config.stats.record_failure(&error);
                return;
            }
        }
    }
}

fn call_usage_hook<'js>(
    ctx: &Ctx<'js>,
    function: &Function<'js>,
    options_json: &str,
    row_json: &str,
    deadline: &HookDeadline,
) -> Result<(), String> {
    let input: Value = ctx
        .json_parse(row_json)
        .map_err(|error| describe_js_error(ctx, error))?;
    let options: Value = ctx
        .json_parse(options_json)
        .map_err(|error| describe_js_error(ctx, error))?;
    let result: Value = function
        .call((input, options))
        .map_err(|error| describe_js_error(ctx, error))?;
    let _ = settle_hook_result(ctx, deadline, result)?;
    Ok(())
}

/// Run one module's routing strategies on a persistent runtime of its own, one
/// call at a time. A strategy that runs out of time can leave QuickJS
/// mid-exception, so the runtime is rebuilt afterwards and keeps serving.
fn run_strategy_worker(
    config: Arc<WorkerConfig>,
    jobs: std::sync::mpsc::Receiver<StrategyJob>,
) {
    loop {
        let runtime = match prepare_runtime(&config.root, config.sources.clone(), None) {
            Ok(runtime) => runtime,
            Err(error) => {
                log::warn!(
                    "middleware '{}' strategy worker cannot start: {error}",
                    config.name
                );
                return;
            }
        };
        let deadline = HookDeadline::install(&runtime);
        deadline.arm(LOAD_LIMIT);
        let context = match prepare_context(&runtime) {
            Ok(context) => context,
            Err(message) => {
                log::warn!(
                    "middleware '{}' strategy worker cannot start: {message}",
                    config.name
                );
                return;
            }
        };

        let mut restart = false;
        let outcome = context.with(|ctx| -> Result<(), String> {
            let console_budget = install_console(
                &ctx,
                &config.name,
                config.log_sink.as_ref(),
                &config.console_throttle,
            );
            let loaded = load_module(&ctx, &config.entry, &config.sources)?;
            if deadline.expired() {
                return Err(format!(
                    "Middleware module load exceeded {} ms",
                    LOAD_LIMIT.as_millis()
                ));
            }
            let namespace = loaded
                .namespace()
                .map_err(|error| describe_js_error(&ctx, error))?;

            loop {
                let Some(job) = jobs.recv().ok() else {
                    return Ok(());
                };
                reset_console_budget(&console_budget);
                deadline.arm(job.limit);
                let result = call_strategy_in_context(&ctx, &namespace, &job, &deadline);
                let expired = deadline.expired();
                let _ = job.respond.send(result);
                if expired {
                    restart = true;
                    return Ok(());
                }
            }
        });

        match outcome {
            Ok(()) if restart => continue,
            Ok(()) => return,
            Err(error) => {
                log::warn!(
                    "middleware '{}' strategy worker stopped: {error}",
                    config.name
                );
                return;
            }
        }
    }
}

fn call_strategy_in_context<'js>(
    ctx: &Ctx<'js>,
    namespace: &Object<'js>,
    job: &StrategyJob,
    deadline: &HookDeadline,
) -> Result<String, String> {
    let function = strategy_function(ctx, namespace, &job.strategy)?;
    let pool: Value = ctx
        .json_parse(job.pool_json.as_str())
        .map_err(|error| describe_js_error(ctx, error))?;
    let seats: Value = ctx
        .json_parse(job.seats_json.as_str())
        .map_err(|error| describe_js_error(ctx, error))?;
    let options: Value = ctx
        .json_parse(job.options_json.as_str())
        .map_err(|error| describe_js_error(ctx, error))?;
    let result: Value = function
        .call((pool, seats, options))
        .map_err(|error| describe_js_error(ctx, error))?;
    let result = settle_hook_result(ctx, deadline, result)?;
    if result.is_undefined() {
        return Err(format!(
            "strategy '{}' returned undefined, not an order of its seats",
            job.strategy
        ));
    }
    let json = ctx
        .json_stringify(result)
        .map_err(|error| describe_js_error(ctx, error))?
        .ok_or_else(|| format!("strategy '{}' returned no JSON", job.strategy))?;
    json.to_string()
        .map_err(|error| format!("Failed to read strategy result: {error}"))
}

fn strategy_function<'js>(
    ctx: &Ctx<'js>,
    namespace: &Object<'js>,
    strategy: &str,
) -> Result<Function<'js>, String> {
    let value = match namespace.get::<_, Value>("strategies") {
        Ok(value) if !value.is_undefined() => value,
        Ok(_) => {
            let default = namespace
                .get::<_, Value>("default")
                .map_err(|error| describe_js_error(ctx, error))?;
            let Some(default_object) = default.into_object() else {
                return Err(format!("strategy '{strategy}' is not exported"));
            };
            default_object
                .get::<_, Value>("strategies")
                .map_err(|error| describe_js_error(ctx, error))?
        }
        Err(error) => return Err(describe_js_error(ctx, error)),
    };
    if !is_strategies_object(&value) {
        return Err(format!("strategy '{strategy}' is not exported"));
    }
    let table = value
        .into_object()
        .ok_or_else(|| format!("strategy '{strategy}' is not exported"))?;
    let member = table
        .get::<_, Value>(strategy)
        .map_err(|error| describe_js_error(ctx, error))?;
    if member.is_function() {
        return member
            .into_function()
            .ok_or_else(|| format!("strategy '{strategy}' is not a function"));
    }
    if !member.is_object() || member.is_array() {
        return Err(format!("strategy '{strategy}' is not a function"));
    }
    let member_object = member
        .into_object()
        .ok_or_else(|| format!("strategy '{strategy}' is not a function"))?;
    let order = member_object
        .get::<_, Value>("order")
        .map_err(|error| describe_js_error(ctx, error))?;
    order
        .into_function()
        .ok_or_else(|| format!("strategy '{strategy}' has no order function"))
}

fn read_ctx_state<'js>(ctx: &Ctx<'js>, ctx_object: &Object<'js>) -> Option<JsonValue> {
    let value = ctx_object.get::<_, Value>("state").ok()?;
    if value.is_undefined() {
        return None;
    }
    let json = ctx.json_stringify(value).ok()??;
    let text = json.to_string().ok()?;
    serde_json::from_str(&text).ok()
}

fn finish_hook_result<'js>(
    ctx: &Ctx<'js>,
    result: Value<'js>,
    reject: Option<Reject>,
    state: Option<JsonValue>,
    headers: HeaderMutations,
    unsafe_ints: &[bigint::JsonNum],
) -> Result<JsHookOutput, String> {
    let value = if result.is_undefined() {
        JsHookValue::Undefined
    } else if result.is_null() {
        JsHookValue::Null
    } else if result.is_object() {
        let json = ctx
            .json_stringify(result)
            .map_err(|error| describe_js_error(ctx, error))?
            .ok_or_else(|| "Middleware returned a value that is not JSON".to_string())?;
        let text = json
            .to_string()
            .map_err(|error| format!("Middleware result is not readable: {error}"))?;
        let restored = if unsafe_ints.is_empty() {
            text
        } else {
            String::from_utf8_lossy(&bigint::restore_unsafe_ints(text.as_bytes(), unsafe_ints))
                .into_owned()
        };
        let value = serde_json::from_str(&restored)
            .map_err(|error| format!("Middleware returned a value that is not JSON: {error}"))?;
        JsHookValue::Object {
            value,
            raw: restored,
        }
    } else {
        return Err("Middleware returned neither an object, null nor undefined".to_string());
    };
    Ok(JsHookOutput {
        value,
        reject,
        state,
        headers,
    })
}

// ---- streaming event session ----------------------------------------------

/// Frames a session may queue before a callback has to wait for its answer.
const EVENT_SESSION_QUEUE: usize = 8;

struct EventJob {
    data: String,
    respond: tokio::sync::oneshot::Sender<Result<JsHookValue, HookFailure>>,
}

struct EventWorker {
    tx: mpsc::Sender<EventJob>,
    /// `None` = every event; `Some([])` = none.
    events: Option<Vec<String>>,
    /// Display name recorded when this worker rewrites or drops a frame.
    label: String,
    plugin_id: String,
}

impl EventWorker {
    fn wants(&self, event_name: &str) -> bool {
        match &self.events {
            None => true,
            Some(events) => events.iter().any(|event| event == event_name),
        }
    }

    async fn call(&self, data: String) -> Result<JsHookValue, HookFailure> {
        let (respond, response) = tokio::sync::oneshot::channel();
        self.tx
            .send(EventJob { data, respond })
            .await
            .map_err(|_| HookFailure {
                message: "The middleware event session has ended".to_string(),
                timed_out: false,
            })?;
        response.await.map_err(|_| HookFailure {
            message: "The middleware event session dropped the frame".to_string(),
            timed_out: false,
        })?
    }
}

/// One compiled `onEvent` runtime per middleware module, kept alive for the
/// whole SSE stream. Without this, a 1000-frame reply compiled every module
/// 1000 times; now it compiles once and re-arms the deadline per frame.
pub struct EventSession {
    workers: Vec<EventWorker>,
    /// Records every worker that replaced or dropped a frame; the same
    /// object the request's other hooks report their rewrites through.
    state: MiddlewareState,
}

impl EventSession {
    /// Run one frame through every middleware that wants its event. Failures
    /// are fail-open; a `null` result drops the frame. A worker that already
    /// timed out earlier in this request sits out the rest of the stream.
    pub async fn run_frame(&self, event_name: &str, data: &[u8]) -> EventOutcome {
        let Ok(mut current_text) = String::from_utf8(data.to_vec()) else {
            return EventOutcome::Keep;
        };
        let mut value: JsonValue = match serde_json::from_str::<JsonValue>(&current_text) {
            Ok(value) if value.is_object() => value,
            _ => return EventOutcome::Keep,
        };
        let mut changed = false;
        for worker in &self.workers {
            if !worker.wants(event_name) || self.state.is_sat_out(&worker.plugin_id) {
                continue;
            }
            match worker.call(current_text.clone()).await {
                Ok(JsHookValue::Undefined) => {}
                Ok(JsHookValue::Null) => {
                    self.state
                        .record_rewrite_label(MiddlewareRewriteStage::Response, &worker.label);
                    return EventOutcome::Drop;
                }
                Ok(JsHookValue::Object { value: next, raw }) => {
                    // Returning the frame object unchanged is not a rewrite.
                    if next != value {
                        self.state
                            .record_rewrite_label(MiddlewareRewriteStage::Response, &worker.label);
                        value = next;
                        current_text = raw;
                        changed = true;
                    }
                }
                Err(failure) => {
                    if failure.timed_out {
                        self.state.mark_sat_out(&worker.plugin_id);
                    }
                }
            }
        }
        if !changed {
            return EventOutcome::Keep;
        }
        EventOutcome::Replace(current_text.into_bytes())
    }
}

/// Keep one module's runtime, module and context alive for one stream.
///
/// The worker runs until the session is dropped (the receiver closes) or a
/// hook times out. A timeout can leave QuickJS mid-exception, so the worker
/// rebuilds the runtime and continues with the next frame.
fn run_event_session(
    module: Arc<LoadedMiddleware>,
    info_json: JsonValue,
    state: MiddlewareState,
    mut jobs: mpsc::Receiver<EventJob>,
    limit: Duration,
) {
    loop {
        let runtime = match prepare_runtime(&module.root, module.sources.clone(), None) {
            Ok(runtime) => runtime,
            Err(error) => {
                fail_event_jobs(&mut jobs, &module, error);
                return;
            }
        };
        let deadline = HookDeadline::install(&runtime);
        deadline.arm(LOAD_LIMIT);
        let context = match prepare_context(&runtime) {
            Ok(context) => context,
            Err(error) => {
                fail_event_jobs(&mut jobs, &module, error);
                return;
            }
        };

        let mut restart = false;
        let setup = context.with(|ctx| -> Result<(), String> {
            let console_budget = install_console(
                &ctx,
                &module.name,
                module.log_sink.as_ref(),
                &module.console_throttle,
            );
            let loaded = load_module(&ctx, &module.entry, &module.sources)?;
            if deadline.expired() {
                return Err(format!(
                    "Middleware module load exceeded {} ms",
                    LOAD_LIMIT.as_millis()
                ));
            }
            let namespace = loaded
                .namespace()
                .map_err(|error| describe_js_error(&ctx, error))?;
            let function = hook_function(&namespace, "onEvent")?;
            loop {
                let Some(job) = jobs.blocking_recv() else {
                    return Ok(());
                };
                reset_console_budget(&console_budget);
                deadline.arm(limit);
                let result = if state.is_sat_out(&module.plugin_id) {
                    Ok(JsHookValue::Undefined)
                } else {
                    call_event_frame(
                        &ctx, &function, &module, &info_json, &state, job.data, &deadline,
                    )
                };
                let expired = deadline.expired();
                let result = result.map_err(|message| HookFailure {
                    timed_out: expired
                        || message.contains("exceeded its time limit")
                        || message.contains("interrupted"),
                    message,
                });
                if let Err(failure) = &result {
                    module.stats.record_failure(&failure.message);
                    if failure.timed_out {
                        state.mark_sat_out(&module.plugin_id);
                    }
                }
                let _ = job.respond.send(result);
                if expired {
                    restart = true;
                    return Ok(());
                }
            }
        });
        match setup {
            Ok(()) if restart => continue,
            Ok(()) => return,
            Err(error) => {
                fail_event_jobs(&mut jobs, &module, error);
                return;
            }
        }
    }
}

fn fail_event_jobs(jobs: &mut mpsc::Receiver<EventJob>, module: &LoadedMiddleware, error: String) {
    module.stats.record_failure(&error);
    while let Some(job) = jobs.blocking_recv() {
        let _ = job.respond.send(Err(HookFailure {
            message: error.clone(),
            timed_out: false,
        }));
    }
}

fn call_event_frame<'js>(
    ctx: &Ctx<'js>,
    function: &Function<'js>,
    module: &LoadedMiddleware,
    info_json: &JsonValue,
    state: &MiddlewareState,
    data: String,
    deadline: &HookDeadline,
) -> Result<JsHookValue, String> {
    let unsafe_ints = bigint::scan_unsafe_ints(data.as_bytes()).unwrap_or_default();
    let input: Value = ctx
        .json_parse(data.as_str())
        .map_err(|error| describe_js_error(ctx, error))?;
    let ctx_json = state.ctx_json(info_json, module, json!({})).to_string();
    let ctx_value: Value = ctx
        .json_parse(ctx_json)
        .map_err(|error| describe_js_error(ctx, error))?;
    let ctx_object = ctx_value
        .into_object()
        .ok_or_else(|| "Middleware ctx is not a JSON object".to_string())?;

    let started = Instant::now();
    let result: Value = function
        .call((input, ctx_object.clone()))
        .map_err(|error| describe_js_error(ctx, error))?;
    let result = settle_hook_result(ctx, deadline, result)?;
    module
        .stats
        .record_call(started.elapsed().as_micros().min(u64::MAX as u128) as u64);

    if let Some(next_state) = read_ctx_state(ctx, &ctx_object) {
        state.set_plugin_state(&module.plugin_id, next_state);
    }
    finish_hook_result(
        ctx,
        result,
        None,
        None,
        HeaderMutations::default(),
        &unsafe_ints,
    )
    .map(|output| output.value)
}

fn describe_js_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    if ctx.has_exception() {
        let caught = ctx.catch();
        let text = if let Some(text) = caught.as_string() {
            text.to_string().unwrap_or_default()
        } else if let Some(exception) = caught.as_exception() {
            exception
                .message()
                .unwrap_or_else(|| "JavaScript exception".to_string())
        } else {
            "JavaScript exception".to_string()
        };
        format!("JavaScript error: {text}")
    } else {
        format!("JavaScript error: {error}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::types::InstalledPluginRecord;
    use serde_json::json;

    fn write_plugin(root: &Path, name: &str, source: &str) -> PathBuf {
        let directory = root.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("package.json"),
            json!({
                "name": name,
                "magpie": { "middleware": "index.middleware.js" },
            })
            .to_string(),
        )
        .unwrap();
        let entry = directory.join("index.middleware.js");
        std::fs::write(&entry, source).unwrap();
        entry
    }

    fn install_record(db: &SqliteDbState, entry: &Path, options: JsonValue) {
        let record = InstalledPluginRecord {
            id: "demo".to_string(),
            spec: "demo".to_string(),
            package_name: "demo".to_string(),
            display_name: "Demo".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Middleware,
            enabled: true,
            source_type: "local".to_string(),
            local_path: entry.parent().unwrap().to_string_lossy().to_string(),
            middleware_entry: entry.file_name().unwrap().to_string_lossy().to_string(),
            options,
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(db, &record).unwrap();
    }

    fn install_record_as(
        db: &SqliteDbState,
        entry: &Path,
        options: JsonValue,
        id: &str,
        package_name: &str,
        spec: &str,
    ) {
        let record = InstalledPluginRecord {
            id: id.to_string(),
            spec: spec.to_string(),
            package_name: package_name.to_string(),
            display_name: package_name.to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Middleware,
            enabled: true,
            source_type: "local".to_string(),
            local_path: entry.parent().unwrap().to_string_lossy().to_string(),
            middleware_entry: entry.file_name().unwrap().to_string_lossy().to_string(),
            options,
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(db, &record).unwrap();
    }

    fn seat_fixture() -> Vec<StrategySeat> {
        vec![
            StrategySeat {
                key: "a".to_string(),
                weight: 1,
                ..Default::default()
            },
            StrategySeat {
                key: "b".to_string(),
                weight: 7,
                ..Default::default()
            },
            StrategySeat {
                key: "c".to_string(),
                weight: 3,
                ..Default::default()
            },
        ]
    }

    fn runtime_with(root: &Path, entry: &Path, source: &str) -> (SqliteDbState, MiddlewareRuntime) {
        std::fs::create_dir_all(root).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        std::fs::write(entry, source).unwrap();
        install_record(&db, entry, json!({}));
        let paths = PluginPaths::new(root);
        paths.ensure_dirs().unwrap();
        let runtime = MiddlewareRuntime::new(db.clone(), paths);
        (db, runtime)
    }

    fn runtime_with_limits(
        root: &Path,
        entry: &Path,
        source: &str,
        limits: HookLimits,
    ) -> Arc<MiddlewareRuntime> {
        std::fs::create_dir_all(root).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        std::fs::write(entry, source).unwrap();
        install_record(&db, entry, json!({}));
        let paths = PluginPaths::new(root);
        paths.ensure_dirs().unwrap();
        MiddlewareRuntime::new_shared_with_limits(db, paths, None, limits)
    }

    fn info() -> RequestInfo {
        RequestInfo {
            protocol: "anthropic".to_string(),
            model: "claude".to_string(),
            stream: true,
            path: "/v1/messages".to_string(),
            agent: "claude".to_string(),
            caller: None,
            source_protocol: String::new(),
            headers: BTreeMap::new(),
        }
    }

    fn test_module(entry: PathBuf) -> LoadedMiddleware {
        let root = entry
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let stats = Arc::new(MiddlewareStats::default());
        let sources = ModuleSources::default();
        let console_throttle = Arc::new(ConsoleThrottle::new());
        let worker_config = Arc::new(WorkerConfig {
            name: "p".to_string(),
            entry: entry.clone(),
            root: root.clone(),
            options: json!({}),
            stats: stats.clone(),
            sources: sources.clone(),
            console_throttle: console_throttle.clone(),
            log_sink: None,
        });
        LoadedMiddleware {
            plugin_id: "p".to_string(),
            spec: "p".to_string(),
            name: "p".to_string(),
            strategy_prefix: "p".to_string(),
            strategies: Vec::new(),
            entry,
            root,
            options: json!({}),
            hooks: HookSet::default(),
            stats,
            sources,
            watched_files: Vec::new(),
            hook_pool: HookPool::new(),
            usage_tx: None,
            strategy_tx: None,
            console_throttle,
            log_sink: None,
            worker_config,
        }
    }

    #[tokio::test]
    async fn on_request_rewrites_the_body() {
        let root = tempfile::tempdir().unwrap();
        let entry = write_plugin(
            root.path(),
            "rewrite",
            r#"export function onRequest(body, ctx) { body.model = "rewritten"; return body }"#,
        );
        let (_db, runtime) = runtime_with(
            root.path().join("data").as_path(),
            &entry,
            r#"export function onRequest(body, ctx) { body.model = "rewritten"; return body }"#,
        );
        runtime.reload().await;
        assert!(runtime.has_active_middlewares());
        let outcome = runtime
            .run_on_request(
                br#"{"model":"original","stream":true}"#,
                &info(),
                &MiddlewareState::new(),
            )
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["model"], "rewritten");
                assert_eq!(value["stream"], true);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[tokio::test]
    async fn ctx_reject_turns_the_request_away() {
        let root = tempfile::tempdir().unwrap();
        let entry = write_plugin(
            root.path(),
            "guard",
            r#"export function onRequest(body, ctx) { ctx.reject(451, "blocked"); return undefined }"#,
        );
        let (_db, runtime) = runtime_with(
            root.path().join("data").as_path(),
            &entry,
            r#"export function onRequest(body, ctx) { ctx.reject(451, "blocked"); return undefined }"#,
        );
        runtime.reload().await;
        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        assert_eq!(
            outcome,
            RequestOutcome::Reject {
                status: 451,
                message: "blocked".to_string()
            }
        );
    }

    #[tokio::test]
    async fn a_plugin_cannot_change_the_stream_flag() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"export function onRequest(body) { body.stream = false; body.model = "k"; return body }"#;
        let entry = write_plugin(root.path(), "stream-guard", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        let outcome = runtime
            .run_on_request(
                br#"{"model":"m","stream":true}"#,
                &info(),
                &MiddlewareState::new(),
            )
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["stream"], true);
                assert_eq!(value["model"], "k");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_infinite_loop_is_interrupted_and_fails_open() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"export function onRequest() { while (true) {} }"#;
        let entry = write_plugin(root.path(), "spin", source);
        let runtime = runtime_with_limits(
            root.path().join("data").as_path(),
            &entry,
            source,
            HookLimits {
                request: Duration::from_millis(50),
                response: Duration::from_millis(50),
                event: Duration::from_millis(50),
                strategy: Duration::from_millis(50),
            },
        );
        runtime.reload().await;
        let started = Instant::now();
        let outcome = runtime
            .run_on_request(
                br#"{"model":"m","stream":true}"#,
                &info(),
                &MiddlewareState::new(),
            )
            .await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            outcome,
            RequestOutcome::Continue(br#"{"model":"m","stream":true}"#.to_vec())
        );
        let states = runtime.states();
        assert_eq!(states[0].failures, 1);
        assert!(states[0].last_error.is_some());
    }

    #[tokio::test]
    async fn on_provider_replaces_only_the_try_body() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"export function onProvider(body, ctx) { body.vendor = ctx.provider.id; return body }"#;
        let entry = write_plugin(root.path(), "vendor", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        let target = ProviderTarget {
            id: "vendor-a".to_string(),
            name: "Vendor A".to_string(),
            account: String::new(),
            model: "m".to_string(),
            origin: Some("https://vendor-a.example".to_string()),
        };
        let body = runtime
            .run_on_provider(
                br#"{"model":"m"}"#,
                &info(),
                &target,
                &MiddlewareState::new(),
            )
            .await;
        let value: JsonValue = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["vendor"], "vendor-a");
    }

    #[tokio::test]
    async fn on_event_respects_the_whitelist_and_can_drop() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export const events = ["content_block_delta"]
            export function onEvent(data) {
                if (data.drop) return null
                data.touched = true
                return data
            }
        "#;
        let entry = write_plugin(root.path(), "events", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        assert_eq!(
            runtime
                .run_on_event(
                    "message_start",
                    br#"{"a":1}"#,
                    &info(),
                    &MiddlewareState::new()
                )
                .await,
            EventOutcome::Keep
        );
        match runtime
            .run_on_event(
                "content_block_delta",
                br#"{"a":1}"#,
                &info(),
                &MiddlewareState::new(),
            )
            .await
        {
            EventOutcome::Replace(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["touched"], true);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert_eq!(
            runtime
                .run_on_event(
                    "content_block_delta",
                    br#"{"drop":true}"#,
                    &info(),
                    &MiddlewareState::new()
                )
                .await,
            EventOutcome::Drop
        );
    }

    #[tokio::test]
    async fn on_event_only_records_a_rewrite_when_the_object_changes() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onEvent(data) {
                if (data.touch) data.touched = true
                return data
            }
        "#;
        let entry = write_plugin(root.path(), "unchanged-events", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        // Returning the object unchanged is not a rewrite.
        let unchanged_state = MiddlewareState::new();
        assert_eq!(
            runtime
                .run_on_event(
                    "content_block_delta",
                    br#"{"a":1}"#,
                    &info(),
                    &unchanged_state,
                )
                .await,
            EventOutcome::Keep
        );
        assert!(unchanged_state.response_rewrites().is_empty());

        // Changing a field still records exactly one response rewrite.
        let changed_state = MiddlewareState::new();
        assert!(matches!(
            runtime
                .run_on_event(
                    "content_block_delta",
                    br#"{"touch":true}"#,
                    &info(),
                    &changed_state,
                )
                .await,
            EventOutcome::Replace(_)
        ));
        assert_eq!(changed_state.response_rewrites().len(), 1);
    }

    #[tokio::test]
    async fn ctx_state_survives_between_hooks_of_one_request() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body, ctx) {
                ctx.state.n = (ctx.state.n || 0) + 1
                return body
            }
            export function onProvider(body, ctx) {
                body.seen = ctx.state.n
                ctx.state.n += 1
                return body
            }
            export function onResponse(body, ctx) {
                body.n = ctx.state.n
                return body
            }
        "#;
        let entry = write_plugin(root.path(), "stateful", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        let state = MiddlewareState::new();
        runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &state)
            .await;
        let target = ProviderTarget {
            id: "vendor".to_string(),
            ..ProviderTarget::default()
        };
        let body = runtime
            .run_on_provider(br#"{"model":"m"}"#, &info(), &target, &state)
            .await;
        let value: JsonValue = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["seen"], 1);

        let body = runtime
            .run_on_response(br#"{"ok":true}"#, &info(), 200, &state)
            .await;
        let value: JsonValue = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["n"], 2);

        // A different request starts from an empty state.
        let fresh = MiddlewareState::new();
        let body = runtime
            .run_on_response(br#"{}"#, &info(), 200, &fresh)
            .await;
        let value: JsonValue = serde_json::from_slice(&body).unwrap();
        assert!(value.get("n").is_none());
    }

    #[tokio::test]
    async fn a_middleware_that_changes_nothing_records_no_rewrites() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body) { return undefined }
            export function onProvider(body) { return undefined }
            export function onEvent(data) { return undefined }
            export function onResponse(body) { return undefined }
        "#;
        let entry = write_plugin(root.path(), "passive", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        let state = MiddlewareState::new();
        runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &state)
            .await;
        runtime
            .run_on_provider(
                br#"{"model":"m"}"#,
                &info(),
                &ProviderTarget::default(),
                &state,
            )
            .await;
        runtime
            .run_on_response(br#"{"ok":true}"#, &info(), 200, &state)
            .await;
        assert_eq!(
            runtime
                .run_on_event("message", br#"{"a":1}"#, &info(), &state)
                .await,
            EventOutcome::Keep
        );

        assert!(state.request_rewrites().is_empty());
        assert!(state.provider_rewrites().is_empty());
        assert!(state.response_rewrites().is_empty());
    }

    #[tokio::test]
    async fn each_stage_records_its_rewriting_middleware_once() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body) { body.stage = "request"; return body }
            export function onProvider(body) { body.stage = "provider"; return body }
            export function onEvent(data) {
                if (data.drop) return null
                data.stage = "event"
                return data
            }
            export function onResponse(body) { body.stage = "response"; return body }
        "#;
        let entry = write_plugin(root.path(), "writer", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        let expected = vec!["Demo".to_string()];

        let state = MiddlewareState::new();
        runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &state)
            .await;
        assert_eq!(state.request_rewrites(), expected);
        assert!(state.provider_rewrites().is_empty());

        runtime
            .run_on_provider(
                br#"{"model":"m"}"#,
                &info(),
                &ProviderTarget::default(),
                &state,
            )
            .await;
        assert_eq!(state.provider_rewrites(), expected);

        // onEvent (both replace and drop) belongs to the response stage, and
        // repeated frames must not append the same plugin twice.
        let session = runtime
            .open_event_session(&info(), &state)
            .await
            .expect("event session");
        for _ in 0..2 {
            assert!(matches!(
                session.run_frame("message", br#"{"a":1}"#).await,
                EventOutcome::Replace(_)
            ));
        }
        assert_eq!(
            session.run_frame("message", br#"{"drop":true}"#).await,
            EventOutcome::Drop
        );
        runtime
            .run_on_response(br#"{"ok":true}"#, &info(), 200, &state)
            .await;
        assert_eq!(state.response_rewrites(), expected);

        // `run_on_event` (no session) records the same stage as well.
        let direct = MiddlewareState::new();
        assert!(matches!(
            runtime
                .run_on_event("message", br#"{"a":1}"#, &info(), &direct)
                .await,
            EventOutcome::Replace(_)
        ));
        assert_eq!(direct.response_rewrites(), expected);
    }

    #[tokio::test]
    async fn console_output_does_not_break_a_hook() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body) {
                console.log("hello", "world")
                console.warn({ level: "warn" }, 2)
                console.error(new Error("boom"))
                return body
            }
        "#;
        let entry = write_plugin(root.path(), "chatty", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        assert!(matches!(outcome, RequestOutcome::Continue(_)));
        let states = runtime.states();
        assert_eq!(states[0].failures, 0);
        assert_eq!(states[0].calls, 1);
    }

    #[tokio::test]
    async fn console_budget_resets_for_each_request() {
        let root = tempfile::tempdir().unwrap();
        // 25 lines per call; the shared worker runtime must give the next call
        // a fresh budget, while the 60-lines-per-minute throttle caps the total.
        let source = r#"
            export function onRequest(body) {
                for (let index = 0; index < 25; index += 1) console.log("line", index)
                return body
            }
        "#;
        let entry = write_plugin(root.path(), "console-budget", source);
        std::fs::create_dir_all(root.path().join("data")).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        install_record(&db, &entry, json!({}));
        let paths = PluginPaths::new(root.path().join("data"));
        paths.ensure_dirs().unwrap();
        let logged = Arc::new(AtomicUsize::new(0));
        let counter = logged.clone();
        let sink: MiddlewareLogSink =
            Arc::new(move |_source, _level, _message| {
                counter.fetch_add(1, Ordering::Relaxed);
            });
        let runtime = MiddlewareRuntime::new_shared(db, paths, Some(sink));
        runtime.reload().await;
        for _ in 0..3 {
            runtime
                .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
                .await;
        }
        // Three calls of 25 lines each, under the 60-per-minute cap.
        assert_eq!(logged.load(Ordering::Relaxed), 60);
    }

    #[tokio::test]
    async fn an_event_session_reuses_the_runtime_and_state_per_frame() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onEvent(data, ctx) {
                ctx.state.n = (ctx.state.n || 0) + 1
                data.n = ctx.state.n
                return data
            }
            export function onResponse(body, ctx) {
                body.n = ctx.state.n
                return body
            }
        "#;
        let entry = write_plugin(root.path(), "stream-state", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        let state = MiddlewareState::new();
        let session = runtime
            .open_event_session(&info(), &state)
            .await
            .expect("event session");
        for expected in 1..=3 {
            match session.run_frame("message", br#"{"a":1}"#).await {
                EventOutcome::Replace(body) => {
                    let value: JsonValue = serde_json::from_slice(&body).unwrap();
                    assert_eq!(value["n"], expected);
                }
                other => panic!("unexpected outcome: {other:?}"),
            }
        }
        assert_eq!(runtime.states()[0].calls, 3);

        // onResponse sees what onEvent kept, through the same state.
        let body = runtime
            .run_on_response(br#"{}"#, &info(), 200, &state)
            .await;
        let value: JsonValue = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["n"], 3);
    }

    #[tokio::test]
    async fn on_usage_is_queued_and_counted() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"export function onUsage(row, options) { }"#;
        let entry = write_plugin(root.path(), "usage", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        assert!(runtime.enqueue_on_usage(json!({ "model": "m", "tokens": 3 })));

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let states = runtime.states();
            if states[0].usage_rows == 1 {
                break;
            }
            assert!(Instant::now() < deadline, "onUsage never ran");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// `reload()` must not keep the replaced middleware alive: its worker
    /// threads own only channel-free `WorkerConfig`s, so dropping the old
    /// snapshot closes both receivers and the threads (plus their QuickJS
    /// runtimes) exit instead of leaking on every reload.
    #[tokio::test]
    async fn reload_drops_old_workers_without_leaking() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body) { body.model = "rewritten"; return body }
            export function onUsage() {}
        "#;
        let entry = write_plugin(root.path(), "workers", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        let old_module = runtime
            .current_raw()
            .modules
            .first()
            .cloned()
            .expect("the middleware should be loaded");
        let module_weak = Arc::downgrade(&old_module);
        let config_weak = Arc::downgrade(&old_module.worker_config);

        // Start both persistent worker kinds before the swap.
        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        assert!(matches!(outcome, RequestOutcome::Continue(_)));
        assert!(runtime.enqueue_on_usage(json!({ "model": "m" })));
        let deadline = Instant::now() + Duration::from_secs(5);
        while old_module.stats.usage_rows() == 0 {
            assert!(Instant::now() < deadline, "the onUsage worker never started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        runtime.reload().await;
        drop(old_module);

        let deadline = Instant::now() + Duration::from_secs(5);
        while module_weak.upgrade().is_some() || config_weak.upgrade().is_some() {
            assert!(
                Instant::now() < deadline,
                "reload leaked the replaced middleware or one of its worker threads"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_plugin_without_hooks_is_reported_as_a_load_error() {
        let root = tempfile::tempdir().unwrap();
        let entry = write_plugin(root.path(), "empty", r#"export const nothing = 1"#);
        let (_db, runtime) = runtime_with(
            root.path().join("data").as_path(),
            &entry,
            r#"export const nothing = 1"#,
        );
        let states = runtime.reload().await;
        assert!(!runtime.has_active_middlewares());
        assert_eq!(states.len(), 1);
        assert!(states[0].load_error.is_some());
    }

    #[tokio::test]
    async fn relative_imports_inside_the_plugin_load() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("relative");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("package.json"),
            json!({
                "name": "relative",
                "magpie": { "middleware": "index.middleware.js" },
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            directory.join("shared.js"),
            "export const tag = 'from-shared'",
        )
        .unwrap();
        let entry = directory.join("index.middleware.js");
        std::fs::write(
            &entry,
            "import { tag } from './shared.js'; export function onRequest(body) { body.tag = tag; return body }",
        )
        .unwrap();

        let db = SqliteDbState::in_memory_for_test().unwrap();
        install_record(&db, &entry, json!({}));
        let paths = PluginPaths::new(root.path().join("data"));
        paths.ensure_dirs().unwrap();
        let runtime = MiddlewareRuntime::new(db, paths);
        runtime.reload().await;

        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["tag"], "from-shared");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[tokio::test]
    async fn imports_outside_the_plugin_are_refused() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            discover_module(Path::new("definitely-missing.middleware.js"), root.path()).is_err()
        );

        let entry = write_plugin(
            root.path(),
            "importer",
            r#"import "../../outside.js"; export function onRequest(body) { return body }"#,
        );
        let error = discover_module(&entry, &root.path().join("importer")).unwrap_err();
        assert!(
            error.contains("escapes") || error.contains("resolve") || error.contains("JavaScript"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn relative_imports_work_for_packages_installed_under_node_modules() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages").join("node_modules");
        let package = packages.join("demo-mw");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            json!({
                "name": "demo-mw",
                "magpie": { "middleware": "index.middleware.js" },
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            package.join("helper.js"),
            "export const tag = 'from-npm-helper'",
        )
        .unwrap();
        let entry = package.join("index.middleware.js");
        std::fs::write(
            &entry,
            "import { tag } from './helper.js'; export function onRequest(body) { body.tag = tag; return body }",
        )
        .unwrap();

        let db = SqliteDbState::in_memory_for_test().unwrap();
        install_record(&db, &entry, json!({}));
        let paths = PluginPaths::new(root.path().join("data"));
        paths.ensure_dirs().unwrap();
        let runtime = MiddlewareRuntime::new(db, paths);
        runtime.reload().await;
        assert!(runtime.has_active_middlewares());

        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["tag"], "from-npm-helper");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[test]
    fn imports_from_node_modules_inside_the_plugin_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages").join("node_modules");
        let entry = write_plugin(
            &packages,
            "demo-mw",
            "import './node_modules/dep/index.js'; export function onRequest(body) { return body }",
        );
        let package = entry.parent().unwrap();
        let dependency = package.join("node_modules").join("dep");
        std::fs::create_dir_all(&dependency).unwrap();
        std::fs::write(dependency.join("index.js"), "export const value = 1").unwrap();

        let error = discover_module(&entry, package).unwrap_err();
        assert!(
            error.contains("importing from node_modules is not supported"),
            "{error}"
        );
    }

    #[test]
    fn imports_escaping_a_npm_package_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let packages = root.path().join("packages").join("node_modules");
        let entry = write_plugin(
            &packages,
            "demo-mw",
            "import '../other-pkg/index.js'; export function onRequest(body) { return body }",
        );
        let other = packages.join("other-pkg");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("index.js"), "export const value = 1").unwrap();
        let package = entry.parent().unwrap();

        let error = discover_module(&entry, package).unwrap_err();
        assert!(error.contains("escapes the plugin directory"), "{error}");
    }

    #[test]
    fn strategies_only_gateway_modules_load_and_bad_strategies_report_clearly() {
        let root = tempfile::tempdir().unwrap();

        let named = write_plugin(
            root.path(),
            "strategies-named",
            "export const strategies = { route: (pool, seats) => seats.map((_, i) => i) }",
        );
        let discovered = discover_module(&named, named.parent().unwrap()).unwrap();
        assert_eq!(discovered.strategies, vec!["route".to_string()]);
        assert!(!discovered.hooks.any());

        let default_strategies = write_plugin(
            root.path(),
            "strategies-default",
            "export default { strategies: { route: { order: (pool, seats) => seats.map((_, i) => i) } } }",
        );
        let discovered =
            discover_module(&default_strategies, default_strategies.parent().unwrap()).unwrap();
        assert_eq!(discovered.strategies, vec!["route".to_string()]);

        let empty = write_plugin(root.path(), "no-exports", "export const nothing = 1");
        let error = discover_module(&empty, empty.parent().unwrap()).unwrap_err();
        assert!(
            error.contains(
                "Middleware exports none of onRequest, onProvider, onAccount, onEvent, onResponse, strategies and onUsage"
            ),
            "{error}"
        );

        let array_strategies = write_plugin(
            root.path(),
            "strategies-array",
            "export const strategies = []",
        );
        let error =
            discover_module(&array_strategies, array_strategies.parent().unwrap()).unwrap_err();
        assert!(error.contains("isn't an object of strategies by name"), "{error}");

        let scalar_strategies = write_plugin(
            root.path(),
            "strategies-scalar",
            "export const strategies = 3",
        );
        let error =
            discover_module(&scalar_strategies, scalar_strategies.parent().unwrap()).unwrap_err();
        assert!(error.contains("isn't an object of strategies by name"), "{error}");

        let bad_name = write_plugin(
            root.path(),
            "strategies-bad-name",
            "export const strategies = { 'a/b': () => [] }",
        );
        let error = discover_module(&bad_name, bad_name.parent().unwrap()).unwrap_err();
        assert!(error.contains("strategy \"a/b\""), "{error}");

        let not_callable = write_plugin(
            root.path(),
            "strategies-not-callable",
            "export const strategies = { a: 1 }",
        );
        let error =
            discover_module(&not_callable, not_callable.parent().unwrap()).unwrap_err();
        assert!(
            error.contains("neither a function nor an object with an order function"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn hooks_still_run_when_gateway_strategies_are_also_exported() {
        let root = tempfile::tempdir().unwrap();
        let source = "export const strategies = { route() { return 'x' } }; export function onRequest(body) { body.ran = true; return body }";
        let entry = write_plugin(root.path(), "strategies-and-hook", source);
        let (_db, runtime) = runtime_with(&root.path().join("data"), &entry, source);
        runtime.reload().await;
        assert!(runtime.has_active_middlewares());

        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["ran"], true);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[tokio::test]
    async fn strategies_run_on_their_worker_and_receive_pool_seats_and_options() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export const strategies = {
                reverse: (pool, seats) => seats.map((_, i) => i).reverse(),
                keyed: { order(pool, seats, options) {
                    if (pool !== "route-pool" || seats[0].key !== "a" || seats[0].weight !== 1
                        || seats[1].weight !== 7 || seats[2].key !== "c" || options.first !== 2) {
                        throw new Error("wrong input " + JSON.stringify([pool, seats, options]));
                    }
                    return ["c", "a", "b"];
                } },
            };
            export function onRequest(body) { body.hook = true; return body }
        "#;
        let entry = write_plugin(root.path(), "strategies-demo", source);
        let db = SqliteDbState::in_memory_for_test().unwrap();
        install_record(&db, &entry, json!({ "first": 2 }));
        let paths = PluginPaths::new(root.path().join("data"));
        paths.ensure_dirs().unwrap();
        let runtime = MiddlewareRuntime::new_shared(db, paths, None);

        let states = runtime.reload().await;
        assert_eq!(states.len(), 1);
        assert!(states[0].load_error.is_none(), "{:?}", states[0].load_error);
        assert_eq!(
            states[0].strategies,
            vec!["demo/keyed".to_string(), "demo/reverse".to_string()]
        );
        assert_eq!(states[0].hooks, vec!["onRequest".to_string()]);
        assert!(runtime.has_active_middlewares());

        let listed = runtime.list_strategies();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "demo/keyed");
        assert_eq!(listed[0].name, "keyed");
        assert_eq!(listed[0].plugin, "demo");
        assert_eq!(listed[0].plugin_id, "demo");

        let seats = seat_fixture();
        assert_eq!(
            runtime
                .run_strategy("demo/reverse", "route-pool", &seats, &JsonValue::Null)
                .unwrap(),
            vec![2, 1, 0]
        );
        assert_eq!(
            runtime
                .run_strategy("demo/keyed", "route-pool", &seats, &JsonValue::Null)
                .unwrap(),
            vec![2, 0, 1]
        );

        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["hook"], true);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        let states = runtime.states();
        assert_eq!(states[0].calls, 3);
        assert_eq!(states[0].failures, 0);
    }

    #[tokio::test]
    async fn invalid_strategy_orders_and_errors_fail_open_and_are_counted() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export const strategies = {
                throws: () => { throw new Error("nope"); },
                twice: () => [0, 0, 1],
                short: () => [1, 0],
                forged: () => ["a", "b", "nope"],
                fractional: () => [0.5, 1, 2],
                text: () => "0,1,2",
                nulls: () => [null, 1, 2],
                undefined: () => undefined,
                dupeKey: () => ["a", "a", "b"],
                good: () => [2, 1, 0],
            };
        "#;
        let entry = write_plugin(root.path(), "strategies-bad", source);
        let (_db, runtime) = runtime_with(&root.path().join("data"), &entry, source);
        runtime.reload().await;
        let seats = seat_fixture();
        let bad_names = [
            "throws",
            "twice",
            "short",
            "forged",
            "fractional",
            "text",
            "nulls",
            "undefined",
            "dupeKey",
        ];
        for name in bad_names {
            let key = format!("demo/{name}");
            let error = runtime
                .run_strategy(&key, "pool", &seats, &JsonValue::Null)
                .unwrap_err();
            assert!(!error.is_empty(), "{key} should fail");
        }
        assert_eq!(
            runtime
                .run_strategy("demo/good", "pool", &seats, &JsonValue::Null)
                .unwrap(),
            vec![2, 1, 0]
        );
        let states = runtime.states();
        assert_eq!(states[0].failures, bad_names.len() as u64);
        assert_eq!(states[0].calls, bad_names.len() as u64 + 1);
        let last_error = states[0].last_error.as_deref().unwrap();
        assert!(
            last_error.contains("not an order of its 3 seats"),
            "{last_error}"
        );

        let error = runtime
            .run_strategy("demo/missing", "pool", &seats, &JsonValue::Null)
            .unwrap_err();
        assert!(error.contains("not loaded"), "{error}");
        assert_eq!(runtime.states()[0].calls, bad_names.len() as u64 + 1);
    }

    #[tokio::test]
    async fn slow_strategy_times_out_fail_open_and_worker_recovers() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export const strategies = {
                slow: (pool, seats) => { for (;;) {} },
                pending: () => new Promise(() => {}),
                fast: (pool, seats) => seats.map((_, i) => i).reverse(),
            };
        "#;
        let entry = write_plugin(root.path(), "strategies-slow", source);
        let runtime = runtime_with_limits(
            &root.path().join("data"),
            &entry,
            source,
            HookLimits {
                request: Duration::from_millis(50),
                response: Duration::from_millis(50),
                event: Duration::from_millis(50),
                strategy: Duration::from_millis(80),
            },
        );
        runtime.reload().await;
        let seats = seat_fixture();

        let started = Instant::now();
        let error = runtime
            .run_strategy("demo/slow", "pool", &seats, &JsonValue::Null)
            .unwrap_err();
        assert!(
            error.contains("exceeded its 80 ms time limit")
                || error.contains("interrupted")
                || error.contains("time limit"),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "slow strategy held the caller {:?}",
            started.elapsed()
        );

        // Let the worker leave its interrupt and rebuild the runtime.
        std::thread::sleep(Duration::from_millis(300));
        let pending = runtime
            .run_strategy("demo/pending", "pool", &seats, &JsonValue::Null)
            .unwrap_err();
        assert!(!pending.is_empty());
        assert_eq!(
            runtime
                .run_strategy("demo/fast", "pool", &seats, &JsonValue::Null)
                .unwrap(),
            vec![2, 1, 0]
        );
        let states = runtime.states();
        assert_eq!(states[0].failures, 2);
    }

    #[tokio::test]
    async fn default_export_strategies_and_default_hooks_coexist() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export default {
                strategies: { flip: (pool, seats) => seats.map((_, i) => seats.length - 1 - i) },
                onRequest(body) { body.defaultHook = true; return body },
            };
        "#;
        let entry = write_plugin(root.path(), "strategies-default-runtime", source);
        let (_db, runtime) = runtime_with(&root.path().join("data"), &entry, source);
        runtime.reload().await;
        assert_eq!(runtime.list_strategies()[0].id, "demo/flip");
        let seats = seat_fixture();
        assert_eq!(
            runtime
                .run_strategy("demo/flip", "pool", &seats, &JsonValue::Null)
                .unwrap(),
            vec![2, 1, 0]
        );
        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["defaultHook"], true);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[test]
    fn strategy_routing_prefix_matches_magpie_short_name() {
        let mut record = InstalledPluginRecord::default();
        record.spec = "some-package".to_string();
        record.package_name = "@scope/middleware-weather-auth".to_string();
        assert_eq!(plugin_strategy_prefix(&record), "weather");
        record.package_name = "my plugin".to_string();
        assert_eq!(plugin_strategy_prefix(&record), "my-plugin");
        record.package_name = "!!!".to_string();
        assert_eq!(plugin_strategy_prefix(&record), "plugin");
        record.spec = "C:\\plugins\\pace-drain.middleware.js".to_string();
        assert_eq!(plugin_strategy_prefix(&record), "pace-drain");
        record.spec = "./spread.gateway.js".to_string();
        assert_eq!(plugin_strategy_prefix(&record), "spread");
        record.spec = "file:///opt/plugins/middleware-opencode-x.mjs".to_string();
        assert_eq!(plugin_strategy_prefix(&record), "middleware-opencode-x");
        assert_eq!(short_package_name("@scope/page-foo-auth"), "foo");
    }

    #[tokio::test]
    async fn registered_strategy_is_reachable_by_routing_key() {
        let root = tempfile::tempdir().unwrap();
        let source = "export const strategies = { flip: (pool, seats) => seats.map((_, i) => seats.length - 1 - i) }";
        let entry = write_plugin(root.path(), "strategy-registry-probe", source);
        let db = SqliteDbState::in_memory_for_test().unwrap();
        install_record_as(
            &db,
            &entry,
            json!({}),
            "probe",
            "strategy-registry-probe",
            "strategy-registry-probe",
        );
        let paths = PluginPaths::new(root.path().join("data"));
        paths.ensure_dirs().unwrap();
        let runtime = MiddlewareRuntime::new_shared(db, paths, None);
        runtime.reload().await;
        let seats = seat_fixture();
        assert_eq!(
            run_registered_strategy(
                "strategy-registry-probe/flip",
                "pool",
                &seats,
                &JsonValue::Null
            )
            .unwrap(),
            vec![2, 1, 0]
        );
        assert!(run_registered_strategy(
            "strategy-registry-probe/missing",
            "pool",
            &seats,
            &JsonValue::Null
        )
        .is_err());
    }

    #[test]
    fn stream_field_protection_keeps_the_original() {
        let module = test_module(PathBuf::from("/tmp/p.js"));
        let mut next = json!({ "stream": false, "model": "x" });
        let raw = serde_json::to_string(&next).unwrap();
        let restored = restore_stream_field(&module, &Some(json!(true)), &mut next, raw);
        assert_eq!(next["stream"], true);
        assert_eq!(next["model"], "x");
        let parsed: JsonValue = serde_json::from_str(&restored).unwrap();
        assert_eq!(parsed["stream"], true);
        assert_eq!(parsed["model"], "x");
        assert_eq!(module.stats.failures(), 1);

        // An untouched stream flag keeps the hook's raw JSON text as it was.
        let mut untouched = json!({ "stream": false, "model": "x" });
        let raw = r#"{"model":"x","stream":false}"#.to_string();
        assert_eq!(
            restore_stream_field(&module, &Some(json!(false)), &mut untouched, raw.clone()),
            raw
        );
    }

    fn account_candidate() -> AccountCandidate {
        AccountCandidate {
            provider_id: "demo".to_string(),
            provider_name: "Demo".to_string(),
            account_key: "person@example.com#2".to_string(),
            kind: "claudecode".to_string(),
            model: "claude-x".to_string(),
        }
    }

    #[tokio::test]
    async fn on_account_skip_passes_the_account_over() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"export function onAccount(account, ctx) {
            ctx.state.seenRef = account.ref;
            return { skip: true }
        }"#;
        let entry = write_plugin(root.path(), "skip", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        assert!(runtime.has_on_account_hooks());

        let state = MiddlewareState::new();
        let outcome = runtime
            .run_on_account(&info(), &account_candidate(), &state)
            .await;
        assert_eq!(
            outcome,
            AccountOutcome::Skip {
                by: "Demo".to_string()
            }
        );
        let seen = state.plugin_state("demo")["seenRef"]
            .as_str()
            .expect("hook saw the ref")
            .to_string();
        assert_eq!(seen.len(), 32);
        assert!(!seen.contains("person"));
        assert!(!seen.contains("example.com"));
    }

    #[tokio::test]
    async fn on_account_undefined_and_throws_fail_open() {
        let root = tempfile::tempdir().unwrap();
        let source = "export function onAccount() { return undefined }";
        let entry = write_plugin(root.path(), "quiet", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        assert_eq!(
            runtime
                .run_on_account(&info(), &account_candidate(), &MiddlewareState::new())
                .await,
            AccountOutcome::Use
        );

        let root = tempfile::tempdir().unwrap();
        let source = r#"export function onAccount() { throw new Error("boom") }"#;
        let entry = write_plugin(root.path(), "angry", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        assert_eq!(
            runtime
                .run_on_account(&info(), &account_candidate(), &MiddlewareState::new())
                .await,
            AccountOutcome::Use
        );
    }

    #[tokio::test]
    async fn account_refs_are_per_middleware_and_hide_the_account_key() {
        let root = tempfile::tempdir().unwrap();
        let data_root = root.path().join("data");
        std::fs::create_dir_all(&data_root).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let source = r#"export function onAccount(account, ctx) {
            ctx.state.seen = account.ref;
            return undefined
        }"#;
        for (folder, id, spec) in [
            ("alpha", "plugin-a", "alpha-spec"),
            ("beta", "plugin-b", "beta-spec"),
        ] {
            let entry = write_plugin(root.path(), folder, source);
            let record = InstalledPluginRecord {
                id: id.to_string(),
                spec: spec.to_string(),
                package_name: spec.to_string(),
                display_name: spec.to_string(),
                version: "1.0.0".to_string(),
                kind: PluginKind::Middleware,
                enabled: true,
                source_type: "local".to_string(),
                local_path: entry.parent().unwrap().to_string_lossy().to_string(),
                middleware_entry: entry.file_name().unwrap().to_string_lossy().to_string(),
                ..InstalledPluginRecord::default()
            };
            store::upsert_installed_plugin(&db, &record).unwrap();
        }
        let paths = PluginPaths::new(&data_root);
        paths.ensure_dirs().unwrap();
        let runtime = MiddlewareRuntime::new(db, paths);
        runtime.reload().await;
        assert!(runtime.has_on_account_hooks());

        let state = MiddlewareState::new();
        assert_eq!(
            runtime
                .run_on_account(&info(), &account_candidate(), &state)
                .await,
            AccountOutcome::Use
        );
        let alpha = state.plugin_state("plugin-a")["seen"]
            .as_str()
            .expect("alpha ref")
            .to_string();
        let beta = state.plugin_state("plugin-b")["seen"]
            .as_str()
            .expect("beta ref")
            .to_string();
        // The same account is a different ref per middleware, and neither ref
        // carries the account's own key.
        assert_ne!(alpha, beta);
        for reference in [&alpha, &beta] {
            assert_eq!(reference.len(), 32);
            assert!(!reference.contains("person"));
            assert!(!reference.contains("example.com"));
        }
    }

    #[tokio::test]
    async fn account_ref_key_is_created_once_and_never_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let first = load_or_create_ref_key(&paths).unwrap();
        assert_eq!(first.len(), 32);
        let written = std::fs::read_to_string(paths.account_ref_key_path()).unwrap();
        assert_eq!(written.trim(), hex::encode(&first));

        let second = load_or_create_ref_key(&paths).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn restricted_headers_are_named_explicitly() {
        for name in [
            "Authorization",
            "proxy-authorization",
            "x-api-key",
            "x-goog-api-key",
            "Cookie",
            "Set-Cookie",
            "host",
            "content-length",
            "transfer-encoding",
            "connection",
            "keep-alive",
            "upgrade",
            "te",
            "trailer",
            "proxy-connection",
            "x-session-token",
            "x-client-secret",
            "apikey",
            "x-password",
            "credential",
            "x-auth",
        ] {
            assert!(is_restricted_middleware_header(name), "{name}");
        }
        for name in [
            "anthropic-beta",
            "anthropic-version",
            "x-title",
            "http-referer",
            "user-agent",
            "accept",
            "content-type",
            "x-stainless-os",
            "x-stainless-lang",
        ] {
            assert!(!is_restricted_middleware_header(name), "{name}");
        }
    }

    #[test]
    fn inbound_headers_are_sanitized_before_reaching_javascript() {
        let sanitized = sanitize_inbound_headers(&[
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("X-Title".to_string(), "my-app".to_string()),
            ("x-stainless-os".to_string(), "Windows".to_string()),
            ("anthropic-beta".to_string(), "tools-2024".to_string()),
            ("x-session-token".to_string(), "abc".to_string()),
            ("bad\nname".to_string(), "v".to_string()),
            ("content-length".to_string(), "42".to_string()),
            (String::new(), "v".to_string()),
        ]);
        assert!(!sanitized.contains_key("authorization"));
        assert!(!sanitized.contains_key("x-session-token"));
        assert!(!sanitized.contains_key("bad\nname"));
        assert!(!sanitized.contains_key("content-length"));
        assert_eq!(sanitized.get("x-title").map(String::as_str), Some("my-app"));
        assert_eq!(
            sanitized.get("x-stainless-os").map(String::as_str),
            Some("Windows")
        );
        assert_eq!(
            sanitized.get("anthropic-beta").map(String::as_str),
            Some("tools-2024")
        );
        assert_eq!(sanitized.len(), 3);
    }

    #[test]
    fn header_mutations_merge_and_apply() {
        let mut mutations = HeaderMutations::default();
        mutations
            .set
            .insert("x-extra".to_string(), "1".to_string());
        mutations.delete.push("x-old".to_string());

        let mut other = HeaderMutations::default();
        other.delete.push("x-extra".to_string());
        other
            .set
            .insert("x-old".to_string(), "back".to_string());
        mutations.merge(other);
        assert!(mutations.set.get("x-extra").is_none());
        assert_eq!(mutations.delete, vec!["x-extra".to_string()]);
        assert_eq!(mutations.set.get("x-old").map(String::as_str), Some("back"));
        assert!(!mutations.delete.contains(&"x-old".to_string()));

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-extra", reqwest::header::HeaderValue::from_static("old"));
        headers.insert("x-old", reqwest::header::HeaderValue::from_static("old"));
        mutations.apply_to(&mut headers);
        assert!(headers.get("x-extra").is_none());
        assert_eq!(headers.get("x-old").unwrap(), "back");
    }

    #[tokio::test]
    async fn ctx_headers_are_read_only_and_legal_header_edits_apply() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body, ctx) {
                body.title = ctx.headers["x-title"] || "missing"
                body.auth = ctx.headers["authorization"] ? "leaked" : "hidden"
                ctx.setHeader("X-Extra", "1")
                ctx.deleteHeader("x-title")
                ctx.setHeader("authorization", "nope")
                return body
            }
        "#;
        let entry = write_plugin(root.path(), "headers", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        let mut info = info();
        info.headers = BTreeMap::from([
            ("x-title".to_string(), "my-app".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
        ]);
        let state = MiddlewareState::new();
        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info, &state)
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["title"], "my-app");
                assert_eq!(value["auth"], "hidden");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        let mutations = state.request_header_mutations();
        assert_eq!(mutations.set.get("x-extra").map(String::as_str), Some("1"));
        assert_eq!(mutations.delete, vec!["x-title".to_string()]);
        // Only the restricted write counts as a failure.
        assert_eq!(runtime.states()[0].failures, 1);
    }

    #[tokio::test]
    async fn an_event_session_accepts_console_and_read_only_frames() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onEvent(data) {
                console.log("frame", data.a)
                if (data.touch) data.touched = true
                return data
            }
        "#;
        let entry = write_plugin(root.path(), "console-events", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        let state = MiddlewareState::new();
        let session = runtime
            .open_event_session(&info(), &state)
            .await
            .expect("event session");
        // A read-only frame is not a rewrite, and `console.log` must not fail.
        assert_eq!(
            session.run_frame("message", br#"{"a":1}"#).await,
            EventOutcome::Keep
        );
        assert!(state.response_rewrites().is_empty());
        assert_eq!(runtime.states()[0].failures, 0);

        assert!(matches!(
            session.run_frame("message", br#"{"touch":true}"#).await,
            EventOutcome::Replace(_)
        ));
        assert_eq!(state.response_rewrites(), vec!["Demo".to_string()]);
    }

    #[tokio::test]
    async fn on_provider_cannot_change_the_stream_flag() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onProvider(body, ctx) {
                body.stream = false
                body.vendor = "v"
                ctx.setHeader("x-trace", "abc")
                ctx.deleteHeader("user-agent")
                return body
            }
        "#;
        let entry = write_plugin(root.path(), "provider-stream", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;

        let state = MiddlewareState::new();
        let (body, mutations) = runtime
            .run_on_provider_with_headers(
                br#"{"model":"m","stream":true}"#,
                &info(),
                &ProviderTarget::default(),
                &state,
            )
            .await;
        let value: JsonValue = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["stream"], true);
        assert_eq!(value["vendor"], "v");
        assert_eq!(mutations.set.get("x-trace").map(String::as_str), Some("abc"));
        assert_eq!(mutations.delete, vec!["user-agent".to_string()]);
        assert_eq!(runtime.states()[0].failures, 1);
        assert_eq!(state.provider_rewrites(), vec!["Demo".to_string()]);
    }

    #[test]
    fn clear_accounts_drops_a_previous_plugins_account() {
        let state = MiddlewareState::new();
        state.set_account("plugin-a", json!({ "ref": "abc" }));
        assert!(state.account_json("plugin-a").is_some());
        state.clear_accounts();
        assert!(state.account_json("plugin-a").is_none());
    }

    #[tokio::test]
    async fn reload_keeps_the_counters_of_a_surviving_plugin() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"export function onRequest(body) { body.touched = true; return body }"#;
        let entry = write_plugin(root.path(), "counted", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        assert_eq!(runtime.states()[0].calls, 1);

        runtime.reload().await;
        assert_eq!(runtime.states()[0].calls, 1);
        runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        assert_eq!(runtime.states()[0].calls, 2);
    }

    #[tokio::test]
    async fn on_usage_keeps_module_top_level_state_across_rows() {
        let root = tempfile::tempdir().unwrap();
        // A fresh runtime per row would never reach the third call, so a
        // failure here proves the worker reused one runtime.
        let source = r#"
            let rows = 0
            export function onUsage(row) {
                rows += 1
                if (rows >= 3) throw new Error("third row")
            }
        "#;
        let entry = write_plugin(root.path(), "usage-state", source);
        let (_db, runtime) = runtime_with(root.path().join("data").as_path(), &entry, source);
        runtime.reload().await;
        for index in 0..3 {
            assert!(runtime.enqueue_on_usage(json!({ "index": index })));
        }

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let states = runtime.states();
            if states[0].calls == 3 {
                break;
            }
            assert!(Instant::now() < deadline, "onUsage never ran three times");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let states = runtime.states();
        assert_eq!(states[0].usage_rows, 2);
        assert_eq!(states[0].failures, 1);
        assert!(states[0]
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("third row")));
    }

    #[tokio::test]
    async fn a_changed_source_file_hot_reloads_the_middleware() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"export function onRequest(body) { body.version = "one"; return body }"#;
        let entry = write_plugin(root.path(), "hot", source);
        std::fs::create_dir_all(root.path().join("data")).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        install_record(&db, &entry, json!({}));
        let paths = PluginPaths::new(root.path().join("data"));
        paths.ensure_dirs().unwrap();
        let runtime = MiddlewareRuntime::new_shared(db, paths, None);
        runtime.reload().await;

        let first = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        match first {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["version"], "one");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        // A different size and mtime, then wait out the one-second sweep.
        std::fs::write(
            &entry,
            r#"export function onRequest(body) { body.version = "two"; return body } // changed"#,
        )
        .unwrap();
        tokio::time::sleep(Duration::from_millis(1_100)).await;

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let outcome = runtime
                .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
                .await;
            if let RequestOutcome::Continue(body) = &outcome {
                let value: JsonValue = serde_json::from_slice(body).unwrap();
                if value["version"] == "two" {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "hot reload never picked up the edit");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[test]
    fn hook_limits_match_magpie() {
        let limits = HookLimits::default();
        assert_eq!(limits.request, Duration::from_secs(15));
        assert_eq!(limits.response, Duration::from_secs(5));
        assert_eq!(limits.event, Duration::from_secs(1));
        assert_eq!(limits.strategy, Duration::from_secs(5));
        assert_eq!(REQUEST_LIMIT, Duration::from_secs(15));
        assert_eq!(RESPONSE_LIMIT, Duration::from_secs(5));
        assert_eq!(EVENT_LIMIT, Duration::from_secs(1));
        assert_eq!(USAGE_LIMIT, Duration::from_secs(1));
        assert_eq!(LOAD_LIMIT, Duration::from_secs(15));
        assert_eq!(STRATEGY_LIMIT, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn web_globals_match_magpie_and_network_globals_stay_absent() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body) {
                const encoded = new TextEncoder().encode("héllo 🌍");
                if (!(encoded instanceof Uint8Array)) throw new Error("encode must return Uint8Array");
                if (new TextEncoder().encoding !== "utf-8") throw new Error("encoder encoding");
                const decoded = new TextDecoder("utf-8", { fatal: true }).decode(encoded);
                if (decoded !== "héllo 🌍") throw new Error("round trip: " + decoded);
                const into = new Uint8Array(4);
                const written = new TextEncoder().encodeInto("hi", into);
                if (written.read !== 2 || written.written !== 2 || into[0] !== 104) {
                    throw new Error("encodeInto");
                }
                const bom = new TextDecoder("utf-8").decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x61]));
                if (bom !== "a") throw new Error("bom: " + bom);
                const keptBom = new TextDecoder("utf-8", { ignoreBOM: true }).decode(new Uint8Array([0xEF, 0xBB, 0xBF, 0x61]));
                if (keptBom.charCodeAt(0) !== 0xFEFF || keptBom.slice(1) !== "a") {
                    throw new Error("ignoreBOM");
                }
                let fatal = false;
                try { new TextDecoder("utf-8", { fatal: true }).decode(new Uint8Array([0xFF])) } catch (_) { fatal = true }
                if (!fatal) throw new Error("fatal decoder must reject invalid bytes");
                if (btoa("hello") !== "aGVsbG8=") throw new Error("btoa");
                if (atob("aGVsbG8=") !== "hello") throw new Error("atob");
                let latin1 = false;
                try { btoa("€") } catch (_) { latin1 = true }
                if (!latin1) throw new Error("btoa must reject non-Latin1");
                const original = {
                    when: new Date(123),
                    pattern: /ab/gi,
                    list: [1, 2],
                    bytes: new Uint8Array([1, 2, 3]),
                    nested: { ok: true },
                };
                original.self = original;
                const clone = structuredClone(original);
                if (clone === original || clone.self !== clone) throw new Error("clone identity");
                if (clone.when.getTime() !== 123) throw new Error("clone date");
                if (clone.pattern.source !== "ab" || !clone.pattern.ignoreCase) throw new Error("clone regexp");
                if (clone.bytes[1] !== 2 || clone.bytes === original.bytes) throw new Error("clone bytes");
                if (clone.nested === original.nested || clone.list[1] !== 2) throw new Error("clone nested");
                const map = new Map([["k", { n: 1 }]]);
                const set = new Set([map.get("k")]);
                const cloned = structuredClone({ map, set });
                if (cloned.map.get("k").n !== 1 || !cloned.set.has(cloned.map.get("k"))) {
                    throw new Error("clone map/set");
                }
                body.has_fetch = typeof fetch;
                body.has_url = typeof URL;
                body.has_set_timeout = typeof setTimeout;
                body.has_buffer = typeof Buffer;
                body.encoded_len = new TextEncoder().encode(JSON.stringify({ messages: [] })).byteLength;
                queueMicrotask(() => { body.microtask = "ran"; });
                body.ok = true;
                return body;
            }
        "#;
        let entry = write_plugin(root.path(), "web-globals", source);
        let (_db, runtime) = runtime_with(&root.path().join("data"), &entry, source);
        runtime.reload().await;
        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &MiddlewareState::new())
            .await;
        match outcome {
            RequestOutcome::Continue(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["ok"], true, "{value}");
                assert_eq!(value["has_fetch"], "undefined");
                assert_eq!(value["has_url"], "undefined");
                assert_eq!(value["has_set_timeout"], "undefined");
                assert_eq!(value["has_buffer"], "undefined");
                assert_eq!(value["encoded_len"], 15);
                assert_eq!(value["microtask"], "ran");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        let states = runtime.states();
        assert_eq!(states[0].failures, 0, "{:?}", states[0].last_error);
    }

    #[tokio::test]
    async fn unsafe_integers_survive_the_javascript_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body) {
                body.touched = true;
                if (body.mode === "edit") body.id = 42;
                return body;
            }
            export function onProvider(body) {
                body.messages.unshift({ role: "user", content: "prepended" });
                body.touched = true;
                return body;
            }
        "#;
        let entry = write_plugin(root.path(), "bigints", source);
        let (_db, runtime) = runtime_with(&root.path().join("data"), &entry, source);
        runtime.reload().await;

        let input = br#"{"mode":"keep","id":9007199254740993,"neg":-9007199254740993,"u64":18446744073709551615,"huge":1000000000000000000001,"pair":[9007199254740992,9007199254740993],"messages":[{"role":"assistant","input":{"order_id":9007199254740993}}]}"#;
        let outcome = runtime
            .run_on_request(input, &info(), &MiddlewareState::new())
            .await;
        let RequestOutcome::Continue(body) = outcome else {
            panic!("unexpected outcome: {outcome:?}");
        };
        let text = String::from_utf8(body).unwrap();
        for literal in [
            r#""id":9007199254740993"#,
            r#""neg":-9007199254740993"#,
            r#""u64":18446744073709551615"#,
            r#""huge":1000000000000000000001"#,
            r#""pair":[9007199254740992,9007199254740993]"#,
            r#""order_id":9007199254740993"#,
            r#""touched":true"#,
        ] {
            assert!(text.contains(literal), "missing {literal} in {text}");
        }

        // An intentional JS edit to a field is kept as JS wrote it.
        let edit_input = br#"{"mode":"edit","id":9007199254740993,"u64":18446744073709551615}"#;
        let outcome = runtime
            .run_on_request(edit_input, &info(), &MiddlewareState::new())
            .await;
        let RequestOutcome::Continue(body) = outcome else {
            panic!("unexpected outcome: {outcome:?}");
        };
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains(r#""id":42"#), "{text}");
        assert!(text.contains(r#""u64":18446744073709551615"#), "{text}");

        // Prepending to an array in onProvider still restores the shifted literal.
        let outcome = runtime
            .run_on_request(
                br#"{"model":"m","messages":[{"role":"assistant","input":{"order_id":9007199254740993}}]}"#,
                &info(),
                &MiddlewareState::new(),
            )
            .await;
        let RequestOutcome::Continue(body) = outcome else {
            panic!("unexpected outcome: {outcome:?}");
        };
        let rewritten = runtime
            .run_on_provider(
                &body,
                &info(),
                &ProviderTarget::default(),
                &MiddlewareState::new(),
            )
            .await;
        let text = String::from_utf8(rewritten).unwrap();
        assert!(
            text.contains(r#""role":"user","content":"prepended""#),
            "{text}"
        );
        assert!(text.contains(r#""order_id":9007199254740993"#), "{text}");
    }

    #[tokio::test]
    async fn a_timed_out_middleware_sits_out_the_rest_of_the_request() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body) {
                if (body.spin) { while (true) {} }
                body.on_request = true;
                return body;
            }
            export function onProvider(body, ctx) {
                body.provider = ctx.provider.id;
                return body;
            }
            export function onAccount() { return { skip: true }; }
            export function onResponse(body) { body.response = true; return body; }
            export function onEvent(data) { data.event = true; return data; }
        "#;
        let entry = write_plugin(root.path(), "sits-out", source);
        let runtime = runtime_with_limits(
            &root.path().join("data"),
            &entry,
            source,
            HookLimits {
                request: Duration::from_millis(50),
                response: Duration::from_millis(50),
                event: Duration::from_millis(50),
                strategy: Duration::from_millis(50),
            },
        );
        runtime.reload().await;

        let state = MiddlewareState::new();
        let started = Instant::now();
        let outcome = runtime
            .run_on_request(br#"{"spin":true,"model":"m"}"#, &info(), &state)
            .await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            outcome,
            RequestOutcome::Continue(br#"{"spin":true,"model":"m"}"#.to_vec())
        );

        let provider_body = runtime
            .run_on_provider(
                br#"{"model":"m"}"#,
                &info(),
                &ProviderTarget {
                    id: "p".to_string(),
                    ..ProviderTarget::default()
                },
                &state,
            )
            .await;
        assert_eq!(
            String::from_utf8(provider_body).unwrap(),
            r#"{"model":"m"}"#
        );
        assert_eq!(
            runtime
                .run_on_account(&info(), &account_candidate(), &state)
                .await,
            AccountOutcome::Use
        );
        let response_body = runtime
            .run_on_response(br#"{"ok":true}"#, &info(), 200, &state)
            .await;
        assert_eq!(String::from_utf8(response_body).unwrap(), r#"{"ok":true}"#);
        assert_eq!(
            runtime
                .run_on_event("message", br#"{"a":1}"#, &info(), &state)
                .await,
            EventOutcome::Keep
        );
        let session = runtime
            .open_event_session(&info(), &state)
            .await
            .expect("event session");
        assert_eq!(
            session.run_frame("message", br#"{"a":1}"#).await,
            EventOutcome::Keep
        );

        // A different request starts with a clean sit-out set; the worker
        // recovers after the timeout and runs every hook again.
        let fresh = MiddlewareState::new();
        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &fresh)
            .await;
        let RequestOutcome::Continue(body) = outcome else {
            panic!("unexpected outcome: {outcome:?}");
        };
        let value: JsonValue = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["on_request"], true);
        let provider_body = runtime
            .run_on_provider(
                br#"{"model":"m"}"#,
                &info(),
                &ProviderTarget {
                    id: "p".to_string(),
                    ..ProviderTarget::default()
                },
                &fresh,
            )
            .await;
        let value: JsonValue = serde_json::from_slice(&provider_body).unwrap();
        assert_eq!(value["provider"], "p");
        assert_eq!(
            runtime
                .run_on_account(&info(), &account_candidate(), &fresh)
                .await,
            AccountOutcome::Skip {
                by: "Demo".to_string()
            }
        );
        let response_body = runtime
            .run_on_response(br#"{}"#, &info(), 200, &fresh)
            .await;
        let value: JsonValue = serde_json::from_slice(&response_body).unwrap();
        assert_eq!(value["response"], true);
        match runtime
            .run_on_event("message", br#"{"a":1}"#, &info(), &fresh)
            .await
        {
            EventOutcome::Replace(body) => {
                let value: JsonValue = serde_json::from_slice(&body).unwrap();
                assert_eq!(value["event"], true);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_provider_timeout_sits_out_later_response_hooks() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onRequest(body) { body.req = true; return body; }
            export function onProvider() { while (true) {} }
            export function onResponse(body) { body.resp = true; return body; }
        "#;
        let entry = write_plugin(root.path(), "provider-spin", source);
        let runtime = runtime_with_limits(
            &root.path().join("data"),
            &entry,
            source,
            HookLimits {
                request: Duration::from_millis(50),
                response: Duration::from_millis(50),
                event: Duration::from_millis(50),
                strategy: Duration::from_millis(50),
            },
        );
        runtime.reload().await;

        let state = MiddlewareState::new();
        let outcome = runtime
            .run_on_request(br#"{"model":"m"}"#, &info(), &state)
            .await;
        assert!(matches!(outcome, RequestOutcome::Continue(_)));
        let started = Instant::now();
        let provider_body = runtime
            .run_on_provider(
                br#"{"model":"m"}"#,
                &info(),
                &ProviderTarget::default(),
                &state,
            )
            .await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            String::from_utf8(provider_body).unwrap(),
            r#"{"model":"m"}"#
        );
        let response_body = runtime
            .run_on_response(br#"{"ok":true}"#, &info(), 200, &state)
            .await;
        assert_eq!(String::from_utf8(response_body).unwrap(), r#"{"ok":true}"#);

        // Without a prior timeout in this request, onResponse still runs.
        let fresh = MiddlewareState::new();
        let response_body = runtime
            .run_on_response(br#"{}"#, &info(), 200, &fresh)
            .await;
        let value: JsonValue = serde_json::from_slice(&response_body).unwrap();
        assert_eq!(value["resp"], true);
    }

    #[tokio::test]
    async fn on_provider_null_or_reject_keeps_the_body_and_reports_origin() {
        let root = tempfile::tempdir().unwrap();
        let source = r#"
            export function onProvider(body, ctx) {
                if (body.mode === "null") return null;
                if (body.mode === "reject") {
                    ctx.reject(418, "nope");
                    ctx.setHeader("x-should-not-apply", "1");
                    body.changed = true;
                    return body;
                }
                body.provider = ctx.provider.id;
                body.account = ctx.provider.account;
                body.origin = ctx.provider.origin || "none";
                return body;
            }
        "#;
        let entry = write_plugin(root.path(), "provider-target", source);
        let (_db, runtime) = runtime_with(&root.path().join("data"), &entry, source);
        runtime.reload().await;
        let target = ProviderTarget {
            id: "provider-p".to_string(),
            name: "Provider P".to_string(),
            account: "acc".to_string(),
            model: "m".to_string(),
            origin: Some("https://api.example.com:8443".to_string()),
        };

        let outcome = runtime
            .run_on_provider(
                br#"{"mode":"null","model":"m"}"#,
                &info(),
                &target,
                &MiddlewareState::new(),
            )
            .await;
        assert_eq!(
            String::from_utf8(outcome).unwrap(),
            r#"{"mode":"null","model":"m"}"#
        );

        let (outcome, mutations) = runtime
            .run_on_provider_with_headers(
                br#"{"mode":"reject","model":"m"}"#,
                &info(),
                &target,
                &MiddlewareState::new(),
            )
            .await;
        assert_eq!(
            String::from_utf8(outcome).unwrap(),
            r#"{"mode":"reject","model":"m"}"#
        );
        assert!(mutations.is_empty());
        assert_eq!(runtime.states()[0].failures, 2);

        let outcome = runtime
            .run_on_provider(
                br#"{"model":"m"}"#,
                &info(),
                &target,
                &MiddlewareState::new(),
            )
            .await;
        let value: JsonValue = serde_json::from_slice(&outcome).unwrap();
        assert_eq!(value["provider"], "provider-p");
        assert_eq!(value["account"], "acc");
        assert_eq!(value["origin"], "https://api.example.com:8443");
    }

    #[test]
    fn provider_target_serializes_origin_only_when_present() {
        let value = serde_json::to_value(ProviderTarget::default()).unwrap();
        assert!(value.get("origin").is_none());
        let value = serde_json::to_value(ProviderTarget {
            id: "p".to_string(),
            origin: Some("https://api.example.com".to_string()),
            ..ProviderTarget::default()
        })
        .unwrap();
        assert_eq!(value["origin"], "https://api.example.com");
    }
}
