//! Plugin-agent session access through controlled read-only host primitives.
//!
//! A `magpie.agent` package may declare `sessions.roots` and export
//! `listSessions` / `loadSessionMessages` / `searchSessions`. The host exposes
//! those roots through three read-only functions (`host.sqliteQuery`,
//! `host.listFiles`, `host.readFileText`) and maps the plugin's result onto the
//! shared [`SessionMeta`] / [`SessionMessage`] shapes, so the existing session
//! manager page works without any plugin-specific frontend IPC.
//!
//! Nothing here is writable: SQL is restricted to single SELECT statements on
//! read-only connections, directory reads reject `..` and symlink escapes, and
//! the shared commands reject delete / export / import / rename for plugin
//! agents.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::coding::session_manager::{
    assign_missing_message_ids, SessionMessage, SessionMessageBlock, SessionMessageUsage,
    SessionMeta,
};
use crate::plugins::agent_rt::sandbox::{
    self, ReaderSessionHandle, SessionHostRoot, USAGE_CALL_LIMIT,
};
use crate::plugins::agent_rt::AgentManifest;
use crate::plugins::reader::{
    PluginSourceReader, ReaderRootMode, ReaderRootSpec, SourceReaderSession,
};
use crate::plugins::PluginManagerState;

const MAX_SESSIONS_PER_CALL: usize = 2000;
const MAX_SEARCH_RESULTS: usize = 200;
/// Hard cap for one `loadSessionMessages` reply. A long conversation with a
/// broken plugin must not be allowed to materialize unbounded JSON.
const MAX_SESSION_MESSAGES: usize = 5000;
/// Hard cap for one `collectSessionUsage` reply. The collector re-reads rows
/// anyway, so truncation only costs one extra incremental pass.
pub const MAX_USAGE_RECORDS_PER_CALL: usize = 5000;
/// Records a paged plugin is asked to return per `collectSessionUsage` call.
pub const DEFAULT_USAGE_PAGE_SIZE: usize = 2000;
/// Upper bound on pages one collection run may fetch.
pub const MAX_USAGE_PAGES_PER_RUN: usize = 200;
/// Total wall-clock budget for one incremental usage sync.
pub const USAGE_SYNC_TOTAL_BUDGET: Duration = Duration::from_secs(60);
/// Total wall-clock budget for the full read-only pre-scan of a rebuild.
pub const USAGE_REBUILD_TOTAL_BUDGET: Duration = Duration::from_secs(300);
const MAX_USAGE_RECORD_ID_CHARS: usize = 256;
const MAX_USAGE_SESSION_ID_CHARS: usize = 256;
const MAX_USAGE_MODEL_CHARS: usize = 256;
const MAX_USAGE_ENVELOPE_ID_CHARS: usize = 256;
const MAX_USAGE_PROVIDER_CHARS: usize = 128;
const MAX_USAGE_PROJECT_PATH_CHARS: usize = 4096;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AgentSessionMetaRecord {
    session_id: String,
    title: Option<String>,
    summary: Option<String>,
    project_dir: Option<String>,
    created_at: Option<i64>,
    last_active_at: Option<i64>,
    source_path: String,
    resume_command: Option<String>,
}

/// One raw row returned by `collectSessionUsage`. Every field is optional so a
/// plugin that reports only part of the usage does not fail the whole call;
/// the host cleans and validates each row individually.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AgentSessionUsageRecord {
    record_id: String,
    session_id: String,
    model: String,
    /// Unix seconds or milliseconds; values `>= 1_000_000_000_000` are
    /// treated as milliseconds and divided by 1000.
    created_at: i64,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_creation_tokens: Option<u64>,
    reported_total_tokens: Option<u64>,
    /// JSON string or finite non-negative number; normalized to a string.
    reported_cost_usd: Option<Value>,
    /// `request` (default) / `turn` / `session`.
    granularity: Option<String>,
    call_count: Option<u64>,
    native_provider: Option<String>,
    project_path: Option<String>,
    duration_ms: Option<u64>,
    first_token_ms: Option<u64>,
    /// Envelope id used for exact proxy-row deduplication.
    envelope_id: Option<String>,
}

/// One validated usage row ready for the Gateway session ledger.
#[derive(Clone, Debug, Default)]
pub struct NormalizedAgentUsageRecord {
    pub record_id: String,
    pub session_id: String,
    pub model: String,
    /// Always Unix seconds.
    pub created_at: i64,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub reported_total_tokens: Option<u64>,
    pub reported_cost_usd: Option<String>,
    pub granularity: String,
    pub call_count: Option<u64>,
    pub native_provider: Option<String>,
    pub project_path: Option<String>,
    pub duration_ms: Option<u64>,
    pub first_token_ms: Option<u64>,
    pub envelope_id: Option<String>,
}

/// Result of one paged `collectSessionUsage` run.
#[derive(Clone, Debug, Default)]
pub struct AgentUsageCollection {
    pub records: Vec<NormalizedAgentUsageRecord>,
    pub pages: usize,
    /// The plugin reported more data than it could deliver in this run (a
    /// per-call record cap, the page cap, or a legacy oversized array). The
    /// caller must not advance its watermark in that case.
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AgentSessionMessageRecord {
    role: String,
    content: String,
    ts: Option<i64>,
    id: Option<String>,
    parent_id: Option<String>,
    message_type: Option<String>,
    blocks: Vec<SessionMessageBlock>,
    model: Option<String>,
    usage: Option<SessionMessageUsage>,
    duration_ms: Option<i64>,
    cost_usd: Option<f64>,
    is_sidechain: Option<bool>,
    metadata: Option<Value>,
}

impl AgentSessionMessageRecord {
    fn into_message(self) -> SessionMessage {
        SessionMessage {
            role: self.role,
            content: self.content,
            ts: self.ts,
            id: self.id,
            parent_id: self.parent_id,
            message_type: self.message_type,
            blocks: self.blocks,
            model: self.model,
            usage: self.usage,
            duration_ms: self.duration_ms,
            cost_usd: self.cost_usd,
            is_sidechain: self.is_sidechain,
            metadata: self.metadata,
        }
    }
}

fn host_roots(agent: &AgentManifest) -> Vec<SessionHostRoot> {
    agent
        .session_roots()
        .into_iter()
        .map(|root| SessionHostRoot {
            id: root.id,
            kind: root.kind,
            path: root.path,
            extensions: root.extensions,
        })
        .collect()
}

/// Directory session roots an active reader worker is asked to serve.
///
/// Root ids are reused verbatim so the plugin's `host.listFiles(rootId, ...)`
/// calls line up one-to-one with its manifest. SQLite roots stay host-side.
pub fn agent_dir_reader_roots(agent: &AgentManifest) -> Vec<ReaderRootSpec> {
    agent
        .session_roots()
        .into_iter()
        .filter(|root| root.kind == "dir")
        .map(|root| ReaderRootSpec {
            root_id: root.id,
            path: root.path,
            mode: ReaderRootMode::Dir,
        })
        .collect()
}

/// Open the reader that automatically owns this agent's transcripts, if any.
///
/// The plugin switch is the routing source of truth: an enabled plugin whose
/// reader declares the exact `(agent:<id>, transcript)` target always serves
/// the session. No manager or no active reader keeps the native sandbox file
/// reads; once a reader owns the target, an open failure is an error because
/// falling back to native disk reads would silently bypass the isolation.
fn open_agent_reader_session(
    plugins: Option<&PluginManagerState>,
    agent: &AgentManifest,
) -> Result<Option<PluginSourceReader>, String> {
    let Some(plugins) = plugins else {
        return Ok(None);
    };
    let Some(active) =
        crate::plugins::reader::resolve_active_reader(plugins.db(), &agent.cli_key(), "transcript")?
    else {
        return Ok(None);
    };
    let roots = agent_dir_reader_roots(agent);
    if roots.is_empty() {
        return Err(format!(
            "Agent CLI '{}' is served by a transcript reader but declares no directory session \
             roots",
            agent.id
        ));
    }
    plugins
        .readers()
        .open_plugin_session_blocking(&active.plugin_id, &active.reader_id, &roots)
        .map(Some)
        .map_err(|error| {
            format!(
                "Reader plugin '{}' could not open transcripts for '{}' ({}); no native fallback: \
                 {error}",
                active.plugin_id,
                agent.cli_key(),
                active.reader_id
            )
        })
}

/// Run one plugin session function, routing `host.listFiles` /
/// `host.readFileText` through the active reader when one exists.
fn call_session_function(
    agent: &AgentManifest,
    plugins: Option<&PluginManagerState>,
    fn_name: &str,
    input: &Value,
    limit: Duration,
) -> Result<Option<Value>, String> {
    let Some(reader) = open_agent_reader_session(plugins, agent)? else {
        return sandbox::call_session_function_with_limit(
            &agent.entry,
            &host_roots(agent),
            fn_name,
            input,
            limit,
        );
    };
    let handle: ReaderSessionHandle =
        Rc::new(RefCell::new(Box::new(reader) as Box<dyn SourceReaderSession>));
    let result = sandbox::call_session_function_with_reader(
        &agent.entry,
        &host_roots(agent),
        Some(handle.clone()),
        fn_name,
        input,
        limit,
    );
    // The JS runtime has been dropped, so this is the last handle. Release the
    // sidecar even when the plugin call itself failed.
    if let Err(error) = handle.borrow_mut().shutdown() {
        log::warn!(
            "Agent CLI '{}' reader shutdown failed after {fn_name}: {error}",
            agent.id
        );
    }
    result
}

fn provider_id(agent: &AgentManifest) -> String {
    format!("agent:{}", agent.id)
}

fn require_sessions(agent: &AgentManifest) -> Result<(), String> {
    if agent.sessions.is_none() {
        return Err(format!(
            "Agent CLI '{}' does not declare session roots",
            agent.id
        ));
    }
    Ok(())
}

fn map_meta_records(
    agent: &AgentManifest,
    records: Vec<AgentSessionMetaRecord>,
    query: Option<&str>,
) -> Vec<SessionMeta> {
    let provider = provider_id(agent);
    let query = query
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_ascii_lowercase);
    let mut sessions: Vec<SessionMeta> = records
        .into_iter()
        .filter(|record| !record.source_path.trim().is_empty())
        .map(|record| SessionMeta {
            provider_id: provider.clone(),
            session_id: record.session_id.trim().to_string(),
            title: record.title.filter(|value| !value.trim().is_empty()),
            summary: record.summary.filter(|value| !value.trim().is_empty()),
            project_dir: record.project_dir.filter(|value| !value.trim().is_empty()),
            created_at: record.created_at,
            last_active_at: record.last_active_at,
            source_path: record.source_path,
            resume_command: record
                .resume_command
                .filter(|value| !value.trim().is_empty()),
            runtime_source: Some("local".to_string()),
            runtime_distro: None,
        })
        .collect();

    if let Some(query) = query {
        sessions.retain(|session| {
            [
                Some(session.session_id.as_str()),
                session.title.as_deref(),
                session.summary.as_deref(),
                session.project_dir.as_deref(),
                Some(session.source_path.as_str()),
            ]
            .into_iter()
            .flatten()
            .any(|value| value.to_ascii_lowercase().contains(&query))
        });
    }

    sessions.sort_by(|left, right| {
        right
            .last_active_at
            .unwrap_or(0)
            .cmp(&left.last_active_at.unwrap_or(0))
            .then_with(|| {
                right
                    .created_at
                    .unwrap_or(0)
                    .cmp(&left.created_at.unwrap_or(0))
            })
            .then_with(|| left.source_path.cmp(&right.source_path))
    });
    sessions.truncate(MAX_SESSIONS_PER_CALL);
    sessions
}

/// Call the plugin's `listSessions({ limit, query })` and normalize the rows.
pub fn scan_agent_sessions(
    agent: &AgentManifest,
    limit: usize,
    query: Option<&str>,
) -> Result<Vec<SessionMeta>, String> {
    scan_agent_sessions_with_plugins(agent, limit, query, None)
}

/// [`scan_agent_sessions`] with an optional plugin manager so a bound
/// `SourceReader` serves the agent's directory roots.
pub fn scan_agent_sessions_with_plugins(
    agent: &AgentManifest,
    limit: usize,
    query: Option<&str>,
    plugins: Option<&PluginManagerState>,
) -> Result<Vec<SessionMeta>, String> {
    require_sessions(agent)?;
    let input = json!({
        "limit": limit.clamp(1, MAX_SESSIONS_PER_CALL),
        "query": query.unwrap_or("").trim(),
    });
    let Some(value) =
        call_session_function(agent, plugins, "listSessions", &input, sandbox::CALL_LIMIT)?
    else {
        return Err(format!(
            "Agent CLI '{}' declares sessions but does not export listSessions",
            agent.id
        ));
    };
    let records: Vec<AgentSessionMetaRecord> = serde_json::from_value(value)
        .map_err(|error| format!("Agent CLI listSessions returned invalid JSON: {error}"))?;
    Ok(map_meta_records(agent, records, query))
}

/// Call `searchSessions({ query })` when exported, otherwise fall back to
/// `listSessions` plus a host-side metadata match.
pub fn search_agent_session_matches(
    agent: &AgentManifest,
    query: &str,
) -> Result<Vec<SessionMeta>, String> {
    search_agent_session_matches_with_plugins(agent, query, None)
}

/// [`search_agent_session_matches`] with the optional plugin manager.
pub fn search_agent_session_matches_with_plugins(
    agent: &AgentManifest,
    query: &str,
    plugins: Option<&PluginManagerState>,
) -> Result<Vec<SessionMeta>, String> {
    require_sessions(agent)?;
    let input = json!({ "query": query.trim() });
    if let Some(value) =
        call_session_function(agent, plugins, "searchSessions", &input, sandbox::CALL_LIMIT)?
    {
        let records: Vec<AgentSessionMetaRecord> = serde_json::from_value(value)
            .map_err(|error| format!("Agent CLI searchSessions returned invalid JSON: {error}"))?;
        let mut sessions = map_meta_records(agent, records, None);
        sessions.truncate(MAX_SEARCH_RESULTS);
        return Ok(sessions);
    }
    let mut sessions =
        scan_agent_sessions_with_plugins(agent, MAX_SEARCH_RESULTS, Some(query), plugins)?;
    sessions.truncate(MAX_SEARCH_RESULTS);
    Ok(sessions)
}

/// Call the plugin's `loadSessionMessages({ sourcePath })`.
pub fn load_agent_session_messages(
    agent: &AgentManifest,
    source_path: &str,
) -> Result<Vec<SessionMessage>, String> {
    load_agent_session_messages_with_plugins(agent, source_path, None)
}

/// [`load_agent_session_messages`] with the optional plugin manager.
pub fn load_agent_session_messages_with_plugins(
    agent: &AgentManifest,
    source_path: &str,
    plugins: Option<&PluginManagerState>,
) -> Result<Vec<SessionMessage>, String> {
    require_sessions(agent)?;
    let input = json!({ "sourcePath": source_path });
    let Some(value) = call_session_function(
        agent,
        plugins,
        "loadSessionMessages",
        &input,
        sandbox::CALL_LIMIT,
    )?
    else {
        return Err(format!(
            "Agent CLI '{}' declares sessions but does not export loadSessionMessages",
            agent.id
        ));
    };
    let records: Vec<AgentSessionMessageRecord> = serde_json::from_value(value)
        .map_err(|error| format!("Agent CLI loadSessionMessages returned invalid JSON: {error}"))?;
    let mut messages: Vec<SessionMessage> = records
        .into_iter()
        .map(AgentSessionMessageRecord::into_message)
        .collect();
    messages.truncate(MAX_SESSION_MESSAGES);
    assign_missing_message_ids(&mut messages, &provider_id(agent));
    Ok(messages)
}

/// Collect the plugin's own usage records through the same read-only sandbox.
///
/// `since_ms` is the previous high-water mark in Unix milliseconds; a plugin
/// may ignore it and return everything, because the host ledger deduplicates
/// by record identity and fingerprint.
pub fn collect_agent_session_usage(
    agent: &AgentManifest,
    since_ms: Option<i64>,
    now_ms: i64,
) -> Result<Vec<NormalizedAgentUsageRecord>, String> {
    Ok(
        collect_agent_session_usage_paged(agent, since_ms, now_ms, None, USAGE_SYNC_TOTAL_BUDGET)?
            .records,
    )
}

/// [`collect_agent_session_usage`] with the optional plugin manager.
pub fn collect_agent_session_usage_with_plugins(
    agent: &AgentManifest,
    since_ms: Option<i64>,
    now_ms: i64,
    plugins: Option<&PluginManagerState>,
) -> Result<Vec<NormalizedAgentUsageRecord>, String> {
    Ok(collect_agent_session_usage_paged(
        agent,
        since_ms,
        now_ms,
        plugins,
        USAGE_SYNC_TOTAL_BUDGET,
    )?
    .records)
}

fn usage_budget_error(agent: &AgentManifest, total_budget: Duration) -> String {
    format!(
        "Agent CLI '{}' usage collection exceeded its {} ms budget",
        agent.id,
        total_budget.as_millis()
    )
}

fn parse_usage_cursor(value: Option<&Value>) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            if text.len() > 1024 || text.chars().any(char::is_control) {
                return Err(
                    "Agent CLI collectSessionUsage nextCursor is too long or contains control \
                     characters"
                        .to_string(),
                );
            }
            Ok(Some(text.to_string()))
        }
        Some(Value::Number(number)) => {
            if let Some(value) = number.as_i64() {
                Ok(Some(value.to_string()))
            } else if let Some(value) = number.as_u64() {
                Ok(Some(value.to_string()))
            } else {
                Err("Agent CLI collectSessionUsage nextCursor must be a string or integer"
                    .to_string())
            }
        }
        Some(_) => Err(
            "Agent CLI collectSessionUsage nextCursor must be a string or integer".to_string(),
        ),
    }
}

fn parse_usage_done(value: Option<&Value>) -> Result<Option<bool>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(done)) => Ok(Some(*done)),
        Some(_) => {
            Err("Agent CLI collectSessionUsage done must be a boolean".to_string())
        }
    }
}

fn normalize_usage_items(
    agent: &AgentManifest,
    raw_items: Vec<Value>,
) -> Vec<NormalizedAgentUsageRecord> {
    let mut normalized = Vec::with_capacity(raw_items.len());
    let mut skipped_malformed = 0usize;
    for item in raw_items {
        match serde_json::from_value::<AgentSessionUsageRecord>(item) {
            Ok(record) => {
                if let Some(clean) = normalize_usage_record(record) {
                    normalized.push(clean);
                }
            }
            Err(_) => {
                skipped_malformed += 1;
            }
        }
    }
    if skipped_malformed > 0 {
        log::warn!(
            "Agent CLI '{}' returned {} malformed usage record(s); skipped them",
            agent.id,
            skipped_malformed
        );
    }
    normalized
}

/// Collect usage in pages while holding one reader session and one compiled
/// plugin module for the whole run.
///
/// The plugin may return either the legacy JSON array (one call, capped at
/// [`MAX_USAGE_RECORDS_PER_CALL`]) or a `{ records, nextCursor, done }` object.
/// A run that cannot finish within `total_budget`, repeats a cursor or exceeds
/// [`MAX_USAGE_PAGES_PER_RUN`] fails or reports `truncated`, so the caller
/// must not advance its incremental watermark.
pub fn collect_agent_session_usage_paged(
    agent: &AgentManifest,
    since_ms: Option<i64>,
    now_ms: i64,
    plugins: Option<&PluginManagerState>,
    total_budget: Duration,
) -> Result<AgentUsageCollection, String> {
    if !agent.session_usage_enabled() {
        return Err(format!(
            "Agent CLI '{}' does not declare enabled sessions.usage",
            agent.id
        ));
    }
    let started = Instant::now();
    let roots = host_roots(agent);
    let root_descriptors: Vec<Value> = roots
        .iter()
        .map(|root| json!({ "id": root.id, "kind": root.kind }))
        .collect();
    // One reader session (and therefore one worker) serves every page.
    let reader_handle: Option<ReaderSessionHandle> = match open_agent_reader_session(plugins, agent)? {
        Some(reader) => Some(Rc::new(RefCell::new(
            Box::new(reader) as Box<dyn SourceReaderSession>
        ))),
        None => None,
    };
    let result = sandbox::with_session_sandbox(
        &agent.entry,
        &roots,
        reader_handle.clone(),
        |runner| {
            if !runner.has_function("collectSessionUsage")? {
                return Err(format!(
                    "Agent CLI '{}' declares sessions.usage but does not export \
                     collectSessionUsage",
                    agent.id
                ));
            }
            let mut collection = AgentUsageCollection::default();
            let mut cursor: Option<String> = None;
            let mut seen_cursors = HashSet::new();
            let mut pages = 0usize;
            let mut truncated = false;
            loop {
                let remaining = total_budget.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Err(usage_budget_error(agent, total_budget));
                }
                let page_limit = USAGE_CALL_LIMIT.min(remaining);
                let input = json!({
                    "roots": &root_descriptors,
                    "sinceMs": since_ms,
                    "parserRevision": agent.session_usage_parser_revision(),
                    "nowMs": now_ms,
                    "cursor": &cursor,
                    "pageSize": DEFAULT_USAGE_PAGE_SIZE,
                });
                let Some(value) = runner.call_json("collectSessionUsage", &input, page_limit)?
                else {
                    return Err(
                        "Agent CLI collectSessionUsage did not return a value".to_string()
                    );
                };
                pages += 1;
                match value {
                    Value::Array(mut raw_items) => {
                        // Legacy one-shot protocol: this reply is the whole run.
                        if raw_items.len() > MAX_USAGE_RECORDS_PER_CALL {
                            log::warn!(
                                "Agent CLI '{}' returned {} usage records; truncating to {}",
                                agent.id,
                                raw_items.len(),
                                MAX_USAGE_RECORDS_PER_CALL
                            );
                            raw_items.truncate(MAX_USAGE_RECORDS_PER_CALL);
                            truncated = true;
                        }
                        collection
                            .records
                            .extend(normalize_usage_items(agent, raw_items));
                        if started.elapsed() >= total_budget {
                            return Err(usage_budget_error(agent, total_budget));
                        }
                        break;
                    }
                    Value::Object(mut object) => {
                        let Some(records_value) = object.remove("records") else {
                            return Err(
                                "Agent CLI collectSessionUsage object response is missing a \
                                 records array"
                                    .to_string(),
                            );
                        };
                        let Value::Array(mut raw_items) = records_value else {
                            return Err(
                                "Agent CLI collectSessionUsage records must be a JSON array"
                                    .to_string(),
                            );
                        };
                        if raw_items.len() > MAX_USAGE_RECORDS_PER_CALL {
                            log::warn!(
                                "Agent CLI '{}' returned {} usage records in one page; \
                                 truncating to {}",
                                agent.id,
                                raw_items.len(),
                                MAX_USAGE_RECORDS_PER_CALL
                            );
                            raw_items.truncate(MAX_USAGE_RECORDS_PER_CALL);
                            truncated = true;
                        }
                        collection
                            .records
                            .extend(normalize_usage_items(agent, raw_items));
                        if started.elapsed() >= total_budget {
                            return Err(usage_budget_error(agent, total_budget));
                        }
                        let done = parse_usage_done(object.get("done"))?;
                        let next_cursor = parse_usage_cursor(object.get("nextCursor"))?;
                        if done == Some(true) {
                            break;
                        }
                        let Some(next_cursor) = next_cursor else {
                            if done == Some(false) {
                                return Err(
                                    "Agent CLI collectSessionUsage returned done:false without \
                                     nextCursor"
                                        .to_string(),
                                );
                            }
                            break;
                        };
                        if !seen_cursors.insert(next_cursor.clone()) {
                            return Err(format!(
                                "Agent CLI collectSessionUsage repeated cursor '{next_cursor}'"
                            ));
                        }
                        if pages >= MAX_USAGE_PAGES_PER_RUN {
                            log::warn!(
                                "Agent CLI '{}' usage collection stopped after {} pages; \
                                 the remaining records will be collected next sync",
                                agent.id,
                                pages
                            );
                            truncated = true;
                            break;
                        }
                        cursor = Some(next_cursor);
                    }
                    _ => {
                        return Err(
                            "Agent CLI collectSessionUsage must return a JSON array or object"
                                .to_string(),
                        )
                    }
                }
            }
            collection.pages = pages;
            collection.truncated = truncated;
            Ok(collection)
        },
    );
    // The JS runtime (and its host closures) is gone; release the sidecar even
    // when the plugin call failed.
    if let Some(handle) = reader_handle {
        if let Err(error) = handle.borrow_mut().shutdown() {
            log::warn!(
                "Agent CLI '{}' reader shutdown failed after usage collection: {error}",
                agent.id
            );
        }
    }
    result
}

fn clean_usage_identifier(raw: &str, max_chars: usize) -> Option<String> {
    let value = raw.trim();
    if value.is_empty()
        || value.chars().count() > max_chars
        || value.chars().any(char::is_control)
    {
        return None;
    }
    Some(value.to_string())
}

fn clean_usage_text(raw: Option<String>, max_chars: usize) -> Option<String> {
    let value = raw?.trim().to_string();
    (!value.is_empty() && value.chars().count() <= max_chars).then_some(value)
}

/// Accept a JSON string or number and normalize to a finite, non-negative
/// decimal string. `null`, booleans, negative values and non-numeric strings
/// become `None` (the Gateway then prices the row from `model_pricing`).
fn normalize_reported_cost(value: Option<Value>) -> Option<String> {
    match value? {
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            let parsed: f64 = text.parse().ok()?;
            (parsed.is_finite() && parsed >= 0.0).then(|| text.to_string())
        }
        Value::Number(number) => {
            let parsed = number.as_f64()?;
            (parsed.is_finite() && parsed >= 0.0).then(|| number.to_string())
        }
        _ => None,
    }
}

fn normalize_usage_granularity(value: Option<String>) -> String {
    match value.as_deref().map(str::trim).map(str::to_ascii_lowercase) {
        Some(granularity) if granularity == "turn" => "turn".to_string(),
        Some(granularity) if granularity == "session" => "session".to_string(),
        _ => "request".to_string(),
    }
}

fn normalize_usage_record(record: AgentSessionUsageRecord) -> Option<NormalizedAgentUsageRecord> {
    let record_id = clean_usage_identifier(&record.record_id, MAX_USAGE_RECORD_ID_CHARS)?;
    let created_at = if record.created_at >= 1_000_000_000_000 {
        record.created_at / 1000
    } else {
        record.created_at
    };
    if created_at <= 0 {
        return None;
    }
    let session_id = clean_usage_identifier(&record.session_id, MAX_USAGE_SESSION_ID_CHARS)
        .unwrap_or_else(|| record_id.clone());
    let model = clean_usage_identifier(&record.model, MAX_USAGE_MODEL_CHARS)
        .unwrap_or_else(|| "unknown".to_string());
    let mut duration_ms = record.duration_ms;
    let mut first_token_ms = record.first_token_ms;
    if let (Some(duration), Some(first)) = (duration_ms, first_token_ms) {
        if first > duration {
            first_token_ms = None;
        }
    }
    if duration_ms == Some(0) {
        // A zero duration means the plugin did not actually measure the call;
        // the first-token mark alone has no interval to belong to.
        duration_ms = None;
        first_token_ms = None;
    }
    Some(NormalizedAgentUsageRecord {
        record_id,
        session_id,
        model,
        created_at,
        input_tokens: record.input_tokens,
        output_tokens: record.output_tokens,
        cache_read_tokens: record.cache_read_tokens,
        cache_creation_tokens: record.cache_creation_tokens,
        reported_total_tokens: record.reported_total_tokens,
        reported_cost_usd: normalize_reported_cost(record.reported_cost_usd),
        granularity: normalize_usage_granularity(record.granularity),
        call_count: record.call_count,
        native_provider: clean_usage_text(record.native_provider, MAX_USAGE_PROVIDER_CHARS),
        project_path: clean_usage_text(record.project_path, MAX_USAGE_PROJECT_PATH_CHARS),
        duration_ms,
        first_token_ms,
        envelope_id: clean_usage_identifier(
            record.envelope_id.as_deref().unwrap_or_default(),
            MAX_USAGE_ENVELOPE_ID_CHARS,
        ),
    })
}

/// Find the list row that owns `source_path`, or synthesize a minimal one when
/// the plugin's list no longer contains it (the detail page must still open).
pub fn agent_session_meta_for_source(
    agent: &AgentManifest,
    source_path: &str,
) -> Result<SessionMeta, String> {
    agent_session_meta_for_source_with_plugins(agent, source_path, None)
}

/// [`agent_session_meta_for_source`] with the optional plugin manager.
pub fn agent_session_meta_for_source_with_plugins(
    agent: &AgentManifest,
    source_path: &str,
    plugins: Option<&PluginManagerState>,
) -> Result<SessionMeta, String> {
    let sessions =
        scan_agent_sessions_with_plugins(agent, MAX_SESSIONS_PER_CALL, None, plugins)?;
    if let Some(session) = sessions
        .into_iter()
        .find(|session| session.source_path == source_path)
    {
        return Ok(session);
    }
    Ok(SessionMeta {
        provider_id: provider_id(agent),
        session_id: source_path.to_string(),
        title: None,
        summary: None,
        project_dir: None,
        created_at: None,
        last_active_at: None,
        source_path: source_path.to_string(),
        resume_command: None,
        runtime_source: Some("local".to_string()),
        runtime_distro: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;
    use crate::plugins::agent_rt::{self, AgentSource};
    use crate::plugins::store;
    use crate::plugins::types::{
        InstalledPluginRecord, PluginKind, PluginReaderManifest, PluginReaderSupport,
    };
    use std::path::{Path, PathBuf};

    const SESSION_PLUGIN_JS: &str = r#"
        export function listSessions({ limit }) {
          const rows = host.sqliteQuery(
            "db",
            "SELECT id, title, payload FROM sessions ORDER BY id",
            [],
          );
          const sqlite = rows.map((row) => ({
            sessionId: row.id,
            title: row.title,
            summary: row.payload,
            sourcePath: "sqlite:" + row.id,
            lastActiveAt: 1700000000000,
            createdAt: 1690000000000,
          }));
          const files = host.listFiles("logs", "", 20);
          const jsonl = files.map((file) => ({
            sessionId: file.relPath.replace(/\.jsonl$/, ""),
            title: "JSONL " + file.relPath,
            sourcePath: "jsonl:" + file.relPath,
            lastActiveAt: file.modifiedMs,
          }));
          return sqlite.concat(jsonl).slice(0, limit);
        }

        export function loadSessionMessages({ sourcePath }) {
          const path = String(sourcePath);
          if (path.startsWith("jsonl:")) {
            const text = host.readFileText("logs", path.slice("jsonl:".length), 1048576);
            return String(text)
              .split("\n")
              .filter((line) => line.trim())
              .map((line) => JSON.parse(line));
          }
          const id = path.slice("sqlite:".length);
          const rows = host.sqliteQuery(
            "db",
            "SELECT id, title, payload FROM sessions WHERE id = ?",
            [id],
          );
          return rows.map((row) => ({
            role: "user",
            content: row.title + " / " + row.payload,
          }));
        }

        export function blobRows() {
          return host.sqliteQuery(
            "db",
            "SELECT id, payload AS body FROM sessions ORDER BY id",
            [],
          );
        }
        export function deleteRows() {
          return host.sqliteQuery("db", "DELETE FROM sessions", []);
        }
        export function insertRow() {
          return host.sqliteQuery(
            "db",
            "INSERT INTO sessions VALUES ('x', 'x', 'x')",
            [],
          );
        }
        export function semicolon() {
          return host.sqliteQuery(
            "db",
            "SELECT id FROM sessions; SELECT id FROM sessions",
            [],
          );
        }
        export function escapeList() {
          return host.listFiles("logs", "../", 10);
        }
        export function escapeRead() {
          return host.readFileText("logs", "../secret.txt", 100);
        }
        export function missingFile() {
          return { text: host.readFileText("logs", "missing.jsonl", 100) };
        }
    "#;

    /// Usage rows come from both root kinds: a SQLite table and JSONL files.
    const USAGE_PLUGIN_JS: &str = r#"
        export function collectSessionUsage({ roots, sinceMs, parserRevision, nowMs }) {
          const rows = host.sqliteQuery(
            "db",
            "SELECT id, session_id, model, created_at, input_tokens, output_tokens, cost FROM usage ORDER BY id",
            [],
          );
          const files = host.listFiles("logs", "", 100);
          const fromFiles = [];
          for (const file of files) {
            const text = host.readFileText("logs", file.relPath, 1048576);
            for (const line of String(text).split("\n")) {
              if (!line.trim()) continue;
              fromFiles.push(JSON.parse(line));
            }
          }
          const sqlite = rows.map((row) => ({
            recordId: "db-" + row.id,
            sessionId: row.session_id,
            model: row.model,
            createdAt: row.created_at,
            inputTokens: row.input_tokens,
            outputTokens: row.output_tokens,
            reportedCostUsd: row.cost,
          }));
          const since = sinceMs === null || sinceMs === undefined ? "none" : sinceMs;
          return sqlite.concat(fromFiles).map((row) => ({
            ...row,
            nativeProvider:
              "rev-" + parserRevision + "-roots-" + roots.length +
              "-since-" + since + "-now-" + nowMs,
          }));
        }
    "#;

    const USAGE_BULK_PLUGIN_JS: &str = r#"
        export function collectSessionUsage() {
          const out = [];
          for (let index = 0; index < 5005; index += 1) {
            out.push({
              recordId: "bulk-" + index,
              sessionId: "bulk-session",
              model: "bulk-model",
              createdAt: 1700000000,
              inputTokens: 1,
              outputTokens: 1,
            });
          }
          return out;
        }
    "#;

    fn usage_agent(
        home: &Path,
        entry_source: &str,
        parser_revision: u32,
    ) -> AgentManifest {
        let package = home.join("usage-package");
        std::fs::create_dir_all(&package).unwrap();
        let entry = package.join("agent.js");
        std::fs::write(&entry, entry_source).unwrap();
        let value = serde_json::json!({
            "id": "demo_usage",
            "name": "Demo Usage",
            "config": "~/.demo-usage/config.json",
            "sessions": {
                "readOnly": true,
                "roots": [
                    { "id": "db", "kind": "sqlite", "path": "~/.demo-usage/sessions.db" },
                    {
                        "id": "logs",
                        "kind": "dir",
                        "path": "~/.demo-usage/logs",
                        "extensions": ["jsonl"]
                    }
                ],
                "usage": { "enabled": true, "parserRevision": parser_revision }
            }
        });
        agent_rt::manifest_from_agent_value(
            &package,
            &entry,
            &value,
            home,
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .expect("usage agent manifest")
    }

    fn usage_fixture_home(home: &Path) {
        let root = home.join(".demo-usage");
        std::fs::create_dir_all(root.join("logs")).unwrap();
        {
            let connection = rusqlite::Connection::open(root.join("sessions.db")).unwrap();
            connection
                .execute_batch("CREATE TABLE usage (id TEXT PRIMARY KEY, session_id TEXT, model TEXT, created_at INTEGER, input_tokens INTEGER, output_tokens INTEGER, cost REAL);")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO usage VALUES ('1', 's1', 'db-model', 1700000000000, 100, 50, 0.25)",
                    [],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO usage VALUES ('2', 's2', '', 1700000100, 10, 5, NULL)",
                    [],
                )
                .unwrap();
        }
        let long_id = "x".repeat(300);
        let rows = [
            r#"{"recordId":"dir-1","sessionId":"","model":"","createdAt":1700000200,"reportedCostUsd":"0.5","granularity":"turn","envelopeId":"env-1","durationMs":1000,"firstTokenMs":400}"#.to_string(),
            r#"{"recordId":"","createdAt":1700000300}"#.to_string(),
            format!(r#"{{"recordId":"{long_id}","createdAt":1700000301}}"#),
            "{\"recordId\":\"bad\\u0001id\",\"createdAt\":1700000302}".to_string(),
            r#"{"recordId":"dir-bad-time","createdAt":0}"#.to_string(),
            r#"{"recordId":"dir-negative-time","createdAt":-5}"#.to_string(),
            r#"{"recordId":"dir-cost-bad","createdAt":1700000400,"reportedCostUsd":"abc"}"#.to_string(),
            r#"{"recordId":"dir-cost-neg","createdAt":1700000401,"reportedCostUsd":-2}"#.to_string(),
            r#"{"recordId":"dir-granularity","createdAt":1700000500,"granularity":"bogus","durationMs":1000,"firstTokenMs":2000}"#.to_string(),
        ];
        std::fs::write(root.join("logs/usage.jsonl"), rows.join("\n") + "\n").unwrap();
    }

    #[test]
    fn collect_session_usage_normalizes_sqlite_and_directory_rows() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        usage_fixture_home(home);
        let agent = usage_agent(home, USAGE_PLUGIN_JS, 3);
        assert!(agent.sessions_info().unwrap().usage_enabled);

        let now_ms = 1_800_000_100_000;
        let records = collect_agent_session_usage(&agent, None, now_ms).unwrap();
        assert_eq!(records.len(), 6);

        let by_id = |id: &str| records.iter().find(|record| record.record_id == id).unwrap();

        let sqlite = by_id("db-1");
        assert_eq!(sqlite.created_at, 1_700_000_000, "milliseconds normalize to seconds");
        assert_eq!(sqlite.session_id, "s1");
        assert_eq!(sqlite.model, "db-model");
        assert_eq!(sqlite.input_tokens, Some(100));
        assert_eq!(sqlite.output_tokens, Some(50));
        assert_eq!(sqlite.reported_cost_usd.as_deref(), Some("0.25"));
        assert_eq!(sqlite.granularity, "request");
        assert_eq!(
            sqlite.native_provider.as_deref(),
            Some("rev-3-roots-2-since-none-now-1800000100000")
        );

        let seconds = by_id("db-2");
        assert_eq!(seconds.created_at, 1_700_000_100, "seconds stay seconds");
        assert_eq!(seconds.model, "unknown");
        assert_eq!(seconds.reported_cost_usd, None);

        let directory = by_id("dir-1");
        assert_eq!(directory.created_at, 1_700_000_200);
        assert_eq!(directory.session_id, "dir-1", "empty sessionId falls back to recordId");
        assert_eq!(directory.model, "unknown");
        assert_eq!(directory.reported_cost_usd.as_deref(), Some("0.5"));
        assert_eq!(directory.granularity, "turn");
        assert_eq!(directory.envelope_id.as_deref(), Some("env-1"));
        assert_eq!(directory.duration_ms, Some(1000));
        assert_eq!(directory.first_token_ms, Some(400));

        // Invalid record ids and timestamps never reach the ledger.
        assert!(records.iter().all(|record| record.record_id != "dir-bad-time"));
        assert!(records.iter().all(|record| record.record_id != "dir-negative-time"));
        let useless_cost = by_id("dir-cost-bad");
        assert_eq!(useless_cost.reported_cost_usd, None);
        assert_eq!(by_id("dir-cost-neg").reported_cost_usd, None);

        let normalized_granularity = by_id("dir-granularity");
        assert_eq!(normalized_granularity.granularity, "request");
        assert_eq!(
            normalized_granularity.first_token_ms, None,
            "first token later than the whole call is discarded"
        );

        // The incremental watermark and parser revision reach the plugin.
        let next = collect_agent_session_usage(&agent, Some(1_700_000_000_000), now_ms + 5000)
            .unwrap();
        assert!(next.iter().all(|record| record
            .native_provider
            .as_deref()
            .unwrap_or_default()
            .contains("since-1700000000000-now-1800000105000")));
    }

    #[test]
    fn collect_session_usage_truncates_oversized_replies() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        usage_fixture_home(home);
        let agent = usage_agent(home, USAGE_BULK_PLUGIN_JS, 1);
        let records = collect_agent_session_usage(&agent, None, 1_800_000_100_000).unwrap();
        assert_eq!(records.len(), MAX_USAGE_RECORDS_PER_CALL);
        assert_eq!(records[0].record_id, "bulk-0");
    }

    #[test]
    fn collect_session_usage_requires_the_opt_in() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fixture_home(home);
        let agent = fixture_agent(home, SESSION_PLUGIN_JS);
        assert!(!agent.sessions_info().unwrap().usage_enabled);
        let error = collect_agent_session_usage(&agent, None, 1_800_000_100_000).unwrap_err();
        assert!(error.contains("sessions.usage"), "{error}");
    }

    fn fixture_agent(home: &Path, entry_source: &str) -> AgentManifest {
        let package = home.join("package");
        std::fs::create_dir_all(&package).unwrap();
        let entry = package.join("agent.js");
        std::fs::write(&entry, entry_source).unwrap();
        let value = serde_json::json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
            "sessions": {
                "readOnly": true,
                "roots": [
                    { "id": "db", "kind": "sqlite", "path": "~/.demo/sessions.db" },
                    {
                        "id": "logs",
                        "kind": "dir",
                        "path": "~/.demo/logs",
                        "extensions": ["jsonl"]
                    }
                ]
            }
        });
        agent_rt::manifest_from_agent_value(
            &package,
            &entry,
            &value,
            home,
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .expect("agent manifest")
    }

    fn fixture_home(home: &Path) -> PathBuf {
        let root = home.join(".demo");
        std::fs::create_dir_all(root.join("logs")).unwrap();
        {
            let connection = rusqlite::Connection::open(root.join("sessions.db")).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, payload BLOB);",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO sessions (id, title, payload) VALUES (?1, ?2, ?3)",
                    rusqlite::params!["s1", "Hello", b"blob-text".as_slice()],
                )
                .unwrap();
        }
        std::fs::write(
            root.join("logs/a.jsonl"),
            "{\"role\":\"user\",\"content\":\"first\"}\n{\"role\":\"assistant\",\"content\":\"reply\"}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("logs/second.jsonl"),
            "{\"role\":\"user\",\"content\":\"the second session\"}\n",
        )
        .unwrap();
        std::fs::write(root.join("secret.txt"), "do not read").unwrap();
        root
    }

    #[test]
    fn sqlite_host_is_read_only_and_decodes_blobs() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fixture_home(home);
        let agent = fixture_agent(home, SESSION_PLUGIN_JS);
        let roots = host_roots(&agent);

        let blob_rows = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "blobRows",
            &serde_json::json!({}),
        )
        .expect("host call")
        .expect("value");
        assert_eq!(blob_rows[0]["body"], "blob-text");

        let delete_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "deleteRows",
            &serde_json::json!({}),
        )
        .expect_err("DELETE must be rejected");
        assert!(
            delete_error.contains("SELECT") || delete_error.contains("DELETE"),
            "{delete_error}"
        );

        let insert_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "insertRow",
            &serde_json::json!({}),
        )
        .expect_err("INSERT must be rejected");
        assert!(
            insert_error.contains("SELECT") || insert_error.contains("INSERT"),
            "{insert_error}"
        );

        let semicolon_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "semicolon",
            &serde_json::json!({}),
        )
        .expect_err("semicolons must be rejected");
        assert!(semicolon_error.contains("semicolon"), "{semicolon_error}");
    }

    #[test]
    fn directory_host_rejects_escapes_and_missing_files_are_null() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fixture_home(home);
        let agent = fixture_agent(home, SESSION_PLUGIN_JS);
        let roots = host_roots(&agent);

        let list_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "escapeList",
            &serde_json::json!({}),
        )
        .expect_err("listFiles must reject '..'");
        assert!(
            list_error.contains("must not contain") || list_error.contains("escapes"),
            "{list_error}"
        );

        let read_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "escapeRead",
            &serde_json::json!({}),
        )
        .expect_err("readFileText must reject '..'");
        assert!(
            read_error.contains("must not contain") || read_error.contains("escapes"),
            "{read_error}"
        );

        let missing = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "missingFile",
            &serde_json::json!({}),
        )
        .expect("missing file")
        .expect("value");
        assert_eq!(missing["text"], Value::Null);
    }

    #[test]
    fn the_builtin_antigravity_app_parses_multibyte_sessions() {
        use crate::plugins::agent_rt::ensure_and_discover_builtin_agents;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let db_dir = home.join(".gemini").join("antigravity");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join("conversation_summaries.db");
        {
            let connection = rusqlite::Connection::open(&db_path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE conversation_summaries (
                        conversation_id TEXT PRIMARY KEY,
                        title TEXT,
                        preview TEXT,
                        step_count INTEGER,
                        last_modified_time TEXT,
                        workspace_uris TEXT,
                        status TEXT,
                        source TEXT,
                        project_id TEXT,
                        agent_name TEXT,
                        parent_conversation_id TEXT,
                        nesting_depth INTEGER,
                        last_user_input_time TEXT
                    );
                    CREATE TABLE conversations_fts_content (
                        id INTEGER PRIMARY KEY,
                        c0 TEXT,
                        c1 INTEGER,
                        c2 INTEGER,
                        c3 INTEGER,
                        c4 TEXT,
                        c5 INTEGER,
                        c6 TEXT,
                        c7 INTEGER,
                        c8 TEXT,
                        c9 TEXT,
                        c10 TEXT,
                        c11 TEXT,
                        c12 TEXT,
                        c13 TEXT,
                        c14 TEXT
                    );",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO conversation_summaries (
                        conversation_id, title, preview, last_modified_time,
                        workspace_uris, source, last_user_input_time
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![
                        "中文-会话",
                        "中文会话",
                        "预览：请检查这个错误",
                        "2026-12-01 04:28:22.5768766+00:00",
                        r#"["file:///d:/GitHub/ai-toolbox"]"#,
                        "",
                        "2026-11-30 10:00:00+00:00",
                    ],
                )
                .unwrap();
            // UTF-8 byte offsets: "你好，世界。" is 18 bytes, "收到。" is 9.
            let user_body = "你好，世界。第二句";
            let agent_body = "收到。马上处理";
            assert_eq!("你好，世界。".as_bytes().len(), 18);
            assert_eq!("收到。".as_bytes().len(), 9);
            connection
                .execute(
                    "INSERT INTO conversations_fts_content (c0, c1, c8, c9, c13, c14) \
                     VALUES (?1, 0, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        "中文-会话",
                        // The App stores offsets as BLOBs; bind bytes so the
                        // host's `CAST(... AS TEXT)` path is exercised.
                        r#"[[0,0],[2,18]]"#.as_bytes().to_vec(),
                        r#"[[1,0],[3,9]]"#.as_bytes().to_vec(),
                        user_body,
                        agent_body,
                    ],
                )
                .unwrap();
        }

        let paths =
            crate::plugins::paths::PluginPaths::new(temp.path().join("app-data"));
        let discovery = ensure_and_discover_builtin_agents(&paths, &home);
        assert!(discovery.errors.is_empty());
        let agent = discovery
            .agents
            .iter()
            .find(|agent| agent.id == "antigravity_app")
            .expect("builtin App agent");

        let sessions = scan_agent_sessions(agent, 50, None).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "中文-会话");
        assert_eq!(sessions[0].title.as_deref(), Some("中文会话"));
        assert_eq!(
            sessions[0].project_dir.as_deref(),
            Some("d:/GitHub/ai-toolbox")
        );
        assert_eq!(sessions[0].last_active_at, Some(1796099302576));

        let messages =
            load_agent_session_messages(agent, "antigravity_app:中文-会话").unwrap();
        let summary: Vec<(&str, &str)> = messages
            .iter()
            .map(|message| (message.role.as_str(), message.content.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("user", "你好，世界。"),
                ("assistant", "收到。"),
                ("user", "第二句"),
                ("assistant", "马上处理"),
            ]
        );

        // Full-text search reaches the Chinese body, not just metadata.
        let matches = search_agent_session_matches(agent, "马上").unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].session_id, "中文-会话");
    }

    #[test]
    fn list_and_load_end_to_end_produce_shared_shapes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fixture_home(home);
        let agent = fixture_agent(home, SESSION_PLUGIN_JS);

        let sessions = scan_agent_sessions(&agent, 50, None).unwrap();
        // One SQLite row plus two JSONL files.
        assert_eq!(sessions.len(), 3);
        assert!(sessions
            .iter()
            .all(|session| session.provider_id == "agent:demo"));
        let sqlite = sessions
            .iter()
            .find(|session| session.source_path == "sqlite:s1")
            .expect("sqlite session");
        assert_eq!(sqlite.session_id, "s1");
        assert_eq!(sqlite.title.as_deref(), Some("Hello"));
        // The BLOB column is transparently decoded, never rendered as bytes.
        assert_eq!(sqlite.summary.as_deref(), Some("blob-text"));
        assert_eq!(sqlite.last_active_at, Some(1700000000000));

        let messages = load_agent_session_messages(&agent, "sqlite:s1").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content, "Hello / blob-text");
        assert_eq!(messages[0].id.as_deref(), Some("agent:demo-message-000000"));

        let jsonl_messages = load_agent_session_messages(&agent, "jsonl:a.jsonl").unwrap();
        assert_eq!(jsonl_messages.len(), 2);
        assert_eq!(jsonl_messages[0].content, "first");
        assert_eq!(jsonl_messages[1].role, "assistant");

        let matches = search_agent_session_matches(&agent, "second").unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].source_path, "jsonl:second.jsonl");

        let meta = agent_session_meta_for_source(&agent, "jsonl:a.jsonl").unwrap();
        assert_eq!(meta.session_id, "a");
    }

    // ---- bound SourceReader end-to-end --------------------------------------

    /// The plugin only touches the `dir` root, so every directory call proves
    /// whether the host routed it through the reader or read the disk.
    const READER_PLUGIN_JS: &str = r#"
        export function listSessions({ limit }) {
          return host.listFiles("logs", "", 20).slice(0, limit).map((file) => ({
            sessionId: file.relPath.replace(/\.jsonl$/, ""),
            title: "reader:" + file.relPath,
            sourcePath: "log:" + file.relPath,
            lastActiveAt: 1700000000000,
          }));
        }

        export function loadSessionMessages({ sourcePath }) {
          const relPath = String(sourcePath).slice("log:".length);
          const text = String(host.readFileText("logs", relPath, 1048576));
          return text
            .split("\n")
            .filter((line) => line.trim())
            .map((line) => JSON.parse(line));
        }

        export function searchSessions({ query }) {
          return listSessions({ limit: 20 }).filter(
            (session) => session.title.indexOf(String(query)) >= 0,
          );
        }

        export function collectSessionUsage() {
          const out = [];
          for (const file of host.listFiles("logs", "", 20)) {
            const text = String(host.readFileText("logs", file.relPath, 1048576));
            for (const line of text.split("\n")) {
              if (!line.trim()) continue;
              const row = JSON.parse(line);
              if (row.recordId) out.push(row);
            }
          }
          return out;
        }
    "#;

    /// Synthetic worker content. `reader-session.jsonl` is a transcript and
    /// `reader-usage.jsonl` carries usage rows; neither exists on disk.
    const READER_WORKER_JS: &str = r#"#!/usr/bin/env node
'use strict';
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const readline = require('readline');

const MODE = "__MODE__";
// One byte per started worker / discover request; the paging test uses these
// to prove the module and the sidecar are reused across pages.
fs.appendFileSync(path.join(__dirname, "reader-spawns.log"), "x");
const FILES = {
  "reader-session.jsonl": [
    '{"role":"user","content":"from reader"}',
    '{"role":"assistant","content":"reader reply"}',
  ].join("\n"),
  "reader-usage.jsonl": [
    '{"recordId":"reader-usage-1","sessionId":"reader-session","model":"reader-model","createdAt":1700000000000,"inputTokens":10,"outputTokens":5}',
  ].join("\n"),
};

function send(frame) { process.stdout.write(JSON.stringify(frame) + "\n"); }
function sendError(id, code, message) { send({ v: 1, id, error: { code, message } }); }

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  let request;
  try { request = JSON.parse(line); } catch (error) { return; }
  const { id, op, params } = request;

  if (op === "initialize") {
    send({ v: 1, id, event: "initialize", protocolVersion: 1, capabilities: ["discover", "stat", "read"] });
    return;
  }
  if (op === "discover") {
    fs.appendFileSync(path.join(__dirname, "reader-discovers.log"), "x");
    if (MODE === "permission") { sendError(id, "permission_denied", "mock denied"); return; }
    if (MODE === "slow") {
      const end = Date.now() + 5000;
      while (Date.now() < end) {}
    }
    const entries = Object.keys(FILES).map((relPath) => ({
      relPath,
      size: Buffer.byteLength(FILES[relPath]),
      mtimeNanos: 1700000000000000000,
    }));
    send({ v: 1, id, event: "discover", entries, nextCursor: null, complete: true });
    return;
  }
  if (op === "read") {
    const text = FILES[params.relPath];
    if (text === undefined) { sendError(id, "not_found", "mock missing"); return; }
    const data = Buffer.from(text, "utf8");
    send({ v: 1, id, event: "read_start", size: data.length, mtimeNanos: 1700000000000000000 });
    let seq = 0;
    for (let offset = 0; offset < data.length; offset += 1024) {
      const chunk = data.subarray(offset, Math.min(offset + 1024, data.length));
      send({ v: 1, id, event: "read_chunk", seq, offset, b64: chunk.toString("base64") });
      seq += 1;
    }
    send({
      v: 1,
      id,
      event: "read_end",
      totalBytes: data.length,
      sha256: crypto.createHash("sha256").update(data).digest("hex"),
    });
    return;
  }
  if (op === "shutdown") {
    send({ v: 1, id, event: "shutdown" });
    setTimeout(() => process.exit(0), 5);
  }
});
"#;

    fn node_program() -> PathBuf {
        crate::coding::cli_resolver::resolve_local_cli_by_name("node")
            .map(|program| program.path)
            .expect("reader tests require Node.js on PATH")
    }

    struct ReaderFixture {
        _home: tempfile::TempDir,
        _app: tempfile::TempDir,
        agent: AgentManifest,
        manager: crate::plugins::PluginManagerState,
        plugin_id: String,
        reader_package: PathBuf,
    }

    fn reader_fixture(mode: &str) -> ReaderFixture {
        reader_fixture_with_plugin(mode, READER_PLUGIN_JS)
    }

    fn reader_fixture_with_plugin(mode: &str, plugin_source: &str) -> ReaderFixture {
        use crate::plugins::types::{
            InstalledPluginRecord, PluginKind, PluginReaderManifest, PluginReaderSupport,
            PluginSettings,
        };

        let home = tempfile::tempdir().unwrap();
        let app = tempfile::tempdir().unwrap();

        // A real transcript on disk. It must never be served once a reader is
        // bound, so every assertion below would fail if the host fell back.
        let disk_logs = home.path().join(".demo-reader/logs");
        std::fs::create_dir_all(&disk_logs).unwrap();
        std::fs::write(
            disk_logs.join("disk.jsonl"),
            "{\"role\":\"user\",\"content\":\"from disk\"}\n",
        )
        .unwrap();

        let package = home.path().join("agent-package");
        std::fs::create_dir_all(&package).unwrap();
        let entry = package.join("agent.js");
        std::fs::write(&entry, plugin_source).unwrap();
        let value = serde_json::json!({
            "id": "demo_reader",
            "name": "Demo Reader",
            "config": "~/.demo-reader/config.json",
            "sessions": {
                "readOnly": true,
                "roots": [{
                    "id": "logs",
                    "kind": "dir",
                    "path": "~/.demo-reader/logs",
                    "extensions": ["jsonl"]
                }],
                "usage": { "enabled": true, "parserRevision": 1 }
            }
        });
        let agent = agent_rt::manifest_from_agent_value(
            &package,
            &entry,
            &value,
            home.path(),
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .expect("reader agent manifest");

        let reader_package = app.path().join("reader-package");
        std::fs::create_dir_all(&reader_package).unwrap();
        std::fs::write(
            reader_package.join("worker.js"),
            READER_WORKER_JS.replace("__MODE__", mode),
        )
        .unwrap();
        std::fs::write(
            reader_package.join("package.json"),
            r#"{"name":"reader-test","version":"1.0.0"}"#,
        )
        .unwrap();

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut settings = PluginSettings::default();
        settings
            .reader_runtimes
            .insert("node".to_string(), node_program().to_string_lossy().to_string());
        store::save_plugin_settings(&db, &settings).unwrap();

        let plugin_id = "reader-test".to_string();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: plugin_id.clone(),
                spec: plugin_id.clone(),
                package_name: "reader-test".to_string(),
                display_name: "Reader Test".to_string(),
                version: "1.0.0".to_string(),
                kind: PluginKind::Extension,
                enabled: true,
                source_type: "local".to_string(),
                local_path: reader_package.to_string_lossy().to_string(),
                readers: vec![PluginReaderManifest {
                    id: "mock".to_string(),
                    protocol_version: 1,
                    runtime: "node".to_string(),
                    entry: "worker.js".to_string(),
                    capabilities: vec!["discover".to_string()],
                    supports: vec![PluginReaderSupport {
                        source_kind: "transcript".to_string(),
                        tools: vec![agent.cli_key()],
                    }],
                }],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let manager = crate::plugins::PluginManager::new(db, app.path().join("appdata"));
        ReaderFixture {
            _home: home,
            _app: app,
            agent,
            manager,
            plugin_id,
            reader_package,
        }
    }

    #[test]
    fn enabled_reader_serves_listing_messages_search_and_usage() {
        let fixture = reader_fixture("normal");

        let sessions = scan_agent_sessions_with_plugins(
            &fixture.agent,
            50,
            None,
            Some(&fixture.manager),
        )
        .unwrap();
        let paths: Vec<&str> = sessions
            .iter()
            .map(|session| session.source_path.as_str())
            .collect();
        assert_eq!(
            paths,
            vec!["log:reader-session.jsonl", "log:reader-usage.jsonl"],
            "reader discovery replaces the disk listing"
        );
        assert!(
            sessions.iter().all(|session| session.source_path != "log:disk.jsonl"),
            "the native disk file must never appear"
        );
        assert_eq!(sessions[0].last_active_at, Some(1_700_000_000_000));

        let messages = load_agent_session_messages_with_plugins(
            &fixture.agent,
            "log:reader-session.jsonl",
            Some(&fixture.manager),
        )
        .unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content, "from reader");
        assert_eq!(messages[1].content, "reader reply");

        let matches = search_agent_session_matches_with_plugins(
            &fixture.agent,
            "reader-session",
            Some(&fixture.manager),
        )
        .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].source_path, "log:reader-session.jsonl");

        let meta = agent_session_meta_for_source_with_plugins(
            &fixture.agent,
            "log:reader-session.jsonl",
            Some(&fixture.manager),
        )
        .unwrap();
        assert_eq!(meta.session_id, "reader-session");

        let records = collect_agent_session_usage_with_plugins(
            &fixture.agent,
            None,
            1_800_000_000_000,
            Some(&fixture.manager),
        )
        .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].record_id, "reader-usage-1");
        assert_eq!(records[0].model, "reader-model");
        assert_eq!(records[0].input_tokens, Some(10));

        // Sessions are released when the call ends; no worker stays behind.
        assert_eq!(fixture.manager.readers().active_job_count(), 0);
    }

    #[test]
    fn disabling_the_reader_plugin_restores_native_disk_reads() {
        let fixture = reader_fixture("normal");
        // The plugin switch is the routing source of truth: turning it off
        // gives the agent its native sandbox file reads back.
        store::set_plugin_enabled(fixture.manager.db(), &fixture.plugin_id, false).unwrap();

        let sessions = scan_agent_sessions_with_plugins(
            &fixture.agent,
            50,
            None,
            Some(&fixture.manager),
        )
        .unwrap();
        let paths: Vec<&str> = sessions
            .iter()
            .map(|session| session.source_path.as_str())
            .collect();
        assert_eq!(paths, vec!["log:disk.jsonl"]);
    }

    #[test]
    fn a_slow_reader_is_cut_off_by_the_session_call_deadline() {
        let fixture = reader_fixture("slow");
        let started = Instant::now();
        let error = scan_agent_sessions_with_plugins(
            &fixture.agent,
            50,
            None,
            Some(&fixture.manager),
        )
        .unwrap_err();
        assert!(
            error.contains("deadline"),
            "the caller budget must abort the blocked reader: {error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "the slow reader must not wait for its own 60 s idle timeout"
        );
    }

    #[test]
    fn reader_errors_fail_the_call_and_never_read_native_files() {
        let fixture = reader_fixture("permission");

        let error = scan_agent_sessions_with_plugins(
            &fixture.agent,
            50,
            None,
            Some(&fixture.manager),
        )
        .unwrap_err();
        assert!(
            error.contains("permission_denied"),
            "reader failures must propagate: {error}"
        );

        let error = collect_agent_session_usage_with_plugins(
            &fixture.agent,
            None,
            1_800_000_000_000,
            Some(&fixture.manager),
        )
        .unwrap_err();
        assert!(
            error.contains("permission_denied"),
            "usage collection must not fall back: {error}"
        );
    }

    #[test]
    fn active_reader_without_directory_roots_is_an_error() {
        let home = tempfile::tempdir().unwrap();
        let app = tempfile::tempdir().unwrap();
        let package = home.path().join("sqlite-package");
        std::fs::create_dir_all(&package).unwrap();
        let entry = package.join("agent.js");
        std::fs::write(&entry, SESSION_PLUGIN_JS).unwrap();
        let value = serde_json::json!({
            "id": "sqlite_only",
            "name": "SQLite Only",
            "config": "~/.sqlite-only/config.json",
            "sessions": {
                "readOnly": true,
                "roots": [{
                    "id": "db",
                    "kind": "sqlite",
                    "path": "~/.sqlite-only/sessions.db"
                }]
            }
        });
        let agent = agent_rt::manifest_from_agent_value(
            &package,
            &entry,
            &value,
            home.path(),
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .expect("sqlite agent manifest");
        let manager =
            crate::plugins::PluginManager::new(SqliteDbState::in_memory_for_test().unwrap(), app.path().join("appdata"));
        store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                id: "reader-plugin".to_string(),
                spec: "reader-plugin".to_string(),
                package_name: "reader-plugin".to_string(),
                display_name: "Reader Plugin".to_string(),
                version: "1.0.0".to_string(),
                kind: PluginKind::Extension,
                enabled: true,
                source_type: "local".to_string(),
                readers: vec![PluginReaderManifest {
                    id: "mock".to_string(),
                    protocol_version: 1,
                    runtime: "node".to_string(),
                    entry: "worker.js".to_string(),
                    capabilities: vec!["discover".to_string()],
                    supports: vec![PluginReaderSupport {
                        source_kind: "transcript".to_string(),
                        tools: vec![agent.cli_key()],
                    }],
                }],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let error = scan_agent_sessions_with_plugins(&agent, 10, None, Some(&manager)).unwrap_err();
        assert!(
            error.contains("no directory session roots"),
            "an active reader must not silently fall back: {error}"
        );
    }

    #[test]
    fn collect_usage_skips_malformed_rows_and_cleans_session_and_model_controls() {
        let home = tempfile::tempdir().unwrap();
        let package = home.path().join("dirty-usage");
        std::fs::create_dir_all(&package).unwrap();
        let entry = package.join("agent.js");
        std::fs::write(
            &entry,
            r#"
            export function collectSessionUsage() {
              return [
                { recordId: "bad-tokens", createdAt: 1700000000, inputTokens: -5 },
                { recordId: "bad-ts", createdAt: "not-a-number", inputTokens: 10 },
                {
                  recordId: "good-1",
                  sessionId: "bad\u0007session",
                  model: "bad\nmodel",
                  createdAt: 1700000001000,
                  inputTokens: 12,
                  outputTokens: 8
                }
              ];
            }
            "#,
        )
        .unwrap();
        let value = serde_json::json!({
            "id": "dirty_usage",
            "name": "Dirty Usage",
            "config": "~/.dirty/config.json",
            "sessions": {
                "readOnly": true,
                "roots": [{
                    "id": "logs",
                    "kind": "dir",
                    "path": "~/.dirty/logs",
                    "extensions": ["jsonl"]
                }],
                "usage": { "enabled": true, "parserRevision": 1 }
            }
        });
        let agent = agent_rt::manifest_from_agent_value(
            &package,
            &entry,
            &value,
            home.path(),
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .expect("agent manifest");

        let rows = collect_agent_session_usage(&agent, None, 1_800_000_000_000).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].record_id, "good-1");
        assert_eq!(rows[0].session_id, "good-1");
        assert_eq!(rows[0].model, "unknown");
        assert_eq!(rows[0].input_tokens, Some(12));
        assert_eq!(rows[0].output_tokens, Some(8));
    }

    // ---- paged usage protocol ----------------------------------------------

    const PAGED_USAGE_PLUGIN_JS: &str = r#"
        export function collectSessionUsage({ cursor, pageSize }) {
          const size = pageSize || 2000;
          const start =
            cursor === null || cursor === undefined || cursor === ""
              ? 0
              : Number(cursor);
          const total = 6000;
          const records = [];
          for (let i = start; i < Math.min(start + size, total); i += 1) {
            records.push({
              recordId: "paged-" + i,
              sessionId: "paged-session",
              model: "paged-model",
              createdAt: 1700000000,
              inputTokens: 1,
              outputTokens: 1,
            });
          }
          const next = start + size < total ? String(start + size) : null;
          return { records, nextCursor: next, done: next === null };
        }
    "#;

    const PAGED_READER_PLUGIN_JS: &str = r#"
        const initialFiles = host.listFiles("logs", "", 10);
        const moduleInitMarker = initialFiles.length;

        export function collectSessionUsage({ cursor, pageSize }) {
          const size = pageSize || 2000;
          const start =
            cursor === null || cursor === undefined || cursor === ""
              ? 0
              : Number(cursor);
          const total = 6000;
          const records = [];
          for (let i = start; i < Math.min(start + size, total); i += 1) {
            records.push({
              recordId: "page-" + i,
              sessionId: "page-session",
              model: "page-model",
              createdAt: 1700000000,
              inputTokens: 1,
              outputTokens: 1,
              nativeProvider: "module-init-" + moduleInitMarker,
            });
          }
          const next = start + size < total ? String(start + size) : null;
          return { records, nextCursor: next, done: next === null };
        }
    "#;

    fn read_log_count(path: &Path) -> usize {
        std::fs::read_to_string(path)
            .map(|text| text.matches('x').count())
            .unwrap_or(0)
    }

    #[test]
    fn paged_usage_walks_every_page_and_returns_all_records() {
        let temp = tempfile::tempdir().unwrap();
        let agent = usage_agent(temp.path(), PAGED_USAGE_PLUGIN_JS, 1);
        let collection = collect_agent_session_usage_paged(
            &agent,
            None,
            1_800_000_100_000,
            None,
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(collection.pages, 3);
        assert!(!collection.truncated);
        assert_eq!(collection.records.len(), 6000);
        assert_eq!(collection.records[0].record_id, "paged-0");
        assert_eq!(collection.records[5999].record_id, "paged-5999");
    }

    #[test]
    fn paged_usage_reuses_one_module_and_one_reader_worker() {
        let fixture = reader_fixture_with_plugin("normal", PAGED_READER_PLUGIN_JS);
        let collection = collect_agent_session_usage_paged(
            &fixture.agent,
            None,
            1_800_000_100_000,
            Some(&fixture.manager),
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(collection.pages, 3);
        assert!(!collection.truncated);
        assert_eq!(collection.records.len(), 6000);
        // The worker fixture has two files; the module-level `listFiles` runs
        // exactly once, so every record saw the same marker.
        let markers: Vec<Option<String>> = collection
            .records
            .iter()
            .take(3)
            .map(|record| record.native_provider.clone())
            .collect();
        assert!(
            collection
                .records
                .iter()
                .all(|record| record.native_provider.as_deref() == Some("module-init-2")),
            "{markers:?}"
        );
        assert_eq!(
            read_log_count(&fixture.reader_package.join("reader-spawns.log")),
            1,
            "the reader worker must not restart for each page"
        );
        assert_eq!(
            read_log_count(&fixture.reader_package.join("reader-discovers.log")),
            1,
            "module-level host usage must run once, not once per page"
        );
        assert_eq!(fixture.manager.readers().active_job_count(), 0);
    }

    #[test]
    fn oversized_legacy_array_reports_truncation() {
        let temp = tempfile::tempdir().unwrap();
        let agent = usage_agent(temp.path(), USAGE_BULK_PLUGIN_JS, 1);
        let collection = collect_agent_session_usage_paged(
            &agent,
            None,
            1_800_000_100_000,
            None,
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(collection.pages, 1);
        assert!(collection.truncated);
        assert_eq!(collection.records.len(), MAX_USAGE_RECORDS_PER_CALL);
    }

    #[test]
    fn oversized_object_page_reports_truncation() {
        let temp = tempfile::tempdir().unwrap();
        let agent = usage_agent(
            temp.path(),
            r#"
            export function collectSessionUsage() {
              const records = [];
              for (let i = 0; i < 5005; i += 1) {
                records.push({ recordId: "over-" + i, createdAt: 1700000000 });
              }
              return { records, done: true };
            }
            "#,
            1,
        );
        let collection = collect_agent_session_usage_paged(
            &agent,
            None,
            1_800_000_100_000,
            None,
            Duration::from_secs(60),
        )
        .unwrap();
        assert!(collection.truncated);
        assert_eq!(collection.records.len(), MAX_USAGE_RECORDS_PER_CALL);
    }

    #[test]
    fn done_false_without_a_cursor_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let agent = usage_agent(
            temp.path(),
            r#"
            export function collectSessionUsage() {
              return { records: [], done: false };
            }
            "#,
            1,
        );
        let error =
            collect_agent_session_usage_paged(&agent, None, 1_800_000_000_000, None, Duration::from_secs(60))
                .unwrap_err();
        assert!(error.contains("nextCursor"), "{error}");
    }

    #[test]
    fn a_repeated_cursor_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let agent = usage_agent(
            temp.path(),
            r#"
            export function collectSessionUsage() {
              return { records: [], nextCursor: "same", done: false };
            }
            "#,
            1,
        );
        let error =
            collect_agent_session_usage_paged(&agent, None, 1_800_000_000_000, None, Duration::from_secs(60))
                .unwrap_err();
        assert!(error.contains("repeated cursor"), "{error}");
    }

    #[test]
    fn an_exhausted_budget_fails_before_the_first_page() {
        let temp = tempfile::tempdir().unwrap();
        let agent = usage_agent(temp.path(), PAGED_USAGE_PLUGIN_JS, 1);
        let error = collect_agent_session_usage_paged(
            &agent,
            None,
            1_800_000_000_000,
            None,
            Duration::ZERO,
        )
        .unwrap_err();
        assert!(error.contains("budget"), "{error}");
    }

    #[test]
    fn an_object_without_records_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let agent = usage_agent(
            temp.path(),
            r#"
            export function collectSessionUsage() {
              return { done: true };
            }
            "#,
            1,
        );
        let error =
            collect_agent_session_usage_paged(&agent, None, 1_800_000_000_000, None, Duration::from_secs(60))
                .unwrap_err();
        assert!(error.contains("records"), "{error}");
    }
}
