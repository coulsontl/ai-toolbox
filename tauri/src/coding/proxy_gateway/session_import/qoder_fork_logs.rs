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
    modified_nanos, persist_records, save_state, GatewaySessionUsageImportResult,
    GatewayUsageTool, SessionUsageGranularity, SessionUsageRecord, SourceState, SqliteDbState,
    SESSION_SETTLE_SECONDS,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;

/// Maximum clock delta between `skill-evolution-fork` completion and
/// `skill_evolution_suggestions.created_at` when attributing `source_session_id`.
const SKILL_EVOLUTION_MATCH_WINDOW_MS: i64 = 15_000;

/// Known session attribution `(target_tool, optional_cwd)` assembled from
/// transcripts, `main.sqlite`, and existing database rows.
pub(super) type SessionOwnershipMap = HashMap<String, (GatewayUsageTool, Option<String>)>;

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

/// Sync background fork usage from `<config_dir>/logs/runs/*/qodercli.log`.
pub(super) fn sync_runs(
    db: &SqliteDbState,
    tool: GatewayUsageTool,
    config_dir: &Path,
    dynamic_labels: &HashMap<String, String>,
    app_context: &QoderAppContext,
    session_ownership: &SessionOwnershipMap,
    known_provider_request_ids: &HashSet<String>,
    states: &mut HashMap<String, SourceState>,
    claims: &mut HashMap<String, String>,
    now: i64,
) -> Result<GatewaySessionUsageImportResult, String> {
    let runs_dir = config_dir.join("logs").join("runs");
    if !runs_dir.is_dir() {
        return Ok(Default::default());
    }

    let source_id = format!("{}:fork_runs", tool.as_str());
    let old_state = states.get(&source_id).cloned().unwrap_or_default();
    let parser_revision = super::parsers::revision(tool);
    let revision_changed = old_state.parser_revision != parser_revision;

    let mut existing_runs = if revision_changed {
        BTreeMap::new()
    } else {
        old_state.scanned_runs.clone()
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

    if changed_runs.is_empty() && !revision_changed && !old_state.pending && !pruned_any {
        return Ok(Default::default());
    }

    let mut result = GatewaySessionUsageImportResult::default();
    let mut records = BTreeMap::<String, SessionUsageRecord>::new();
    let mut pending = false;

    for (run_id, path, stamp, size) in changed_runs {
        result.scanned_files += 1;
        let fallback_secs = (stamp / 1_000_000_000) as i64;
        let parsed_calls = match parse_run_log(&path, &run_id, fallback_secs) {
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
                dynamic_labels,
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
    };

    if records.is_empty() {
        // Still persist watermark advances so unchanged run directories are
        // skipped on subsequent 60-second sync ticks.
        db.with_conn(|conn| save_state(conn, &source_id, &next_state))?;
        states.insert(source_id, next_state);
        return Ok(result);
    }

    let (state, changes) = persist_records(
        db,
        &source_id,
        next_state,
        records.into_values().collect(),
        claims,
        now,
    )?;
    states.insert(source_id, state);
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

    let raw_model = call.model.as_deref().or_else(|| {
        call.session_id
            .as_deref()
            .and_then(|sid| app_context.session_model(sid))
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
        if let Some((owner_tool, owner_cwd)) = session_ownership.get(sid) {
            let cwd = owner_cwd
                .clone()
                .or_else(|| app_context.session_cwd(sid).map(str::to_string));
            return (sid.to_string(), *owner_tool, cwd);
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
                .map(|(tool, cwd)| {
                    (
                        *tool,
                        cwd.clone()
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
fn parse_run_log(
    path: &Path,
    run_id: &str,
    fallback_secs: i64,
) -> Result<Vec<ParsedForkCall>, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    parse_run_log_from_reader(Box::new(BufReader::new(file)), run_id, fallback_secs)
}

fn parse_run_log_from_reader(
    mut reader: Box<dyn BufRead>,
    run_id: &str,
    fallback_secs: i64,
) -> Result<Vec<ParsedForkCall>, String> {
    let mut calls = Vec::<ParsedForkCall>::new();
    let mut by_request_id = HashMap::<String, usize>::new();
    let mut last_ctx = LastForkContext::default();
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

        let is_fork_completed = line_buf.contains("fork.agent.completed");
        let is_billing = !is_fork_completed && line_buf.contains("[ForkCompletionBilling]");
        if !is_fork_completed && !is_billing {
            continue;
        }

        let fields = parse_kv_fields(&line_buf);
        let (completed_at_ms, created_at) = parse_line_timestamp(&line_buf, fallback_secs);

        if is_fork_completed {
            let fork_label = first_field(&fields, &["fork_label", "forkLabel", "label"])
                .unwrap_or_else(|| "fork".to_string());
            let request_id = first_field(&fields, &["request_id", "requestId"]);
            let session_id = first_field(&fields, &["session", "session_id", "sessionId"]);
            let model = first_field(&fields, &["model", "model_id", "model_key", "modelKey"]);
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
                request_id: request_id.clone(),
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
            continue;
        }

        // `[ForkCompletionBilling]` lines include per-request rows and a
        // trailing summary row. Skip summary rows (no individual `request_id`
        // or explicit aggregate markers) so we never double count.
        if is_billing_summary_line(&line_buf, &fields) {
            continue;
        }
        let Some(request_id) = first_field(&fields, &["request_id", "requestId"]) else {
            continue;
        };
        let fork_label = first_field(&fields, &["fork_label", "forkLabel", "label"])
            .or_else(|| last_ctx.fork_label.clone())
            .unwrap_or_else(|| "fork".to_string());
        let session_id = first_field(&fields, &["session", "session_id", "sessionId"])
            .or_else(|| last_ctx.session_id.clone());
        let model = first_field(&fields, &["model", "model_id", "model_key", "modelKey"])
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

    Ok(calls)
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

fn parse_line_timestamp(line: &str, fallback_secs: i64) -> (i64, i64) {
    if let Some(first_token) = line.split_whitespace().next() {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(first_token) {
            return (dt.timestamp_millis(), dt.timestamp());
        }
    }
    (fallback_secs.saturating_mul(1000), fallback_secs)
}

fn is_placeholder_value(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "" | "missing" | "null" | "none" | "undefined" | "<unknown>" | "n/a" | "nan"
    )
}

fn first_field(fields: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        fields
            .get(*key)
            .map(|v| v.trim())
            .filter(|v| !is_placeholder_value(v))
            .map(str::to_string)
    })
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
