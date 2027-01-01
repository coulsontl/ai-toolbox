//! Background fork usage collector for Qoder run logs
//! (`<config_dir>/logs/runs/<run>/qodercli.log`).
//!
//! Qoder runs background sub-tasks such as `compact`, `prompt_suggestion`, and
//! `skill-evolution-fork` outside the main session transcript. Their per-call
//! token usage is emitted to `qodercli.log` as `fork.agent.completed` entries
//! followed by `[ForkCompletionBilling]` lines.
//!
//! Because a single machine can accumulate tens of thousands of run directories
//! totaling gigabytes of logs, this collector keeps one compact `SourceState`
//! (`<tool>:fork_runs`) with a per-run `(mtime, size)` watermark instead of
//! creating one ledger row per run directory, streams each changed log line by
//! line, and deduplicates against transcript & legacy request IDs.

use super::parsers::{bounded_session_duration_ms, native_record};
use super::qoder_cli::{normalize_token_usage, resolve_model_name};
use super::qoder_context::{ide_tool_for, QoderAppContext};
use super::{
    modified_nanos, persist_records, save_state_unchecked, GatewaySessionUsageImportResult,
    GatewayUsageTool, LazyLedger, LazyQoderContexts, LazyQoderLabels, PluginSourceReader,
    SessionUsageGranularity, SessionUsageRecord, SourceState, SqliteDbState,
    SESSION_SETTLE_SECONDS,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Maximum clock delta between `skill-evolution-fork` completion and
/// `skill_evolution_suggestions.created_at` when attributing `source_session_id`.
const SKILL_EVOLUTION_MATCH_WINDOW_MS: i64 = 15_000;

/// Maximum number of follow-up lines scanned after a multi-line
/// `[remote-chat]` header line.
const REMOTE_CHAT_SCAN_LINES: usize = 32;

/// Known session attribution assembled from transcripts, `main.sqlite`, and
/// existing database rows.
#[derive(Clone, Debug)]
pub struct SessionOwnership {
    pub tool: GatewayUsageTool,
    pub project_path: Option<String>,
    pub model: Option<String>,
}

pub(super) type SessionOwnershipMap = HashMap<String, SessionOwnership>;

/// One active `fork.agent.started` window awaiting its `fork.agent.completed`.
#[derive(Clone, Debug)]
struct ActiveForkStart {
    fork_label: String,
    session_id: Option<String>,
    model: Option<String>,
}

#[derive(Clone, Debug)]
struct ParsedForkCall {
    run_id: String,
    line_no: usize,
    fork_label: String,
    request_id: Option<String>,
    session_id: Option<String>,
    model: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    credits: Option<f64>,
    duration_ms: Option<u64>,
    completed_at_ms: i64,
    created_at: i64,
}

#[derive(Clone, Debug, Default)]
struct LastForkContext {
    fork_label: Option<String>,
    session_id: Option<String>,
    model: Option<String>,
    completed_at_ms: Option<i64>,
    created_at: Option<i64>,
}

/// Recognized Qoder log event positions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QoderLogEvent {
    ForkAgentStarted,
    ForkAgentCompleted,
    TurnStarted,
    ForkCompletionBilling,
    RemoteChat,
}

/// Strictly parsed Qoder log line: `<timestamp> <LEVEL> [context] <EVENT> [payload]`.
#[derive(Debug)]
struct ParsedQoderLogLine<'a> {
    timestamp_ms: i64,
    timestamp_secs: i64,
    event: QoderLogEvent,
    /// Content inside the optional `[session=... turn=...]` label immediately
    /// following the log level.
    context: Option<&'a str>,
    /// Text strictly after the recognized event marker.
    payload: &'a str,
}

/// Outcome of looking up an explicit `request_id` / `requestId` field.
#[derive(Debug, PartialEq, Eq)]
enum RequestIdField {
    Absent,
    Valid(String),
    Invalid,
}

/// Sync background fork usage from `<config_dir>/logs/runs/*/qodercli.log`.
///
/// The run directory scan and watermark comparison run first; the existing
/// session index, model labels and Desktop context are only loaded when at
/// least one run changed (or a revision/pending/prune condition needs work).
pub(super) fn sync_runs(
    db: &SqliteDbState,
    tool: GatewayUsageTool,
    config_dir: &Path,
    ledger: &mut LazyLedger,
    session_ownership: &mut SessionOwnershipMap,
    known_provider_request_ids: &mut HashSet<String>,
    now: i64,
    load_index: impl FnOnce(&mut SessionOwnershipMap, &mut HashSet<String>) -> Result<(), String>,
    qoder_labels: &mut LazyQoderLabels<'_>,
    transcript_reader: Option<&mut PluginSourceReader>,
    qoder_contexts: &mut LazyQoderContexts,
) -> Result<GatewaySessionUsageImportResult, String> {
    let runs_dir = config_dir.join("logs").join("runs");
    if !runs_dir.is_dir() {
        return Ok(Default::default());
    }

    let source_id = format!("{}:fork_runs", tool.as_str());
    let parser_revision = super::parsers::revision(tool);
    let old_meta = ledger.meta(&source_id).cloned().unwrap_or_default();
    let revision_changed = old_meta.parser_revision != parser_revision;
    let old_pending = old_meta.pending;

    let mut existing_runs = if revision_changed {
        BTreeMap::new()
    } else {
        old_meta.scanned_runs.clone().unwrap_or_default()
    };

    let mut discovered_runs = BTreeMap::<String, (std::path::PathBuf, u64, u64)>::new();
    let entries = fs::read_dir(&runs_dir).map_err(|error| error.to_string())?;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let run_name = entry.file_name().to_string_lossy().into_owned();
        let log_path = entry.path().join("qodercli.log");
        let Ok(metadata) = fs::metadata(&log_path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let stamp = modified_nanos(&metadata);
        let size = metadata.len();
        discovered_runs.insert(run_name, (log_path, stamp, size));
    }

    // Prune rotated/deleted run directories from the watermark map so it never
    // grows unbounded over time.
    let before_prune_len = existing_runs.len();
    existing_runs.retain(|run_id, _| discovered_runs.contains_key(run_id));
    let pruned_any = existing_runs.len() != before_prune_len;

    let mut changed_runs = Vec::new();
    for (run_id, (path, stamp, size)) in &discovered_runs {
        let unchanged = existing_runs
            .get(run_id)
            .is_some_and(|&(prev_stamp, prev_size)| prev_stamp == *stamp && prev_size == *size);
        if !unchanged {
            changed_runs.push((run_id.clone(), path.clone(), *stamp, *size));
        }
    }

    if changed_runs.is_empty() && !revision_changed && !old_pending && !pruned_any {
        return Ok(Default::default());
    }

    if let Err(error) = load_index(session_ownership, known_provider_request_ids) {
        log::warn!(
            "Failed to load existing Qoder session index for {}: {error}",
            tool.as_str()
        );
    }
    qoder_labels.ensure_loaded(tool, transcript_reader);
    qoder_contexts.ensure_loaded(tool);
    let dynamic_labels = qoder_labels.get(tool).cloned().unwrap_or_default();
    let app_context = qoder_contexts.get_or_default(tool);
    let old_state = ledger.load_one(&source_id)?;

    let mut result = GatewaySessionUsageImportResult::default();
    let mut records = BTreeMap::<String, SessionUsageRecord>::new();
    let mut pending = false;

    for (run_id, path, stamp, size) in changed_runs {
        result.scanned_files += 1;
        let parsed_calls = match parse_run_log(&path, &run_id) {
            Ok(calls) => calls,
            Err(error) => {
                result.failed_files += 1;
                log::warn!(
                    "Failed to read Qoder fork run log {}: {error}",
                    path.display()
                );
                continue;
            }
        };

        let mut run_has_unsettled = false;
        for call in parsed_calls {
            if call.created_at > now - SESSION_SETTLE_SECONDS {
                run_has_unsettled = true;
                pending = true;
                continue;
            }
            if let Some(raw_req_id) = call.request_id.as_deref() {
                if known_provider_request_ids.contains(raw_req_id)
                    || app_context.has_legacy_request(raw_req_id)
                {
                    continue;
                }
            }
            let Some(record) = build_fork_record(
                tool,
                &call,
                &dynamic_labels,
                app_context,
                session_ownership,
            ) else {
                continue;
            };
            let seen = records
                .get(&record.request_id)
                .map(|existing| existing.usage.total_tokens().unwrap_or(0));
            if seen.is_some_and(|seen| seen >= record.usage.total_tokens().unwrap_or(0)) {
                continue;
            }
            records.insert(record.request_id.clone(), record);
        }

        // Only advance the run's watermark once every call in it has settled;
        // an active run is re-scanned on the next tick until it settles.
        if !run_has_unsettled {
            existing_runs.insert(run_id, (stamp, size));
        }
    }

    let next_state = SourceState {
        cost_reconciliation_fingerprint: old_state.cost_reconciliation_fingerprint.clone(),
        cost_reconciliation_sources: old_state.cost_reconciliation_sources.clone(),
        cumulative_usage: old_state.cumulative_usage.clone(),
        parser_revision,
        modified_nanos: 0,
        size: 0,
        pending,
        records: old_state.records.clone(),
        codex_snapshots: Vec::new(),
        scanned_runs: existing_runs,
        auxiliary_fingerprint: None,
    };

    if records.is_empty() {
        // Still persist watermark advances so unchanged run directories are
        // skipped on subsequent 60-second sync ticks.
        db.with_conn(|conn| save_state_unchecked(conn, &source_id, &next_state))?;
        ledger.record_committed(&source_id, next_state);
        return Ok(result);
    }

    let (_state, changes) = persist_records(
        db,
        &source_id,
        next_state,
        records.into_values().collect(),
        ledger,
        now,
    )?;
    result.merge(changes);
    Ok(result)
}

fn build_fork_record(
    cli_tool: GatewayUsageTool,
    call: &ParsedForkCall,
    dynamic_labels: &HashMap<String, String>,
    app_context: &QoderAppContext,
    session_ownership: &SessionOwnershipMap,
) -> Option<SessionUsageRecord> {
    let usage = normalize_token_usage(
        call.input_tokens,
        call.output_tokens,
        call.cache_read_tokens,
        call.cache_creation_tokens,
    );
    let has_tokens = usage.total_tokens().unwrap_or(0) > 0;
    let has_credits = call.credits.is_some_and(|c| c > 0.0);
    if !has_tokens && !has_credits {
        return None;
    }

    let (resolved_session, target_tool, project_path) =
        resolve_fork_attribution(cli_tool, call, app_context, session_ownership);

    let identity = call
        .request_id
        .as_deref()
        .map(|rid| format!("request:{rid}"))
        .unwrap_or_else(|| format!("fork:{}:{}", call.run_id, call.line_no));

    let real_session_id = call.session_id.as_deref().or_else(|| {
        (!resolved_session.starts_with("fork:")).then_some(resolved_session.as_str())
    });
    let ownership_model = real_session_id
        .and_then(|sid| session_ownership.get(sid))
        .and_then(|owner| owner.model.as_deref())
        .filter(|model| !is_missing_model(model) && is_clean_identifier_or_model(model));
    let raw_model = call
        .model
        .as_deref()
        .filter(|model| !is_missing_model(model) && is_clean_identifier_or_model(model))
        .or(ownership_model)
        .or_else(|| {
            real_session_id
                .and_then(|sid| app_context.session_model(sid))
                .filter(|model| !is_missing_model(model) && is_clean_identifier_or_model(model))
        });
    let model = raw_model
        .map(|value| resolve_model_name(value, Some(dynamic_labels)))
        .unwrap_or_else(|| "unknown".to_string());

    // Keep `request_id` anchored on the shared edition prefix (matching
    // `qoder_cli.rs`), while `cli_key` routes the row to its attributed tool.
    let mut record = native_record(
        cli_tool,
        &resolved_session,
        &identity,
        Some(model),
        usage,
        call.created_at,
    );
    record.cli_key = target_tool;
    record.duration_ms = call.duration_ms.and_then(bounded_session_duration_ms);
    record.credits = call.credits;
    record.project_path = project_path;
    record.metadata.granularity = SessionUsageGranularity::Request;
    record.metadata.call_count = Some(1);
    record.metadata.native_provider = Some(format!("qoder_fork:{}", call.fork_label));
    Some(record)
}

fn resolve_fork_attribution(
    cli_tool: GatewayUsageTool,
    call: &ParsedForkCall,
    app_context: &QoderAppContext,
    session_ownership: &SessionOwnershipMap,
) -> (String, GatewayUsageTool, Option<String>) {
    if let Some(sid) = call.session_id.as_deref() {
        if let Some(owner) = session_ownership.get(sid) {
            let cwd = owner
                .project_path
                .clone()
                .or_else(|| app_context.session_cwd(sid).map(str::to_string));
            return (sid.to_string(), owner.tool, cwd);
        }
        if app_context.is_app_session(sid) {
            return (
                sid.to_string(),
                ide_tool_for(cli_tool),
                app_context.session_cwd(sid).map(str::to_string),
            );
        }
        return (sid.to_string(), cli_tool, None);
    }

    if call.fork_label == "skill-evolution-fork" {
        if let Some(source_sid) = app_context
            .match_skill_evolution_session(call.completed_at_ms, SKILL_EVOLUTION_MATCH_WINDOW_MS)
        {
            let (target_tool, cwd) = session_ownership
                .get(source_sid)
                .map(|owner| {
                    (
                        owner.tool,
                        owner
                            .project_path
                            .clone()
                            .or_else(|| app_context.session_cwd(source_sid).map(str::to_string)),
                    )
                })
                .unwrap_or_else(|| {
                    (
                        ide_tool_for(cli_tool),
                        app_context.session_cwd(source_sid).map(str::to_string),
                    )
                });
            return (source_sid.to_string(), target_tool, cwd);
        }
        // `skill-evolution-fork` is triggered by Qoder Desktop's skill
        // evolution workflow; if a `main.sqlite` store exists on this machine,
        // attribute unmatched completions to Desktop rather than CLI.
        let fallback_tool = if app_context.has_main_database {
            ide_tool_for(cli_tool)
        } else {
            cli_tool
        };
        return (format!("fork:{}", call.run_id), fallback_tool, None);
    }

    (format!("fork:{}", call.run_id), cli_tool, None)
}

/// Stream-parse one `qodercli.log` file, extracting background fork usage calls
/// while deduplicating `fork.agent.completed` and `[ForkCompletionBilling]` rows
/// that describe the same provider `request_id`.
fn parse_run_log(path: &Path, run_id: &str) -> Result<Vec<ParsedForkCall>, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    parse_run_log_from_reader(Box::new(BufReader::new(file)), run_id)
}

fn parse_run_log_from_reader(
    mut reader: Box<dyn BufRead>,
    run_id: &str,
) -> Result<Vec<ParsedForkCall>, String> {
    let mut calls = Vec::<ParsedForkCall>::new();
    let mut by_request_id = HashMap::<String, usize>::new();
    let mut last_ctx = LastForkContext::default();
    let mut turn_models_by_session = HashMap::<String, String>::new();
    let mut active_forks = Vec::<ActiveForkStart>::new();
    let mut remote_chat_remaining = 0usize;
    let mut remote_chat_depth = 0i32;
    let mut line_buf = String::new();
    let mut line_no = 0usize;

    loop {
        line_buf.clear();
        let bytes = reader
            .read_line(&mut line_buf)
            .map_err(|error| error.to_string())?;
        if bytes == 0 {
            break;
        }
        line_no += 1;

        // Continuation lines of a multi-line `[remote-chat]` JS object dump.
        // Only lines without an RFC3339 timestamp prefix are accepted; the
        // next timestamped log line ends the scan immediately.
        if remote_chat_remaining > 0 {
            if !starts_with_rfc3339_timestamp(&line_buf) {
                if let Some(model_key) = extract_remote_chat_model_key(&line_buf) {
                    record_active_fork_model(&mut active_forks, model_key);
                }
                remote_chat_remaining -= 1;
                remote_chat_depth += brace_depth_delta(&line_buf);
                if line_buf.contains('}') && remote_chat_depth <= 0 {
                    remote_chat_remaining = 0;
                }
                continue;
            }
            remote_chat_remaining = 0;
        }

        // Strictly require a real Qoder header and a recognized event at the
        // start of the log message. Nested log text captured inside
        // `hook.started` / `tool_response` payloads is never treated as an
        // event.
        let Some(parsed) = parse_qoder_log_line(&line_buf) else {
            continue;
        };

        let mut fields = parsed.context.map(parse_kv_fields).unwrap_or_default();
        fields.extend(parse_kv_fields(parsed.payload));
        let completed_at_ms = parsed.timestamp_ms;
        let created_at = parsed.timestamp_secs;

        match parsed.event {
            QoderLogEvent::RemoteChat => {
                if let Some(model_key) = extract_remote_chat_model_key(parsed.payload) {
                    record_active_fork_model(&mut active_forks, model_key);
                }
                let depth = brace_depth_delta(parsed.payload);
                if depth > 0 || !parsed.payload.contains('}') {
                    remote_chat_remaining = REMOTE_CHAT_SCAN_LINES;
                    remote_chat_depth = depth.max(0);
                }
            }
            QoderLogEvent::ForkAgentStarted => {
                let fork_label = first_field(&fields, &["fork_label", "forkLabel", "label"])
                    .unwrap_or_else(|| "fork".to_string());
                let session_id = first_field(&fields, &["session", "session_id", "sessionId"]);
                let model =
                    first_model_field(&fields, &["model", "model_id", "model_key", "modelKey"]);
                active_forks.push(ActiveForkStart {
                    fork_label,
                    session_id,
                    model,
                });
            }
            QoderLogEvent::TurnStarted => {
                let session_id = first_field(&fields, &["session", "session_id", "sessionId"]);
                let model =
                    first_model_field(&fields, &["model", "model_id", "model_key", "modelKey"]);
                if let (Some(session_id), Some(model)) = (session_id, model) {
                    turn_models_by_session.insert(session_id, model);
                }
            }
            QoderLogEvent::ForkAgentCompleted => {
                let request_id = match parse_request_id_field(&fields) {
                    RequestIdField::Absent => None,
                    RequestIdField::Valid(id) => Some(id),
                    // An explicitly present but malformed `request_id` must
                    // discard the event instead of falling back to a synthetic
                    // `fork:<run>:<line>` identity.
                    RequestIdField::Invalid => continue,
                };
                let fork_label = first_field(&fields, &["fork_label", "forkLabel", "label"])
                    .unwrap_or_else(|| "fork".to_string());
                let own_session_id = first_field(&fields, &["session", "session_id", "sessionId"]);
                let own_model =
                    first_model_field(&fields, &["model", "model_id", "model_key", "modelKey"]);
                let window = take_matching_fork_start(
                    &mut active_forks,
                    &fork_label,
                    own_session_id.as_deref(),
                );
                let session_id = own_session_id
                    .or_else(|| window.as_ref().and_then(|window| window.session_id.clone()));
                let model = own_model
                    .or_else(|| window.and_then(|window| window.model))
                    .or_else(|| {
                        session_id
                            .as_deref()
                            .and_then(|sid| turn_models_by_session.get(sid).cloned())
                    });
                let input_tokens = parse_u64_field(&fields, &["input_tokens", "inputTokens"]);
                let output_tokens = parse_u64_field(&fields, &["output_tokens", "outputTokens"]);
                let cache_read_tokens = parse_u64_field(
                    &fields,
                    &[
                        "cache_read_input_tokens",
                        "cache_read_tokens",
                        "cacheReadInputTokens",
                    ],
                );
                let cache_creation_tokens = parse_u64_field(
                    &fields,
                    &[
                        "cache_creation_input_tokens",
                        "cache_write_input_tokens",
                        "cacheCreationInputTokens",
                    ],
                );
                let credits = parse_credits_field(&fields, &["credits", "original_credits"]);
                let duration_ms =
                    parse_opt_u64_field(&fields, &["duration_ms", "elapsed_ms", "durationMs"]);

                last_ctx = LastForkContext {
                    fork_label: Some(fork_label.clone()),
                    session_id: session_id.clone(),
                    model: model.clone(),
                    completed_at_ms: Some(completed_at_ms),
                    created_at: Some(created_at),
                };

                let call = ParsedForkCall {
                    run_id: run_id.to_string(),
                    line_no,
                    fork_label,
                    request_id,
                    session_id,
                    model,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    credits,
                    duration_ms,
                    completed_at_ms,
                    created_at,
                };

                insert_or_merge_call(&mut calls, &mut by_request_id, call);
            }
            QoderLogEvent::ForkCompletionBilling => {
                // `[ForkCompletionBilling]` lines include per-request rows and
                // a trailing summary row. Skip summary rows (no individual
                // `request_id` or explicit aggregate markers) so we never
                // double count.
                if is_billing_summary_line(parsed.payload, &fields) {
                    continue;
                }
                let RequestIdField::Valid(request_id) = parse_request_id_field(&fields) else {
                    continue;
                };
                let fork_label = first_field(&fields, &["fork_label", "forkLabel", "label"])
                    .or_else(|| last_ctx.fork_label.clone())
                    .unwrap_or_else(|| "fork".to_string());
                let session_id = first_field(&fields, &["session", "session_id", "sessionId"])
                    .or_else(|| last_ctx.session_id.clone());
                let model =
                    first_model_field(&fields, &["model", "model_id", "model_key", "modelKey"])
                        .or_else(|| last_ctx.model.clone());
                let input_tokens = parse_u64_field(&fields, &["input_tokens", "inputTokens"]);
                let output_tokens = parse_u64_field(&fields, &["output_tokens", "outputTokens"]);
                let cache_read_tokens = parse_u64_field(
                    &fields,
                    &[
                        "cache_read_input_tokens",
                        "cache_read_tokens",
                        "cacheReadInputTokens",
                    ],
                );
                let cache_creation_tokens = parse_u64_field(
                    &fields,
                    &[
                        "cache_creation_input_tokens",
                        "cache_write_input_tokens",
                        "cacheCreationInputTokens",
                    ],
                );
                let credits = parse_credits_field(&fields, &["credits", "original_credits"]);
                let duration_ms =
                    parse_opt_u64_field(&fields, &["duration_ms", "elapsed_ms", "durationMs"]);

                let call = ParsedForkCall {
                    run_id: run_id.to_string(),
                    line_no,
                    fork_label,
                    request_id: Some(request_id),
                    session_id,
                    model,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    credits,
                    duration_ms,
                    completed_at_ms: last_ctx.completed_at_ms.unwrap_or(completed_at_ms),
                    created_at: last_ctx.created_at.unwrap_or(created_at),
                };
                insert_or_merge_call(&mut calls, &mut by_request_id, call);
            }
        }
    }

    Ok(calls)
}

/// Strictly parse a Qoder log header and recognized event position:
/// `<RFC3339-timestamp> <LEVEL> [optional [context...] label] <EVENT> [payload]`.
///
/// The event must start the log message right after `<LEVEL>` (or after the
/// single optional context label). Any other event — such as `hook.started`
/// or `tool_response` — returns `None`, even if its payload embeds text that
/// looks like a fork event.
fn parse_qoder_log_line(line: &str) -> Option<ParsedQoderLogLine<'_>> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.starts_with(char::is_whitespace) {
        return None;
    }
    let (timestamp_token, after_timestamp) = split_log_token(line)?;
    let timestamp = chrono::DateTime::parse_from_rfc3339(timestamp_token).ok()?;
    let (level_token, after_level) = split_log_token(after_timestamp)?;
    if !is_valid_log_level(level_token) {
        return None;
    }

    let mut rest = after_level;
    let mut context = None;
    if let Some(after_open) = rest.strip_prefix('[') {
        if let Some(close_offset) = after_open.find(']') {
            let inner = &after_open[..close_offset];
            let after_close = &after_open[close_offset + 1..];
            // A single `[key=value ...]` label right after the level is a
            // context prefix, not an event. `[ForkCompletionBilling]` and
            // `[remote-chat]` contain no `=` and therefore remain events.
            if inner.contains('=')
                && (after_close.is_empty() || after_close.starts_with(char::is_whitespace))
            {
                context = Some(inner);
                rest = after_close.trim_start();
            }
        }
    }

    let (event, payload) = match_event_at_start(rest)?;
    Some(ParsedQoderLogLine {
        timestamp_ms: timestamp.timestamp_millis(),
        timestamp_secs: timestamp.timestamp(),
        event,
        context,
        payload,
    })
}

/// Split the first whitespace-delimited token off `input`, returning the token
/// and the trimmed remainder. Returns `None` when no whitespace separator
/// exists.
fn split_log_token(input: &str) -> Option<(&str, &str)> {
    let split_at = input.find(char::is_whitespace)?;
    Some((&input[..split_at], input[split_at..].trim_start()))
}

fn is_valid_log_level(token: &str) -> bool {
    matches!(
        token.to_ascii_uppercase().as_str(),
        "TRACE" | "DEBUG" | "INFO" | "WARN" | "WARNING" | "ERROR" | "FATAL"
    )
}

fn match_event_at_start(rest: &str) -> Option<(QoderLogEvent, &str)> {
    const SIMPLE_EVENTS: [(&str, QoderLogEvent); 3] = [
        ("fork.agent.started", QoderLogEvent::ForkAgentStarted),
        ("fork.agent.completed", QoderLogEvent::ForkAgentCompleted),
        ("turn.started", QoderLogEvent::TurnStarted),
    ];
    for (name, event) in SIMPLE_EVENTS {
        if let Some(payload) = strip_event_marker(rest, name) {
            return Some((event, payload));
        }
    }
    if let Some(after_debug) = strip_event_marker(rest, "debug.message") {
        if let Some(payload) = strip_event_marker(after_debug, "[ForkCompletionBilling]") {
            return Some((QoderLogEvent::ForkCompletionBilling, payload));
        }
        if let Some(payload) = strip_event_marker(after_debug, "[remote-chat]") {
            return Some((QoderLogEvent::RemoteChat, payload));
        }
        return None;
    }
    if let Some(payload) = strip_event_marker(rest, "[ForkCompletionBilling]") {
        return Some((QoderLogEvent::ForkCompletionBilling, payload));
    }
    if let Some(payload) = strip_event_marker(rest, "[remote-chat]") {
        return Some((QoderLogEvent::RemoteChat, payload));
    }
    None
}

/// Match an event marker that must be followed by whitespace or end of line.
fn strip_event_marker<'a>(input: &'a str, marker: &str) -> Option<&'a str> {
    let after = input.strip_prefix(marker)?;
    if after.is_empty() {
        Some("")
    } else if after.starts_with(char::is_whitespace) {
        Some(after.trim_start())
    } else {
        None
    }
}

fn starts_with_rfc3339_timestamp(line: &str) -> bool {
    line.split_whitespace()
        .next()
        .is_some_and(|token| chrono::DateTime::parse_from_rfc3339(token).is_ok())
}

fn brace_depth_delta(line: &str) -> i32 {
    line.chars().fold(0, |depth, ch| match ch {
        '{' => depth + 1,
        '}' => depth - 1,
        _ => depth,
    })
}

fn record_active_fork_model(active_forks: &mut [ActiveForkStart], model: String) {
    let Some(window) = active_forks.last_mut() else {
        return;
    };
    if window.model.is_none() && !is_missing_model(&model) && is_clean_identifier_or_model(&model) {
        window.model = Some(model);
    }
}

fn take_matching_fork_start(
    active_forks: &mut Vec<ActiveForkStart>,
    fork_label: &str,
    session_id: Option<&str>,
) -> Option<ActiveForkStart> {
    let mut index = session_id.and_then(|sid| {
        active_forks.iter().rposition(|window| {
            window.fork_label == fork_label && window.session_id.as_deref() == Some(sid)
        })
    });
    if index.is_none() {
        index = active_forks
            .iter()
            .rposition(|window| window.fork_label == fork_label);
    }
    index.map(|index| active_forks.remove(index))
}

/// Extract `modelKey` from a `[remote-chat]` JS object dump, accepting
/// `modelKey: 'x'`, `modelKey: "x"`, `"modelKey": "x"` and `modelKey=x`.
fn extract_remote_chat_model_key(line: &str) -> Option<String> {
    const KEY: &str = "modelKey";
    let mut search_from = 0;
    while let Some(offset) = line[search_from..].find(KEY) {
        let key_start = search_from + offset;
        let key_end = key_start + KEY.len();
        search_from = key_end;
        let boundary = line[..key_start]
            .chars()
            .next_back()
            .is_none_or(|ch| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'));
        if !boundary {
            continue;
        }
        let mut rest = line[key_end..].trim_start();
        if let Some(stripped) = rest.strip_prefix('"').or_else(|| rest.strip_prefix('\'')) {
            rest = stripped.trim_start();
        }
        let Some(rest) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('=')) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(first) = rest.chars().next() else {
            continue;
        };
        let value = if first == '"' || first == '\'' {
            let body = &rest[first.len_utf8()..];
            let Some(end) = find_closing_quote(body, first) else {
                continue;
            };
            &body[..end]
        } else {
            let end = rest
                .find(|ch: char| ch.is_whitespace() || matches!(ch, ',' | '}' | ';'))
                .unwrap_or(rest.len());
            &rest[..end]
        };
        let value = value.trim();
        if !is_missing_model(value) && is_clean_identifier_or_model(value) {
            return Some(value.to_string());
        }
    }
    None
}

/// Locate the closing quote of a JS string literal, skipping backslash-escaped
/// characters. Escaped content is kept raw so the cleanliness check rejects it
/// instead of decoding nested log text.
fn find_closing_quote(body: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (index, ch) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return Some(index);
        }
    }
    None
}

fn insert_or_merge_call(
    calls: &mut Vec<ParsedForkCall>,
    by_request_id: &mut HashMap<String, usize>,
    incoming: ParsedForkCall,
) {
    if let Some(rid) = incoming.request_id.as_deref() {
        if let Some(&idx) = by_request_id.get(rid) {
            let existing = &mut calls[idx];
            if existing.session_id.is_none() {
                existing.session_id = incoming.session_id;
            }
            if existing.model.is_none() {
                existing.model = incoming.model;
            }
            if existing.credits.is_none() {
                existing.credits = incoming.credits;
            }
            if existing.duration_ms.is_none() {
                existing.duration_ms = incoming.duration_ms;
            }
            existing.input_tokens = existing.input_tokens.max(incoming.input_tokens);
            existing.output_tokens = existing.output_tokens.max(incoming.output_tokens);
            existing.cache_read_tokens = existing.cache_read_tokens.max(incoming.cache_read_tokens);
            existing.cache_creation_tokens = existing
                .cache_creation_tokens
                .max(incoming.cache_creation_tokens);
            return;
        }
        let idx = calls.len();
        by_request_id.insert(rid.to_string(), idx);
        calls.push(incoming);
    } else {
        calls.push(incoming);
    }
}

fn is_billing_summary_line(line: &str, fields: &HashMap<String, String>) -> bool {
    if fields.contains_key("total_requests")
        || fields.contains_key("request_count")
        || fields.contains_key("requests")
        || fields.contains_key("total_input_tokens")
        || fields.contains_key("total_credits")
    {
        return true;
    }
    let lowered = line.to_ascii_lowercase();
    lowered.contains("summary") && !fields.contains_key("request_id") && !fields.contains_key("requestId")
}

fn is_placeholder_value(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "" | "missing" | "null" | "none" | "undefined" | "<unknown>" | "n/a" | "nan"
    )
}

fn is_missing_model(value: &str) -> bool {
    is_placeholder_value(value) || value.trim().eq_ignore_ascii_case("unknown")
}

/// Reject values that still contain quoting, escaping, or control-character
/// artifacts (for example escaped JSON fragments captured inside another log
/// payload) so they can never leak into identifiers or model names.
fn is_clean_identifier_or_model(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|ch| matches!(ch, '"' | '\'' | '\\') || ch.is_ascii_control())
}

fn first_field(fields: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        fields
            .get(*key)
            .map(|v| v.trim())
            .filter(|v| !is_placeholder_value(v) && is_clean_identifier_or_model(v))
            .map(str::to_string)
    })
}

fn first_model_field(fields: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        fields
            .get(*key)
            .map(|value| value.trim())
            .filter(|value| !is_missing_model(value) && is_clean_identifier_or_model(value))
            .map(str::to_string)
    })
}

/// Resolve an explicit `request_id` / `requestId` field while distinguishing
/// an absent key from a present-but-malformed value.
fn parse_request_id_field(fields: &HashMap<String, String>) -> RequestIdField {
    for key in ["request_id", "requestId"] {
        let Some(raw) = fields.get(key) else {
            continue;
        };
        let value = raw.trim();
        if is_placeholder_value(value) {
            continue;
        }
        if is_clean_identifier_or_model(value) {
            return RequestIdField::Valid(value.to_string());
        }
        return RequestIdField::Invalid;
    }
    RequestIdField::Absent
}

fn parse_u64_field(fields: &HashMap<String, String>, keys: &[&str]) -> u64 {
    parse_opt_u64_field(fields, keys).unwrap_or(0)
}

fn parse_opt_u64_field(fields: &HashMap<String, String>, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| {
        let raw = fields.get(*key)?.trim();
        if is_placeholder_value(raw) {
            return None;
        }
        raw.parse::<u64>().ok()
    })
}

fn parse_credits_field(fields: &HashMap<String, String>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        let raw = fields.get(*key)?.trim();
        if is_placeholder_value(raw) {
            return None;
        }
        raw.parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value > 0.0)
    })
}

/// Lightweight structured `key=value` extractor for Qoder log lines.
///
/// Handles both quoted (`fork_label="prompt_suggestion"`) and unquoted
/// (`input_tokens=1234`) values without regex overhead.
fn parse_kv_fields(line: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Advance to the next potential key start.
        while i < len && !is_key_char(bytes[i]) {
            i += 1;
        }
        let key_start = i;
        while i < len && is_key_char(bytes[i]) {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' || i == key_start {
            continue;
        }
        let key = &line[key_start..i];
        i += 1; // skip '='
        if i >= len {
            break;
        }

        let value = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            let mut escaped = false;
            while i < len {
                let b = bytes[i];
                if escaped {
                    escaped = false;
                    i += 1;
                    continue;
                }
                if b == b'\\' {
                    escaped = true;
                    i += 1;
                    continue;
                }
                if b == quote {
                    break;
                }
                i += 1;
            }
            let slice = &line[val_start..i];
            if i < len && bytes[i] == quote {
                i += 1;
            }
            slice.to_string()
        } else {
            let val_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            line[val_start..i]
                .trim_end_matches(&[',', ';', ')', ']', '}'][..])
                .to_string()
        };

        map.insert(key.to_string(), value);
    }

    map
}

fn is_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse_log(log: &str) -> Vec<ParsedForkCall> {
        parse_run_log_from_reader(Box::new(Cursor::new(log.as_bytes().to_vec())), "run-1")
            .expect("parse run log")
    }

    fn timestamp_ms(rfc3339: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(rfc3339)
            .expect("valid rfc3339")
            .timestamp_millis()
    }

    #[test]
    fn qoder_log_header_parser_requires_strict_layout() {
        let parsed = parse_qoder_log_line(
            "2026-06-01T10:00:00Z warn [session=a turn=b] fork.agent.started x=1",
        )
        .expect("valid header");
        assert_eq!(parsed.event, QoderLogEvent::ForkAgentStarted);
        assert_eq!(parsed.context, Some("session=a turn=b"));
        assert_eq!(parsed.payload, "x=1");

        let parsed = parse_qoder_log_line(
            "2026-06-01T10:00:00Z INFO [ForkCompletionBilling] request_id=\"r\"",
        )
        .expect("direct billing event");
        assert_eq!(parsed.event, QoderLogEvent::ForkCompletionBilling);
        assert_eq!(parsed.context, None);
        assert_eq!(parsed.payload, "request_id=\"r\"");

        let parsed = parse_qoder_log_line("2026-06-01T10:00:00Z INFO [remote-chat] modelKey: 'm'")
            .expect("direct remote-chat event");
        assert_eq!(parsed.event, QoderLogEvent::RemoteChat);
        assert_eq!(parsed.payload, "modelKey: 'm'");

        for rejected in [
            // Leading indentation (dump continuation line).
            "  2026-06-01T10:00:00Z INFO fork.agent.completed x=1",
            // Missing level.
            "2026-06-01T10:00:00Z fork.agent.completed x=1",
            // Unknown level.
            "2026-06-01T10:00:00Z NOTICE fork.agent.completed x=1",
            // Non-Qoder bare text.
            "fork.agent.completed fork_label=\"compact\"",
            // Other events embedding fork markers.
            "2026-06-01T10:00:00Z INFO hook.started fork.agent.completed x=1",
            "2026-06-01T10:00:00Z INFO tool_response [ForkCompletionBilling] x=1",
            "2026-06-01T10:00:00Z INFO debug.message [rg] turn.started x=1",
            // Event token must end at whitespace or end of line.
            "2026-06-01T10:00:00Z INFO fork.agent.completed_extra x=1",
        ] {
            assert!(
                parse_qoder_log_line(rejected).is_none(),
                "expected rejection for: {rejected}"
            );
        }
    }

    #[test]
    fn hook_started_embedded_fork_completion_is_ignored() {
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO [session=11111111-2222-4333-8444-555555555555 turn=22222222-3333-4444-8555-666666666666] hook.started tool_output "#,
            r#"fork.agent.completed fork_label=\"compact\" request_id=\"req-1\" model=\"\\\"mode-0123456789abcdef0123456789abcdef\\\"\" input_tokens=7374 output_tokens=7351 cache_read_input_tokens=166016"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert!(
            calls.is_empty(),
            "embedded hook.started payload must not produce calls: {calls:?}"
        );
    }

    #[test]
    fn tool_response_and_debug_message_embedded_events_are_ignored() {
        let log = concat!(
            r#"2026-06-01T10:00:01.000Z INFO [session=sess-1 turn=turn-1] tool_response {"output":"fork.agent.completed fork_label=\"compact\" request_id=\"req-1\" input_tokens=10 output_tokens=20 [ForkCompletionBilling] request_id=\"req-2\" input_tokens=30 output_tokens=40 fork.agent.started fork_label=\"compact\" model=\"fake\" turn.started model=\"fake\" [remote-chat] modelKey: 'fake'"}"#,
            "\n",
            r#"2026-06-01T10:00:02.000Z INFO debug.message [shell] [ForkCompletionBilling] request_id=\"req-3\" input_tokens=50 output_tokens=60"#,
            "\n",
            r#"2026-06-01T10:00:03.000Z INFO debug.message [shell] fork.agent.completed fork_label=\"compact\" request_id=\"req-4\" input_tokens=70 output_tokens=80"#,
            "\n",
            r#"2026-06-01T10:00:04.000Z INFO debug.message [shell] fork.agent.started fork_label=\"compact\" model=\"fake-shell\""#,
            "\n",
            r#"2026-06-01T10:00:05.000Z INFO debug.message [shell] turn.started model=\"fake-shell\""#,
            "\n",
            r#"2026-06-01T10:00:06.000Z INFO debug.message [shell] [remote-chat] modelKey: 'fake-shell'"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert!(
            calls.is_empty(),
            "embedded tool/debug events must not produce calls: {calls:?}"
        );
    }

    #[test]
    fn embedded_events_do_not_pollute_active_fork_or_session_model() {
        let log = concat!(
            // Real active fork window with no model yet.
            r#"2026-06-01T10:00:01.000Z INFO [session=sess-1] fork.agent.started fork_label="compact""#,
            "\n",
            // Embedded events try to poison the active window and session state.
            r#"2026-06-01T10:00:02.000Z INFO [session=sess-1 turn=turn-1] tool_response turn.started model=\"fake-session\" fork.agent.started fork_label=\"compact\" model=\"fake-window\" [ForkCompletionBilling] request_id=\"req-1\" input_tokens=1 output_tokens=1 [remote-chat] modelKey: 'fake-remote'"#,
            "\n",
            r#"2026-06-01T10:00:03.000Z INFO debug.message [shell] [remote-chat] modelKey: 'fake-shell'"#,
            "\n",
            // Real completion without its own model must stay model-less.
            r#"2026-06-01T10:00:04.000Z INFO [session=sess-1] fork.agent.completed fork_label="compact" request_id="req-real" input_tokens=100 output_tokens=50"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request_id.as_deref(), Some("req-real"));
        assert_eq!(calls[0].session_id.as_deref(), Some("sess-1"));
        assert_eq!(calls[0].fork_label, "compact");
        assert_eq!(calls[0].model, None);
        assert_eq!(calls[0].input_tokens, 100);
        assert_eq!(calls[0].output_tokens, 50);
    }

    #[test]
    fn non_qoder_bare_and_malformed_lines_are_ignored() {
        let log = concat!(
            r#"fork.agent.completed fork_label="compact" request_id="req-1" input_tokens=10 output_tokens=20"#,
            "\n",
            r#"[ForkCompletionBilling] request_id="req-2" input_tokens=10 output_tokens=20"#,
            "\n",
            r#"fork.agent.started fork_label="compact" model="m""#,
            "\n",
            r#"turn.started model="m""#,
            "\n",
            r#"[remote-chat] modelKey: 'm'"#,
            "\n",
            // Indented lines belong to multi-line dumps, not Qoder headers.
            r#"  2026-06-01T10:00:00.000Z INFO fork.agent.completed fork_label="compact" request_id="req-3" input_tokens=10 output_tokens=20"#,
            "\n",
            // Unknown level, embedded events and unrelated debug tags.
            r#"2026-06-01T10:00:00.000Z NOTICE fork.agent.completed request_id="req-4" input_tokens=10"#,
            "\n",
            r#"2026-06-01T10:00:00.000Z INFO hook.started fork.agent.completed request_id="req-5" input_tokens=10"#,
            "\n",
            r#"2026-06-01T10:00:00.000Z INFO debug.message [rg] fork.agent.completed request_id="req-6" input_tokens=10"#,
            "\n",
        );
        assert!(parse_log(&log).is_empty());
    }

    #[test]
    fn malformed_request_id_discards_whole_event() {
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO fork.agent.completed fork_label="compact" request_id=\"req-1\" input_tokens=10 output_tokens=20"#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO [ForkCompletionBilling] request_id=\"req-2\" input_tokens=30 output_tokens=40"#,
            "\n",
            r#"2026-06-01T10:00:02.000Z INFO fork.agent.completed fork_label="compact" request_id="req\"3" input_tokens=50 output_tokens=60"#,
            "\n",
            r#"2026-06-01T10:00:03.000Z INFO debug.message [ForkCompletionBilling] request_id=req\4 input_tokens=70 output_tokens=80"#,
            "\n",
            // A clean event after the rejected ones still parses.
            r#"2026-06-01T10:00:04.000Z INFO fork.agent.completed fork_label="compact" request_id="req-good" input_tokens=90 output_tokens=100"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request_id.as_deref(), Some("req-good"));
        assert_eq!(calls[0].input_tokens, 90);
        assert_eq!(calls[0].output_tokens, 100);
    }

    #[test]
    fn dirty_model_is_rejected_and_falls_back_to_context_or_window() {
        // Standalone dirty model values are treated as missing.
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO fork.agent.completed fork_label="compact" request_id="req-1" model=\"mode-xxx\" input_tokens=10 output_tokens=20"#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO fork.agent.completed fork_label="compact" request_id="req-2" model="\\\"mode-0123456789abcdef0123456789abcdef\\\"\" input_tokens=30 output_tokens=40"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].model, None);
        assert_eq!(calls[1].model, None);

        // Falls back to the session model recorded by a real `turn.started`.
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO [session=sess-ctx turn=turn-ctx] turn.started model="dfmodel""#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO [session=sess-ctx] fork.agent.completed fork_label="compact" request_id="req-ctx" model=\"mode-xxx\" input_tokens=10 output_tokens=20"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].model.as_deref(), Some("dfmodel"));

        // Falls back to the model recorded on the matching fork window.
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO [session=sess-win] fork.agent.started fork_label="compact" model="window-model""#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO [session=sess-win] fork.agent.completed fork_label="compact" request_id="req-win" model=\"mode-xxx\" input_tokens=10 output_tokens=20"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].model.as_deref(), Some("window-model"));
    }

    #[test]
    fn remote_chat_model_key_rejects_escaped_values_and_accepts_clean_ones() {
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO [session=sess-rc] fork.agent.started fork_label="compact""#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO debug.message [remote-chat] modelKey: "mo\"del""#,
            "\n",
            r#"2026-06-01T10:00:02.000Z INFO [session=sess-rc] fork.agent.completed fork_label="compact" request_id="req-rc-dirty" input_tokens=10 output_tokens=20"#,
            "\n",
            r#"2026-06-01T10:00:03.000Z INFO [session=sess-rc2] fork.agent.started fork_label="compact""#,
            "\n",
            r#"2026-06-01T10:00:04.000Z INFO [remote-chat] modelKey: 'clean-model'"#,
            "\n",
            r#"2026-06-01T10:00:05.000Z INFO [session=sess-rc2] fork.agent.completed fork_label="compact" request_id="req-rc-clean" input_tokens=10 output_tokens=20"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].request_id.as_deref(), Some("req-rc-dirty"));
        assert_eq!(calls[0].model, None);
        assert_eq!(calls[1].request_id.as_deref(), Some("req-rc-clean"));
        assert_eq!(calls[1].model.as_deref(), Some("clean-model"));
    }

    #[test]
    fn valid_qoder_log_events_parse_normally() {
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO [session=11111111-2222-4333-8444-555555555555 turn=22222222-3333-4444-8555-666666666666] turn.started model="dfmodel""#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO [session=11111111-2222-4333-8444-555555555555] fork.agent.started fork_label="compact""#,
            "\n",
            r#"2026-06-01T10:00:02.000Z INFO debug.message [remote-chat] modelKey: 'remote-model'"#,
            "\n",
            r#"2026-06-01T10:00:03.000Z INFO fork.agent.completed fork_label="compact" request_id="req-1" input_tokens=10 output_tokens=20 cache_read_input_tokens=30"#,
            "\n",
            r#"2026-06-01T10:00:04.000Z INFO debug.message [ForkCompletionBilling] request_id="req-2" input_tokens=40 output_tokens=50 cache_creation_input_tokens=60 credits=0.5 duration_ms=1200"#,
            "\n",
            r#"2026-06-01T10:00:05.000Z INFO [ForkCompletionBilling] request_id="req-3" input_tokens=70 output_tokens=80"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 3);

        let first = &calls[0];
        assert_eq!(first.request_id.as_deref(), Some("req-1"));
        assert_eq!(first.fork_label, "compact");
        assert_eq!(first.session_id.as_deref(), Some("11111111-2222-4333-8444-555555555555"));
        assert_eq!(first.model.as_deref(), Some("remote-model"));
        assert_eq!(first.input_tokens, 10);
        assert_eq!(first.output_tokens, 20);
        assert_eq!(first.cache_read_tokens, 30);
        assert_eq!(first.cache_creation_tokens, 0);
        assert_eq!(
            first.completed_at_ms,
            timestamp_ms("2026-06-01T10:00:03.000Z")
        );
        assert_eq!(
            first.created_at,
            timestamp_ms("2026-06-01T10:00:03.000Z") / 1000
        );

        let second = &calls[1];
        assert_eq!(second.request_id.as_deref(), Some("req-2"));
        assert_eq!(second.fork_label, "compact");
        assert_eq!(second.session_id.as_deref(), Some("11111111-2222-4333-8444-555555555555"));
        assert_eq!(second.model.as_deref(), Some("remote-model"));
        assert_eq!(second.input_tokens, 40);
        assert_eq!(second.output_tokens, 50);
        assert_eq!(second.cache_creation_tokens, 60);
        assert_eq!(second.credits, Some(0.5));
        assert_eq!(second.duration_ms, Some(1200));
        assert_eq!(
            second.completed_at_ms,
            timestamp_ms("2026-06-01T10:00:03.000Z")
        );

        let third = &calls[2];
        assert_eq!(third.request_id.as_deref(), Some("req-3"));
        assert_eq!(third.fork_label, "compact");
        assert_eq!(third.session_id.as_deref(), Some("11111111-2222-4333-8444-555555555555"));
        assert_eq!(third.model.as_deref(), Some("remote-model"));
        assert_eq!(third.input_tokens, 70);
        assert_eq!(third.output_tokens, 80);
        assert_eq!(
            third.completed_at_ms,
            timestamp_ms("2026-06-01T10:00:03.000Z")
        );
    }

    #[test]
    fn turn_started_model_is_used_when_fork_has_no_model() {
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO [session=sess-turn turn=turn-1] turn.started model="dfmodel""#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO [session=sess-turn] fork.agent.completed fork_label="compact" request_id="req-turn" input_tokens=12 output_tokens=34"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request_id.as_deref(), Some("req-turn"));
        assert_eq!(calls[0].session_id.as_deref(), Some("sess-turn"));
        assert_eq!(calls[0].model.as_deref(), Some("dfmodel"));
        assert_eq!(calls[0].input_tokens, 12);
        assert_eq!(calls[0].output_tokens, 34);
    }

    #[test]
    fn remote_chat_continuation_scan_accepts_only_unprefixed_lines() {
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO [session=sess-multi] fork.agent.started fork_label="compact""#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO [session=sess-multi] debug.message [remote-chat] {"#,
            "\n",
            r#"  modelKey: 'multi-model',"#,
            "\n",
            r#"  temperature: 0.2"#,
            "\n",
            // The next timestamped line stops the scan even without a closing
            // brace, and is parsed as a regular event.
            r#"2026-06-01T10:00:02.000Z INFO [session=sess-multi] fork.agent.completed fork_label="compact" request_id="req-multi" input_tokens=11 output_tokens=22"#,
            "\n",
            r#"  modelKey: 'should-not-apply',"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request_id.as_deref(), Some("req-multi"));
        assert_eq!(calls[0].model.as_deref(), Some("multi-model"));
    }

    #[test]
    fn non_remote_chat_lines_never_open_continuation_scan() {
        let log = concat!(
            r#"2026-06-01T10:00:00.000Z INFO [session=sess-scan] fork.agent.started fork_label="compact""#,
            "\n",
            r#"2026-06-01T10:00:01.000Z INFO [session=sess-scan] tool_response {"output":"[remote-chat] {"}"#,
            "\n",
            r#"  modelKey: 'fake-continuation',"#,
            "\n",
            r#"2026-06-01T10:00:02.000Z INFO [session=sess-scan] debug.message [shell] [remote-chat] {"#,
            "\n",
            r#"  modelKey: 'fake-shell-continuation',"#,
            "\n",
            r#"2026-06-01T10:00:03.000Z INFO [session=sess-scan] fork.agent.completed fork_label="compact" request_id="req-scan" input_tokens=5 output_tokens=6"#,
            "\n",
        );
        let calls = parse_log(&log);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].request_id.as_deref(), Some("req-scan"));
        assert_eq!(calls[0].model, None);
    }
}
