use super::parsers::{
    bounded_session_first_token_ms, json_millis, native_record, native_session_duration_ms,
    number, read_jsonl, reported_cost, string, timestamp, ParsedSession,
};
use super::{
    GatewaySessionUsageImportResult, GatewayUsageTool, ImportedRecord, SessionUsageGranularity,
    SessionUsageRecord, SourceState, SqliteDbState, TokenUsage,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Grok ≥ 0.2 writes one log per install at `~/.grok/logs/unified.jsonl`.
///
/// Each `shell.turn.inference_done` event is one model call with its own token
/// counts; the older `sessions/**/updates.jsonl` mirror simply does not exist
/// on current installs, which is why the importer used to see no Grok usage.
pub(super) fn is_unified_log(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()) == Some("unified.jsonl")
}

fn is_host_usage_file(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()) == Some(HOST_USAGE_FILE_NAME)
}

/// Grok Build 2.0 keeps per-agent session usage in
/// `<grok home>/{agent-host,agent-host-daemon}/sessions/<id>/usage.json`.
pub(super) fn host_session_roots(grok_home: &Path) -> Vec<PathBuf> {
    HOST_STORAGE_ROOTS
        .iter()
        .map(|name| grok_home.join(name).join("sessions"))
        .collect()
}

pub(super) fn parse(path: &Path, fallback: i64) -> Result<ParsedSession, String> {
    if is_unified_log(path) {
        return parse_unified_log(path, fallback);
    }
    if is_host_usage_file(path) {
        return parse_host_usage_file(path);
    }
    let mut records = BTreeMap::new();
    let pending = read_jsonl(path, |_, value| {
        if value.get("method").and_then(Value::as_str) != Some("_x.ai/session/update") {
            return;
        }
        let Some(update) = value.pointer("/params/update") else {
            return;
        };
        if update.get("sessionUpdate").and_then(Value::as_str) != Some("turn_completed") {
            return;
        }
        let Some(totals) = update.get("usage") else {
            return;
        };
        let Some(session) = string(&value, &["/params/sessionId"]) else {
            return;
        };
        let Some(prompt) = string(update, &["/prompt_id", "/promptId"]) else {
            return;
        };
        let mut add = |model: &str, raw: &Value| {
            let input = number(raw, &["inputTokens"]);
            let cached = number(raw, &["cachedReadTokens", "cacheReadInputTokens"]).min(input);
            let created = number(raw, &["cacheCreationTokens", "cacheCreationInputTokens"])
                .min(input.saturating_sub(cached));
            let usage = TokenUsage {
                input_tokens: Some(input.saturating_sub(cached).saturating_sub(created)),
                output_tokens: Some(number(raw, &["outputTokens"])),
                cache_read_tokens: Some(cached),
                cache_creation_tokens: Some(created),
                ..Default::default()
            };
            if usage.total_tokens().is_none()
                && raw.get("modelCalls").and_then(Value::as_u64).unwrap_or(0) == 0
            {
                return;
            }
            let mut record = native_record(
                GatewayUsageTool::Grok,
                &session,
                &format!("prompt:{prompt}:{model}"),
                Some(model.into()),
                usage,
                timestamp(&value).unwrap_or(fallback),
            );
            record.metadata.granularity = SessionUsageGranularity::Turn;
            record.metadata.call_count = raw.get("modelCalls").and_then(Value::as_u64);
            record.metadata.reported_total_tokens = raw.get("totalTokens").and_then(Value::as_u64);
            record.metadata.incomplete = totals
                .get("usageIsIncomplete")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || raw
                    .get("usageIsIncomplete")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            record.metadata.native_provider = string(raw, &["/provider"]);
            if !record.metadata.incomplete
                && raw.get("costIsPartial").and_then(Value::as_bool) != Some(true)
            {
                record.reported_cost_usd = reported_cost(
                    raw.get("costUSD").or_else(|| raw.get("costUsd")),
                )
                .or_else(|| {
                    raw.get("costUsdTicks")
                        .and_then(Value::as_i64)
                        .filter(|ticks| *ticks > 0)
                        .map(|ticks| rust_decimal::Decimal::new(ticks, 10).to_string())
                });
            }
            if record.reported_cost_usd.is_some() {
                record.metadata.cost_source = Some("reported".into());
            }
            records.insert(record.request_id.clone(), record);
        };
        if let Some(models) = totals
            .get("modelUsage")
            .and_then(Value::as_object)
            .filter(|models| !models.is_empty())
        {
            for (model, usage) in models {
                add(model, usage);
            }
        } else {
            add("unknown", totals);
        }
    })?;
    Ok(ParsedSession {
        records: records.into_values().collect(),
        pending,
        ..Default::default()
    })
}

/// One record per `shell.turn.inference_done` event.
///
/// `prompt_tokens` includes the cached prompt and `completion_tokens` includes
/// reasoning, so the importer's fresh/cached split is derived here. Events
/// without any token key are skipped: old log lines only carry timing.
fn usable_grok_model(model: &str) -> Option<String> {
    let trimmed = model.trim();
    (!trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("unknown")
        && !trimmed.eq_ignore_ascii_case("custom"))
        .then(|| trimmed.to_string())
}

fn parse_unified_log(path: &Path, _fallback: i64) -> Result<ParsedSession, String> {
    let mut records = BTreeMap::new();
    // `session created` events carry the session's working directory and
    // initial model; the per-turn `inference_done` events do not. Map both by
    // session so a log holding several sessions never borrows another
    // session's project or model.
    let mut projects = HashMap::<String, String>::new();
    let mut models = HashMap::<String, String>::new();
    let pending = read_jsonl(path, |_, value| {
        match value.get("msg").and_then(Value::as_str) {
            Some("session created") => {
                let Some(session) = string(&value, &["/sid"]) else {
                    return;
                };
                if let Some(cwd) = string(&value, &["/ctx/cwd"]) {
                    projects.insert(session.clone(), cwd);
                }
                if let Some(model) = string(
                    &value,
                    &[
                        "/ctx/model",
                        "/ctx/model_id",
                        "/ctx/modelId",
                        "/ctx/model_name",
                    ],
                )
                .and_then(|model| usable_grok_model(&model))
                {
                    models.insert(session, model);
                }
                return;
            }
            Some("model changed" | "model_changed") => {
                let Some(session) = string(&value, &["/sid"]) else {
                    return;
                };
                match string(
                    &value,
                    &[
                        "/ctx/model",
                        "/ctx/model_id",
                        "/ctx/modelId",
                        "/ctx/model_name",
                    ],
                )
                .and_then(|model| usable_grok_model(&model))
                {
                    Some(model) => {
                        models.insert(session, model);
                    }
                    None => {
                        models.remove(&session);
                    }
                }
                return;
            }
            Some("shell.turn.inference_done") => {}
            _ => return,
        }
        let Some(ctx) = value.get("ctx").filter(|ctx| ctx.is_object()) else {
            return;
        };
        let Some(session) = string(&value, &["/sid"]) else {
            return;
        };
        let turn_project = projects.get(&session).cloned();
        let turn_model = string(
            ctx,
            &["/model", "/model_id", "/modelId", "/model_name"],
        )
        .and_then(|model| usable_grok_model(&model))
        .or_else(|| models.get(&session).cloned());
        let token_keys = [
            "prompt_tokens",
            "cached_prompt_tokens",
            "completion_tokens",
            "reasoning_tokens",
        ];
        if !token_keys.iter().any(|key| ctx.get(*key).is_some()) {
            return;
        }
        let Some(created_at) = timestamp(&value) else {
            return;
        };
        let prompt = number(ctx, &["prompt_tokens"]);
        let cached = number(ctx, &["cached_prompt_tokens"]).min(prompt);
        let completion = number(ctx, &["completion_tokens"]);
        let reasoning = number(ctx, &["reasoning_tokens"]).min(completion);
        let loop_index = ctx.get("loop_index").and_then(Value::as_u64).unwrap_or(0);
        let attempts = ctx.get("attempts").and_then(Value::as_u64).unwrap_or(0);
        let usage = TokenUsage {
            input_tokens: Some(prompt.saturating_sub(cached)),
            // Reasoning is part of the completion count, not an extra bucket.
            output_tokens: Some(completion),
            cache_read_tokens: Some(cached),
            ..Default::default()
        };
        if usage.total_tokens().is_none() {
            return;
        }
        // Same composite identity as tokei: one log can hold several identical
        // counters, and re-reading the file must map them onto the same rows.
        let identity = format!(
            "inference:{created_at}:{loop_index}:{attempts}:{prompt}:{cached}:{completion}:{reasoning}"
        );
        let mut record =
            native_record(GatewayUsageTool::Grok, &session, &identity, turn_model, usage, created_at);
        // The client reports how long the model itself ran, retries excluded,
        // and native `ttft_ms` when available.
        record.duration_ms =
            json_millis(ctx.get("model_elapsed_ms")).and_then(native_session_duration_ms);
        record.first_token_ms = record.duration_ms.and_then(|duration| {
            let ttft = json_millis(ctx.get("ttft_ms")).filter(|ttft| *ttft > 0)?;
            bounded_session_first_token_ms(ttft, duration)
        });
        record.project_path = turn_project;
        record.metadata.granularity = SessionUsageGranularity::Request;
        record.metadata.call_count = Some(1);
        records.insert(record.request_id.clone(), record);
    })?;
    Ok(ParsedSession {
        records: records.into_values().collect(),
        pending,
        ..Default::default()
    })
}

// ---- Grok Build 2.0 (agent-host) usage.json ------------------------------

const HOST_USAGE_FILE_NAME: &str = "usage.json";
/// 2.0 storage root names: CLI uses `agent-host`, desktop uses `agent-host-daemon`.
const HOST_STORAGE_ROOTS: [&str; 2] = ["agent-host", "agent-host-daemon"];
/// Guard against pathological files; real `usage.json` files are tiny.
const MAX_HOST_USAGE_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// `meta.json.origin` values meaning the session was imported from an older store.
const IMPORTED_HOST_ORIGINS: [&str; 3] = ["legacy-grok", "cursor-cli", "agent-host-registry"];
/// Markers left in a session directory when it was imported from an older store.
/// `grok-imported-created-at` is the source session's creation time, not the
/// import time; the import cutoff comes from `meta.json.createdAtMs`.
const HOST_IMPORT_MARKERS: [&str; 3] = [
    "grok-imported-created-at",
    "grok-imported-updated-at",
    "grok-imported-model",
];
/// Fork markers: `grok-fork`, `grok-fork-created-at`, and `/btw` side questions.
const HOST_FORK_MARKERS: [&str; 3] = ["grok-fork", "grok-fork-created-at", "grok-side-question"];
/// Sibling files that participate in the gate decision. Their existence, size
/// and mtime are fingerprinted with the cursor so a late-arriving `meta.json`
/// or marker re-evaluates a file whose own mtime did not change.
const HOST_GATE_SIBLINGS: [&str; 7] = [
    "grok-imported-created-at",
    "grok-imported-updated-at",
    "grok-imported-model",
    "grok-fork",
    "grok-fork-created-at",
    "grok-side-question",
    "meta.json",
];
/// Earliest plausible cutoff (2020-01-01). Smaller values are seconds or
/// placeholders and must not silently disable the gate.
const MIN_HOST_CUTOFF_MS: i64 = 1_577_836_800_000;
/// Let proxy rows land before the takeover guard runs (same rationale as the
/// reference importer; longer than the shared 3s session settle window).
const GROK_HOST_SETTLE_SECONDS: i64 = 60;
/// Proxy rows within ±10 minutes of a turn mean the gateway recorded that turn.
const GROK_PROXY_DEDUP_WINDOW_SECONDS: i64 = 10 * 60;

/// One model's counters for a 2.0 turn.
#[derive(Debug, Clone, Default)]
struct HostGrokCounters {
    input: u64,
    output: u64,
    cached: u64,
    cache_creation: u64,
    api_ms: u64,
    model_calls: u64,
    total_tokens: u64,
    cost_ticks: u64,
    cost_partial: bool,
    incomplete: bool,
    provider: Option<String>,
    cost_usd: Option<String>,
}

impl HostGrokCounters {
    fn is_zero(&self) -> bool {
        self.input == 0 && self.output == 0 && self.cached == 0
    }
}

struct HostGrokUsageEvent {
    created_at: i64,
    created_at_ms: i64,
    turn_key: String,
    cost_is_partial: bool,
    per_model: Vec<(String, HostGrokCounters)>,
}

/// Which turns of a 2.0 session belong to this installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostTurnGate {
    All,
    AfterMs(i64),
    SkipAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HostGateDecision {
    gate: HostTurnGate,
    /// `meta.json` exists but could not be read/parsed: skip for now without
    /// advancing the cursor so the next sync retries.
    meta_read_failed: bool,
}

pub(super) fn host_usage_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        for sessions_dir in host_sessions_dirs_for_root(root) {
            collect_host_usage_files_in(&sessions_dir, &mut files);
        }
    }
    let mut seen = HashSet::new();
    files.retain(|path| seen.insert(path.clone()));
    files
}

fn host_sessions_dirs_for_root(root: &Path) -> Vec<PathBuf> {
    let root_name = root.file_name().and_then(|name| name.to_str()).unwrap_or("");
    if root_name == "sessions" {
        if let Some(parent) = root.parent() {
            let parent_name = parent.file_name().and_then(|name| name.to_str());
            if parent_name.is_some_and(|name| HOST_STORAGE_ROOTS.contains(&name)) {
                return vec![root.to_path_buf()];
            }
            // The legacy root is `<grok home>/sessions`; 2.0 storage lives
            // beside it under the same grok home.
            return HOST_STORAGE_ROOTS
                .iter()
                .map(|name| parent.join(name).join("sessions"))
                .collect();
        }
    }
    if HOST_STORAGE_ROOTS.contains(&root_name) {
        return vec![root.join("sessions")];
    }
    if root_name == "logs" {
        if let Some(parent) = root.parent() {
            return HOST_STORAGE_ROOTS
                .iter()
                .map(|name| parent.join(name).join("sessions"))
                .collect();
        }
    }
    HOST_STORAGE_ROOTS
        .iter()
        .map(|name| root.join(name).join("sessions"))
        .collect()
}

fn collect_host_usage_files_in(sessions_dir: &Path, files: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(sessions_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            log::warn!(
                "Failed to read Grok Build 2.0 sessions directory {}: {error}",
                sessions_dir.display()
            );
            return;
        }
    };
    for entry in entries.flatten() {
        let session_dir = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&session_dir) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let usage_path = session_dir.join(HOST_USAGE_FILE_NAME);
        let Ok(usage_metadata) = fs::symlink_metadata(&usage_path) else {
            continue;
        };
        if usage_metadata.file_type().is_symlink() || !usage_metadata.is_file() {
            continue;
        }
        if usage_metadata.len() > MAX_HOST_USAGE_FILE_BYTES {
            log::warn!(
                "Skipping oversized Grok Build 2.0 usage.json: {}",
                usage_path.display()
            );
            continue;
        }
        files.push(usage_path);
    }
}

pub(super) fn sync_host_usage_files(
    db: &SqliteDbState,
    roots: &[PathBuf],
    ledger: &mut super::LazyLedger,
    now: i64,
) -> Result<GatewaySessionUsageImportResult, String> {
    let files = host_usage_files(roots);
    let parser_revision = super::parsers::revision(GatewayUsageTool::Grok);
    let mut result = GatewaySessionUsageImportResult::default();
    let mut pending_files = Vec::new();
    for path in files {
        result.scanned_files += 1;
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                result.failed_files += 1;
                log::warn!(
                    "Skipping Grok Build 2.0 session usage {}: Failed to read metadata: {error}",
                    path.display()
                );
                continue;
            }
        };
        let file_modified = super::modified_nanos(&metadata);
        let size = metadata.len();
        let session_dir = path.parent().unwrap_or(&path);
        let sibling_fingerprint = host_gate_siblings_fingerprint(session_dir);
        let source_id = format!(
            "{}:{}",
            GatewayUsageTool::Grok.as_str(),
            super::source_identity(GatewayUsageTool::Grok, &path)
        );
        let unchanged = ledger.meta(&source_id).is_some_and(|meta| {
            meta.parser_revision == parser_revision
                && meta.modified_nanos == file_modified
                && meta.size == size
                && meta.auxiliary_fingerprint.as_deref() == Some(sibling_fingerprint.as_str())
                && !meta.pending
        });
        if unchanged {
            continue;
        }
        pending_files.push((path, source_id, file_modified, size, sibling_fingerprint));
    }
    if pending_files.is_empty() {
        return Ok(result);
    }
    // Only a changed host usage file needs the unified-log coverage set; load
    // the tool's ledger states once and reuse them for every pending file.
    ledger.load_prefix(&format!("{}:", GatewayUsageTool::Grok.as_str()))?;
    let unified_sessions = unified_covered_sessions(ledger.loaded_states());
    for (path, source_id, file_modified, size, sibling_fingerprint) in pending_files {
        match sync_single_host_usage_file(
            db,
            &path,
            &source_id,
            file_modified,
            size,
            sibling_fingerprint,
            ledger,
            now,
            &unified_sessions,
        ) {
            Ok(changes) => result.merge(changes),
            Err(error) => {
                result.failed_files += 1;
                log::warn!(
                    "Skipping Grok Build 2.0 session usage {}: {error}",
                    path.display()
                );
            }
        }
    }
    Ok(result)
}

/// Sessions already accounted for by `logs/unified.jsonl` (the primary source).
/// `unified.jsonl` records use the `inference:` identity; skipping the whole
/// session avoids importing the same turns twice from `usage.json`.
fn unified_covered_sessions(states: &HashMap<String, SourceState>) -> HashSet<String> {
    let mut sessions = HashSet::new();
    for state in states.values() {
        for request_id in state.records.keys() {
            let Some(rest) = request_id.strip_prefix("SESSION:grok:") else {
                continue;
            };
            if let Some((session_id, _)) = rest.split_once(":inference:") {
                if !session_id.is_empty() {
                    sessions.insert(session_id.to_string());
                }
            }
        }
    }
    sessions
}

fn sync_single_host_usage_file(
    db: &SqliteDbState,
    file_path: &Path,
    source_id: &str,
    file_modified: u64,
    size: u64,
    sibling_fingerprint: String,
    ledger: &mut super::LazyLedger,
    now: i64,
    unified_sessions: &HashSet<String>,
) -> Result<GatewaySessionUsageImportResult, String> {
    let session_dir = file_path.parent().unwrap_or(file_path);
    let parser_revision = super::parsers::revision(GatewayUsageTool::Grok);
    let old_state = ledger.load_one(source_id)?;

    let decision = host_session_turn_gate(session_dir);
    if decision.gate == HostTurnGate::SkipAll {
        if decision.meta_read_failed {
            // meta.json is temporarily unreadable; do not advance the cursor.
            return Ok(GatewaySessionUsageImportResult::default());
        }
        let mut state = old_state;
        state.parser_revision = parser_revision;
        state.modified_nanos = file_modified;
        state.size = size;
        state.auxiliary_fingerprint = Some(sibling_fingerprint);
        state.pending = false;
        let (_state, changes) =
            super::persist_records(db, source_id, state, Vec::new(), ledger, now)?;
        return Ok(changes);
    }

    let content = fs::read_to_string(file_path)
        .map_err(|error| format!("Failed to read usage.json: {error}"))?;
    let session_dir_name = session_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown");
    let (session_id, events) = parse_host_usage_events(session_dir_name, &content)?;
    if unified_sessions.contains(&session_id) {
        // `unified.jsonl` is the primary source and already accounts for this
        // session. Advance the cursor so the file is not re-read every sync;
        // clearing imported usage removes both states together.
        let mut state = old_state;
        state.parser_revision = parser_revision;
        state.modified_nanos = file_modified;
        state.size = size;
        state.auxiliary_fingerprint = Some(sibling_fingerprint);
        state.pending = false;
        let (_state, changes) =
            super::persist_records(db, source_id, state, Vec::new(), ledger, now)?;
        return Ok(changes);
    }
    let reasoning_effort = host_session_reasoning_effort(session_dir);

    let mut state = old_state;
    state.parser_revision = parser_revision;
    state.modified_nanos = file_modified;
    state.size = size;
    state.auxiliary_fingerprint = Some(sibling_fingerprint);
    state.pending = false;

    let mut records = BTreeMap::new();
    let mut skipped = 0u64;
    let mut deferred = false;
    for event in &events {
        if let HostTurnGate::AfterMs(cutoff_ms) = decision.gate {
            if event.created_at_ms <= cutoff_ms {
                skipped += event.per_model.len() as u64;
                continue;
            }
        }
        if event.created_at > now - GROK_HOST_SETTLE_SECONDS {
            deferred = true;
            continue;
        }
        let turn_records: Vec<SessionUsageRecord> = event
            .per_model
            .iter()
            .map(|(model, counters)| {
                host_usage_record(
                    &session_id,
                    event,
                    model,
                    counters,
                    reasoning_effort.as_deref(),
                )
            })
            .collect();
        if has_recent_grok_proxy_activity(db, event.created_at)? {
            // The gateway already recorded this turn. Keep a permanent ledger
            // tombstone so a later rescan (or rollup prune) cannot re-import it.
            for record in &turn_records {
                state
                    .records
                    .entry(record.request_id.clone())
                    .or_insert_with(|| ImportedRecord {
                        fingerprint: record.fingerprint(),
                        ..Default::default()
                    });
            }
            skipped += turn_records.len() as u64;
            continue;
        }
        for record in turn_records {
            records.insert(record.request_id.clone(), record);
        }
    }
    if deferred {
        state.pending = true;
    }
    let mut records: Vec<SessionUsageRecord> = records.into_values().collect();
    super::adopt_known_records(&mut state, &mut records, ledger.loaded_states());
    let (_state, mut changes) =
        super::persist_records(db, source_id, state, records, ledger, now)?;
    changes.skipped_records += skipped;
    Ok(changes)
}

fn has_recent_grok_proxy_activity(db: &SqliteDbState, created_at: i64) -> Result<bool, String> {
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM proxy_request_logs
                 WHERE COALESCE(data_source, 'proxy') = 'proxy'
                   AND app_type = ?1
                   AND created_at BETWEEN ?2 - ?3 AND ?2 + ?3
             )",
            rusqlite::params![
                GatewayUsageTool::Grok.as_str(),
                created_at,
                GROK_PROXY_DEDUP_WINDOW_SECONDS
            ],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())
    })
}

fn host_session_turn_gate(session_dir: &Path) -> HostGateDecision {
    let is_imported = HOST_IMPORT_MARKERS
        .iter()
        .any(|marker| session_dir.join(marker).exists());
    let is_fork = HOST_FORK_MARKERS
        .iter()
        .any(|marker| session_dir.join(marker).exists());

    let meta_path = session_dir.join("meta.json");
    let (meta, meta_read_failed) = match fs::read(&meta_path) {
        Ok(raw) => match serde_json::from_slice::<Value>(&raw) {
            Ok(value) => (Some(value), false),
            Err(error) => {
                log::warn!(
                    "Failed to parse Grok Build 2.0 meta.json {}: {error}",
                    meta_path.display()
                );
                (None, true)
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => (None, false),
        Err(error) => {
            log::warn!(
                "Failed to read Grok Build 2.0 meta.json {}: {error}",
                meta_path.display()
            );
            (None, true)
        }
    };
    let meta_read_failed = meta_read_failed && meta_path.exists();
    let is_imported = is_imported
        || meta
            .as_ref()
            .and_then(|meta| meta.get("origin").and_then(Value::as_str))
            .is_some_and(|origin| IMPORTED_HOST_ORIGINS.contains(&origin));

    if !is_imported && !is_fork {
        return HostGateDecision {
            gate: if meta_read_failed {
                HostTurnGate::SkipAll
            } else {
                HostTurnGate::All
            },
            meta_read_failed,
        };
    }

    let cutoff_ms = if is_fork {
        fs::read_to_string(session_dir.join("grok-fork-created-at"))
            .ok()
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text.trim()).ok())
            .map(|date| date.timestamp_millis())
    } else {
        None
    }
    .or_else(|| meta.as_ref().and_then(host_meta_created_at_ms));

    HostGateDecision {
        gate: cutoff_ms.map_or(HostTurnGate::SkipAll, HostTurnGate::AfterMs),
        meta_read_failed,
    }
}

/// `meta.json` creation time in ms: prefer numeric `createdAtMs`, fall back to
/// RFC3339 `createdAt`. Second-scale values (< 1e11) are multiplied by 1000;
/// values below [`MIN_HOST_CUTOFF_MS`] are treated as missing.
fn host_meta_created_at_ms(meta: &Value) -> Option<i64> {
    let raw = meta
        .get("createdAtMs")
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_f64().map(|number| number as i64))
                .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        })
        .or_else(|| {
            meta.get("createdAt")
                .and_then(Value::as_str)
                .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                .map(|date| date.timestamp_millis())
        })?;
    let ms = if raw > 0 && raw < 100_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    };
    (ms >= MIN_HOST_CUTOFF_MS).then_some(ms)
}

fn host_gate_siblings_fingerprint(session_dir: &Path) -> String {
    let mut parts = Vec::with_capacity(HOST_GATE_SIBLINGS.len());
    for name in HOST_GATE_SIBLINGS {
        let path = session_dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => parts.push(format!(
                "{name}:{}:{}",
                metadata.len(),
                super::modified_nanos(&metadata)
            )),
            Err(_) => parts.push(format!("{name}:-")),
        }
    }
    parts.join("|")
}

/// `grok-session-effort` is two lines (`<model>\n<effort>`); only the effort is used.
fn host_session_reasoning_effort(session_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(session_dir.join("grok-session-effort")).ok()?;
    let effort = text.lines().nth(1)?.trim().to_ascii_lowercase();
    (!effort.is_empty()).then_some(effort)
}

fn host_json_u64(value: Option<&Value>) -> u64 {
    let from_number = |number: &serde_json::Number| {
        number.as_u64().or_else(|| {
            number
                .as_f64()
                .filter(|number| number.is_finite() && *number >= 0.0)
                .map(|number| number as u64)
        })
    };
    match value {
        Some(Value::Number(number)) => from_number(number).unwrap_or(0),
        Some(Value::String(text)) => {
            let text = text.trim();
            text.parse::<u64>()
                .ok()
                .or_else(|| {
                    text.parse::<f64>()
                        .ok()
                        .filter(|number| number.is_finite() && *number >= 0.0)
                        .map(|number| number as u64)
                })
                .unwrap_or(0)
        }
        _ => 0,
    }
}

fn host_json_bool(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(text)) => matches!(text.trim(), "true" | "1"),
        Some(Value::Number(number)) => number.as_i64() == Some(1),
        _ => false,
    }
}

fn host_json_string(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn host_turn_ended_at_ms(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::String(text) => chrono::DateTime::parse_from_rfc3339(text.trim())
            .ok()
            .map(|date| date.timestamp_millis()),
        Value::Number(number) => number.as_i64().filter(|raw| *raw > 0).map(|raw| {
            if raw >= 100_000_000_000 {
                raw
            } else {
                raw.saturating_mul(1000)
            }
        }),
        _ => None,
    }
}

fn host_counters_from_value(value: &Value) -> HostGrokCounters {
    HostGrokCounters {
        input: host_json_u64(value.get("inputTokens")),
        output: host_json_u64(value.get("outputTokens")),
        cached: host_json_u64(value.get("cachedReadTokens")),
        cache_creation: host_json_u64(value.get("cacheCreationTokens")),
        api_ms: host_json_u64(value.get("apiDurationMs")),
        model_calls: host_json_u64(value.get("modelCalls")),
        total_tokens: host_json_u64(value.get("totalTokens")),
        cost_ticks: host_json_u64(value.get("costUsdTicks")),
        cost_partial: host_json_bool(value.get("costIsPartial")),
        incomplete: host_json_bool(value.get("usageIsIncomplete")),
        provider: host_json_string(value.get("provider")),
        cost_usd: reported_cost(value.get("costUSD").or_else(|| value.get("costUsd"))),
    }
}

fn parse_host_usage_events(
    session_dir_name: &str,
    content: &str,
) -> Result<(String, Vec<HostGrokUsageEvent>), String> {
    let file: Value = serde_json::from_str(content)
        .map_err(|error| format!("Failed to parse usage.json: {error}"))?;
    let session_id = host_json_string(file.get("sessionId"))
        .unwrap_or_else(|| session_dir_name.to_string());
    let Some(turns) = file.get("turns").and_then(Value::as_array) else {
        log::warn!(
            "Grok Build 2.0 usage.json is missing the turns array (session={session_id})"
        );
        return Ok((session_id, Vec::new()));
    };
    let mut events = Vec::new();
    let mut used_fallback_keys = HashSet::new();
    for (index, turn) in turns.iter().enumerate() {
        if !turn.is_object() {
            continue;
        }
        let Some(ended_ms) = host_turn_ended_at_ms(turn.get("endedAt")) else {
            continue;
        };
        let mut per_model: Vec<(String, HostGrokCounters)> = Vec::new();
        if let Some(model_usage) = turn.get("modelUsage").and_then(Value::as_object) {
            for (model, counters) in model_usage {
                if !counters.is_object() {
                    continue;
                }
                per_model.push((model.clone(), host_counters_from_value(counters)));
            }
        }
        if per_model.is_empty() {
            per_model.push(("unknown".to_string(), host_counters_from_value(turn)));
        }
        let turn_incomplete = host_json_bool(turn.get("usageIsIncomplete"));
        for (_, counters) in &mut per_model {
            counters.incomplete |= turn_incomplete;
        }
        per_model.retain(|(_, counters)| !counters.is_zero());
        if per_model.is_empty() {
            continue;
        }
        per_model.sort_by(|left, right| left.0.cmp(&right.0));
        // Without a turnId, keep the legacy `turn{N}` key for the first turn
        // and disambiguate later duplicates with the file position.
        let turn_key = match host_json_string(turn.get("turnId")) {
            Some(turn_id) => turn_id,
            None => {
                let turn_number = host_json_u64(turn.get("turnNumber"));
                let base = format!("turn{turn_number}");
                if used_fallback_keys.insert(base.clone()) {
                    base
                } else {
                    format!("turn{turn_number}#{index}")
                }
            }
        };
        events.push(HostGrokUsageEvent {
            created_at: ended_ms.div_euclid(1000),
            created_at_ms: ended_ms,
            turn_key,
            cost_is_partial: host_json_bool(turn.get("costIsPartial")),
            per_model,
        });
    }
    Ok((session_id, events))
}

fn ticks_to_usd(ticks: u64) -> Option<String> {
    if ticks == 0 {
        return None;
    }
    i64::try_from(ticks)
        .ok()
        .map(|ticks| rust_decimal::Decimal::new(ticks, 10).to_string())
}

fn host_usage_record(
    session_id: &str,
    event: &HostGrokUsageEvent,
    model: &str,
    counters: &HostGrokCounters,
    reasoning_effort: Option<&str>,
) -> SessionUsageRecord {
    let cached = counters.cached.min(counters.input);
    let created = counters
        .cache_creation
        .min(counters.input.saturating_sub(cached));
    let usage = TokenUsage {
        input_tokens: Some(
            counters
                .input
                .saturating_sub(cached)
                .saturating_sub(created),
        ),
        output_tokens: Some(counters.output),
        cache_read_tokens: Some(cached),
        cache_creation_tokens: Some(created),
        ..Default::default()
    };
    let mut record = native_record(
        GatewayUsageTool::Grok,
        session_id,
        &format!("prompt:{}:{model}", event.turn_key),
        Some(model.to_string()),
        usage,
        event.created_at,
    );
    record.metadata.granularity = SessionUsageGranularity::Turn;
    record.metadata.call_count = (counters.model_calls > 0).then_some(counters.model_calls);
    record.metadata.reported_total_tokens =
        (counters.total_tokens > 0).then_some(counters.total_tokens);
    record.metadata.incomplete = counters.incomplete;
    record.metadata.native_provider = counters.provider.clone();
    if !record.metadata.incomplete && !(event.cost_is_partial || counters.cost_partial) {
        record.reported_cost_usd = counters
            .cost_usd
            .clone()
            .or_else(|| ticks_to_usd(counters.cost_ticks));
    }
    if record.reported_cost_usd.is_some() {
        record.metadata.cost_source = Some("reported".into());
    }
    record.duration_ms = (counters.api_ms > 0)
        .then(|| native_session_duration_ms(counters.api_ms))
        .flatten();
    record.reasoning_effort = reasoning_effort.map(str::to_string);
    record
}

fn parse_host_usage_file(path: &Path) -> Result<ParsedSession, String> {
    let session_dir = path.parent().unwrap_or(path);
    let decision = host_session_turn_gate(session_dir);
    if decision.gate == HostTurnGate::SkipAll {
        return Ok(ParsedSession::default());
    }
    let content = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let session_dir_name = session_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown");
    let (session_id, events) = parse_host_usage_events(session_dir_name, &content)?;
    let reasoning_effort = host_session_reasoning_effort(session_dir);
    let mut records = BTreeMap::new();
    for event in &events {
        if let HostTurnGate::AfterMs(cutoff_ms) = decision.gate {
            if event.created_at_ms <= cutoff_ms {
                continue;
            }
        }
        for (model, counters) in &event.per_model {
            let record = host_usage_record(
                &session_id,
                event,
                model,
                counters,
                reasoning_effort.as_deref(),
            );
            records.insert(record.request_id.clone(), record);
        }
    }
    Ok(ParsedSession {
        records: records.into_values().collect(),
        ..Default::default()
    })
}
