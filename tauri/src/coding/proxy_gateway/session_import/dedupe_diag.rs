//! Read-only diagnostic for the proxy <-> native session dedupe.
//!
//! A native transcript row and a gateway proxy row describing the same model
//! call must collapse into one usage row. When they fail to match, the cause is
//! rarely obvious from the request list: the envelope may be missing, the
//! model name rewritten, the token buckets may differ, or another native record
//! may already own the proxy row. This module reports exactly which rule ran
//! and why it did not fire.
//!
//! It reuses [`match_proxy`] (the same function a real sync calls), so the
//! reported outcome cannot drift from the importer's behaviour. Nothing here
//! writes: no ledger row, no usage row, no detail file. The report never
//! contains request/response bodies, message content, file paths or
//! credentials.

use super::*;
use crate::coding::proxy_gateway::types::{
    GatewaySessionDedupeCandidateDto, GatewaySessionDedupeItemDto,
    GatewaySessionDedupeReportDto,
};
use crate::coding::proxy_gateway::usage_stats;

/// How far around a session row the nearby-candidate scan looks.
const NEARBY_WINDOW_SECONDS: i64 = 300;
/// At most this many nearby proxy rows are explained per unmatched row.
const NEARBY_CANDIDATE_LIMIT: i64 = 3;

/// Facts the ledger remembers about one imported record.
struct RecordedFacts {
    envelope_id: Option<String>,
    matched_proxy_id: Option<String>,
}

/// One session detail row read for the report.
struct DiagnosticSessionRow {
    request_id: String,
    app_type: String,
    model: String,
    created_at: i64,
    granularity: String,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
}

pub(super) fn diagnose_session_dedupe(
    db: &SqliteDbState,
    cli_key: Option<&GatewayUsageToolFilter>,
    limit: u32,
) -> Result<GatewaySessionDedupeReportDto, String> {
    let limit = limit.clamp(1, 100);
    let states = load_states(db)?;
    let recorded = states
        .values()
        .flat_map(|state| state.records.iter())
        .map(|(id, record)| {
            (
                id.clone(),
                RecordedFacts {
                    envelope_id: record.envelope_id.clone(),
                    matched_proxy_id: record.matched_proxy_id.clone(),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let claimed_proxies = claimed_proxies_from_states(&states);
    let rows = db.with_conn(|conn| load_recent_session_rows(conn, cli_key, limit))?;

    let mut items = Vec::with_capacity(rows.len());
    let mut matched_count = 0usize;
    for row in rows {
        let facts = recorded.get(&row.request_id);
        let session_envelope = facts.and_then(|facts| facts.envelope_id.clone());
        let mut outcome = "unmatched".to_string();
        let mut matched_proxy_id = None;
        let mut unmatched_reason = None;
        if let Some(proxy_id) = facts.and_then(|facts| facts.matched_proxy_id.clone()) {
            // The ledger already proves this row is represented by a proxy
            // record, even if that proxy row has since been archived.
            outcome = "matched_recorded".to_string();
            matched_proxy_id = Some(proxy_id);
        } else if let Some(record) = diagnostic_record(&row, session_envelope.clone()) {
            let (item_match, item_reason) = match match_proxy_for_diagnostic(db, &record)? {
                    ProxyMatchOutcome::Matched(found) => {
                        let claimed_by_other = claimed_proxies
                            .get(&found.proxy_id)
                            .is_some_and(|owner| owner != &row.request_id);
                        if claimed_by_other {
                            (None, Some("already_claimed_by_other_record".to_string()))
                        } else {
                            let outcome = match found.kind {
                                ProxyMatchKind::EnvelopeExact => "matched_envelope_exact",
                                ProxyMatchKind::EnvelopeScoped => "matched_envelope_scoped",
                                ProxyMatchKind::Heuristic => "matched_heuristic",
                            };
                            (Some((outcome.to_string(), found.proxy_id)), None)
                        }
                    }
                    ProxyMatchOutcome::Unusable(reason) => {
                        (None, Some(reason.reason().to_string()))
                    }
                    ProxyMatchOutcome::HeuristicAmbiguous => {
                        (None, Some("ambiguous_heuristic_matches".to_string()))
                    }
                    ProxyMatchOutcome::HeuristicMiss => (None, None),
                };
            match item_match {
                Some((item_outcome, proxy_id)) => {
                    outcome = item_outcome;
                    matched_proxy_id = Some(proxy_id);
                }
                None => {
                    let nearby_candidates = db.with_conn(|conn| {
                        nearby_candidates(
                            conn,
                            &row,
                            session_envelope.as_deref(),
                            &claimed_proxies,
                        )
                    })?;
                    let item_reason = item_reason.or_else(|| {
                        Some(if nearby_candidates.is_empty() {
                            "no_proxy_in_window".to_string()
                        } else {
                            "proxy_mismatch".to_string()
                        })
                    });
                    unmatched_reason = item_reason;
                    items.push(GatewaySessionDedupeItemDto {
                        request_id: row.request_id.clone(),
                        app_type: row.app_type.clone(),
                        model: row.model.clone(),
                        created_at: row.created_at,
                        granularity: row.granularity.clone(),
                        has_envelope_id: session_envelope.is_some(),
                        input_tokens: row.input_tokens,
                        output_tokens: row.output_tokens,
                        cache_read_tokens: row.cache_read_tokens,
                        cache_creation_tokens: row.cache_creation_tokens,
                        outcome: outcome.clone(),
                        matched_proxy_id: matched_proxy_id.clone(),
                        unmatched_reason: unmatched_reason.clone(),
                        nearby_candidates,
                    });
                    continue;
                }
            }
        } else {
            // A legacy row whose `app_type` is neither a known built-in tool
            // nor `agent:<id>` still gets an explicit reason and nearby proxy
            // scan so `unmatched` rows never return a null reason.
            let nearby_candidates = db.with_conn(|conn| {
                nearby_candidates(conn, &row, session_envelope.as_deref(), &claimed_proxies)
            })?;
            items.push(GatewaySessionDedupeItemDto {
                request_id: row.request_id.clone(),
                app_type: row.app_type.clone(),
                model: row.model.clone(),
                created_at: row.created_at,
                granularity: row.granularity.clone(),
                has_envelope_id: session_envelope.is_some(),
                input_tokens: row.input_tokens,
                output_tokens: row.output_tokens,
                cache_read_tokens: row.cache_read_tokens,
                cache_creation_tokens: row.cache_creation_tokens,
                outcome,
                matched_proxy_id: None,
                unmatched_reason: Some("unknown_app_type".to_string()),
                nearby_candidates,
            });
            continue;
        }
        if matched_proxy_id.is_some() {
            matched_count += 1;
        }
        items.push(GatewaySessionDedupeItemDto {
            request_id: row.request_id.clone(),
            app_type: row.app_type.clone(),
            model: row.model.clone(),
            created_at: row.created_at,
            granularity: row.granularity.clone(),
            has_envelope_id: session_envelope.is_some(),
            input_tokens: row.input_tokens,
            output_tokens: row.output_tokens,
            cache_read_tokens: row.cache_read_tokens,
            cache_creation_tokens: row.cache_creation_tokens,
            outcome,
            matched_proxy_id,
            unmatched_reason,
            nearby_candidates: Vec::new(),
        });
    }
    let total_inspected = items.len();
    Ok(GatewaySessionDedupeReportDto {
        total_inspected,
        matched_count,
        unmatched_count: total_inspected.saturating_sub(matched_count),
        window_start_grace_secs: PROXY_MATCH_START_GRACE_SECONDS,
        window_end_grace_secs: PROXY_MATCH_END_GRACE_SECONDS,
        items,
    })
}

fn match_proxy_for_diagnostic(
    db: &SqliteDbState,
    record: &SessionUsageRecord,
) -> Result<ProxyMatchOutcome, String> {
    db.with_conn(|conn| match_proxy(conn, record, None))
}

/// A ledger record may be absent for rows imported before the ledger existed;
/// the report then falls back to the row's own facts (no envelope).
fn diagnostic_record(
    row: &DiagnosticSessionRow,
    envelope_id: Option<String>,
) -> Option<SessionUsageRecord> {
    let (cli_key, app_type_override) = if row.app_type.starts_with("agent:") {
        (GatewayUsageTool::Agent, Some(row.app_type.clone()))
    } else {
        (
            usage_stats::cli_key_from_app_type(&row.app_type)?,
            None,
        )
    };
    let granularity = match row.granularity.as_str() {
        "turn" => SessionUsageGranularity::Turn,
        "session" => SessionUsageGranularity::Session,
        _ => SessionUsageGranularity::Request,
    };
    Some(SessionUsageRecord {
        metadata: SessionUsageMetadata {
            granularity,
            ..Default::default()
        },
        request_id: row.request_id.clone(),
        legacy_request_ids: Vec::new(),
        cli_key,
        app_type_override,
        model: row.model.clone(),
        usage: TokenUsage {
            input_tokens: Some(row.input_tokens),
            output_tokens: Some(row.output_tokens),
            cache_read_tokens: Some(row.cache_read_tokens),
            cache_creation_tokens: Some(row.cache_creation_tokens),
            cache_creation_1h_tokens: None,
            envelope_id,
        },
        created_at: row.created_at,
        session_id: String::new(),
        reported_cost_usd: None,
        project_path: None,
        credits: None,
        duration_ms: None,
        first_token_ms: None,
        reasoning_effort: None,
    })
}

fn load_recent_session_rows(
    conn: &Connection,
    cli_key: Option<&GatewayUsageToolFilter>,
    limit: u32,
) -> Result<Vec<DiagnosticSessionRow>, String> {
    let mut sql = String::from(
        "SELECT request_id, app_type, model, created_at,
                COALESCE(json_extract(usage_metadata, '$.granularity'), 'request'),
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens
         FROM proxy_request_logs
         WHERE data_source = 'session'",
    );
    let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    match cli_key {
        Some(GatewayUsageToolFilter::Agent(id)) => {
            params_vec.push(Box::new(format!("agent:{id}")));
            sql.push_str(&format!(" AND app_type = ?{}", params_vec.len()));
        }
        Some(GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Agent)) => {
            sql.push_str(" AND app_type LIKE 'agent:%'");
        }
        Some(GatewayUsageToolFilter::BuiltIn(tool)) => {
            let values = usage_stats::app_type_filter_values(*tool);
            let placeholders = values
                .iter()
                .map(|value| {
                    params_vec.push(Box::new(value.to_string()));
                    format!("?{}", params_vec.len())
                })
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" AND app_type IN ({placeholders})"));
        }
        None => {}
    }
    params_vec.push(Box::new(i64::from(limit)));
    sql.push_str(&format!(
        " ORDER BY created_at DESC, request_id DESC LIMIT ?{}",
        params_vec.len()
    ));
    let param_refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|value| value.as_ref()).collect();
    let mut statement = conn.prepare(&sql).map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(param_refs.as_slice(), |row| {
            Ok(DiagnosticSessionRow {
                request_id: row.get(0)?,
                app_type: row.get(1)?,
                model: row.get(2)?,
                created_at: row.get(3)?,
                granularity: row.get(4)?,
                input_tokens: row.get::<_, i64>(5)?.max(0) as u64,
                output_tokens: row.get::<_, i64>(6)?.max(0) as u64,
                cache_read_tokens: row.get::<_, i64>(7)?.max(0) as u64,
                cache_creation_tokens: row.get::<_, i64>(8)?.max(0) as u64,
            })
        })
        .map_err(|error| error.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())
}

/// App types that may carry a proxy row for `session_app_type`, matching
/// [`match_proxy`]'s dual-spelling rule for built-in tools (such as WorkBuddy
/// and CodeBuddy) while keeping `agent:<id>` exact.
fn diagnostic_app_types(session_app_type: &str) -> Vec<String> {
    if session_app_type.starts_with("agent:") {
        return vec![session_app_type.to_string()];
    }
    match usage_stats::cli_key_from_app_type(session_app_type) {
        Some(cli_key) => usage_stats::app_type_filter_values(cli_key)
            .into_iter()
            .map(str::to_string)
            .collect(),
        None => vec![session_app_type.to_string()],
    }
}

/// Explain the proxy rows nearest to an unmatched session row.
fn nearby_candidates(
    conn: &Connection,
    row: &DiagnosticSessionRow,
    session_envelope: Option<&str>,
    claimed_proxies: &HashMap<String, String>,
) -> Result<Vec<GatewaySessionDedupeCandidateDto>, String> {
    let app_types = diagnostic_app_types(&row.app_type);
    let placeholders = sql_placeholders(1, app_types.len());
    let base = app_types.len() + 1;
    let sql = format!(
        "SELECT request_id, app_type, model, request_model,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                status_code, stream_outcome, created_at, duration_ms, provider_id
         FROM proxy_request_logs
         WHERE COALESCE(data_source, 'proxy') = 'proxy'
           AND request_kind = 'request'
           AND app_type IN ({placeholders})
           AND created_at BETWEEN ?{s} AND ?{e}
         ORDER BY ABS(created_at - ?{t}) ASC, created_at DESC, request_id DESC
         LIMIT ?{l}",
        s = base,
        e = base + 1,
        t = base + 2,
        l = base + 3,
    );
    let mut statement = conn.prepare(&sql).map_err(|error| error.to_string())?;
    let mut params_vec: Vec<Box<dyn rusqlite::ToSql>> = app_types
        .into_iter()
        .map(|app_type| Box::new(app_type) as Box<dyn rusqlite::ToSql>)
        .collect();
    params_vec.push(Box::new(row.created_at.saturating_sub(NEARBY_WINDOW_SECONDS)));
    params_vec.push(Box::new(row.created_at.saturating_add(NEARBY_WINDOW_SECONDS)));
    params_vec.push(Box::new(row.created_at));
    params_vec.push(Box::new(NEARBY_CANDIDATE_LIMIT));
    let param_refs: Vec<&dyn rusqlite::ToSql> =
        params_vec.iter().map(|value| value.as_ref()).collect();
    let rows = statement
        .query_map(param_refs.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?.max(0) as u64,
                    row.get::<_, i64>(5)?.max(0) as u64,
                    row.get::<_, i64>(6)?.max(0) as u64,
                    row.get::<_, i64>(7)?.max(0) as u64,
                    row.get::<_, i64>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, i64>(10)?,
                    row.get::<_, Option<i64>>(11)?,
                    row.get::<_, String>(12)?,
                ))
            },
        )
        .map_err(|error| error.to_string())?;
    let mut candidates = Vec::new();
    for candidate in rows {
        let (
            proxy_request_id,
            app_type,
            model,
            request_model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            status_code,
            stream_outcome,
            created_at,
            duration_ms,
            provider_id,
        ) = candidate.map_err(|error| error.to_string())?;
        let candidate_envelope = proxy_request_envelope(&proxy_request_id, &app_type, &provider_id);
        let completed = stream_outcome.as_deref() == Some("completed")
            || (stream_outcome.is_none() && (200..300).contains(&status_code));
        let model_matches = diagnostic_model_matches(
            &row.model,
            &model,
            request_model.as_deref(),
        );
        let tokens_match = input_tokens == row.input_tokens
            && output_tokens == row.output_tokens
            && cache_read_tokens == row.cache_read_tokens
            && cache_creation_tokens == row.cache_creation_tokens;
        let duration_secs = (duration_ms.unwrap_or(0).max(0) + 999) / 1000;
        let in_window = created_at >= row.created_at - PROXY_MATCH_END_GRACE_SECONDS
            && created_at <= row.created_at + duration_secs + PROXY_MATCH_START_GRACE_SECONDS;
        let different_envelope = session_envelope.is_some()
            && candidate_envelope
                .as_deref()
                .is_some_and(|envelope| Some(envelope) != session_envelope);
        let claimed_by = claimed_proxies.get(&proxy_request_id);
        let already_claimed = claimed_by.is_some_and(|owner| owner != &row.request_id);

        let mut mismatch_reasons = Vec::new();
        if !completed {
            mismatch_reasons.push("status_not_completed".to_string());
        }
        if !model_matches {
            mismatch_reasons.push("model_mismatch".to_string());
        }
        if !tokens_match {
            mismatch_reasons.push("token_mismatch".to_string());
        }
        if !in_window {
            mismatch_reasons.push("outside_time_window".to_string());
        }
        if different_envelope {
            mismatch_reasons.push("proxy_has_different_envelope".to_string());
        }
        if already_claimed {
            mismatch_reasons.push("already_claimed".to_string());
        }
        candidates.push(GatewaySessionDedupeCandidateDto {
            proxy_request_id,
            app_type,
            model,
            request_model,
            created_at,
            time_delta_secs: row.created_at - created_at,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            status_code,
            stream_outcome,
            has_envelope_id: candidate_envelope.is_some(),
            claimed_by_record_id: claimed_by.cloned(),
            mismatch_reasons,
        });
    }
    Ok(candidates)
}

/// The same comparison the heuristic SQL performs: exact model, or the
/// transcript's trailing `/` segment, case-insensitively.
fn diagnostic_model_matches(
    session_model: &str,
    proxy_model: &str,
    proxy_request_model: Option<&str>,
) -> bool {
    let session_model = session_model.to_ascii_lowercase();
    let bare_model = session_model
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or(&session_model)
        .to_string();
    let matches = |value: &str| {
        let value = value.to_ascii_lowercase();
        value == session_model
            || value == bare_model
            || value.ends_with(&format!("/{bare_model}"))
    };
    matches(proxy_model) || proxy_request_model.is_some_and(matches)
}

/// The envelope id a proxy request id was built from, if any.
///
/// Proxy rows use `SESSION:<envelope>` (Claude) or
/// `SESSION:<app_type>:<provider>:<envelope>`; a `gw-...` fallback and
/// `:collision:<hash>` suffixes carry no usable envelope identity.
fn proxy_request_envelope(request_id: &str, app_type: &str, provider_id: &str) -> Option<String> {
    let scoped_prefix = format!("SESSION:{app_type}:{provider_id}:");
    let envelope = request_id
        .strip_prefix(&scoped_prefix)
        .or_else(|| request_id.strip_prefix("SESSION:"))?;
    let envelope = envelope
        .split(":collision:")
        .next()
        .unwrap_or(envelope)
        .trim();
    (!envelope.is_empty()).then(|| envelope.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn insert_session_row(
        db: &SqliteDbState,
        request_id: &str,
        app_type: &str,
        model: &str,
        tokens: (i64, i64, i64, i64),
        created_at: i64,
        granularity: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, request_model,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    status_code, created_at, data_source, usage_metadata
                 ) VALUES (?1, 'session', ?2, ?3, ?3, ?4, ?5, ?6, ?7, 200, ?8, 'session', jsonb(?9))",
                params![
                    request_id,
                    app_type,
                    model,
                    tokens.0,
                    tokens.1,
                    tokens.2,
                    tokens.3,
                    created_at,
                    json!({ "granularity": granularity }).to_string()
                ],
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        })
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_proxy_row(
        db: &SqliteDbState,
        request_id: &str,
        provider_id: &str,
        app_type: &str,
        model: &str,
        tokens: (i64, i64, i64, i64),
        created_at: i64,
        status_code: i64,
        stream_outcome: Option<&str>,
        duration_ms: Option<i64>,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, request_model,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    status_code, stream_outcome, created_at, data_source, request_kind,
                    duration_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'proxy',
                           'request', ?12)",
                params![
                    request_id,
                    provider_id,
                    app_type,
                    model,
                    tokens.0,
                    tokens.1,
                    tokens.2,
                    tokens.3,
                    status_code,
                    stream_outcome,
                    created_at,
                    duration_ms
                ],
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        })
        .unwrap();
    }

    fn save_ledger_record(
        db: &SqliteDbState,
        source_id: &str,
        record_id: &str,
        envelope_id: Option<&str>,
        matched_proxy_id: Option<&str>,
    ) {
        let mut state = SourceState::default();
        state.records.insert(
            record_id.to_string(),
            ImportedRecord {
                envelope_id: envelope_id.map(str::to_string),
                matched_proxy_id: matched_proxy_id.map(str::to_string),
                ..Default::default()
            },
        );
        db.with_conn(|conn| save_state(conn, source_id, &state))
            .unwrap();
    }

    fn row_counts(db: &SqliteDbState) -> (i64, i64) {
        db.with_conn(|conn| {
            let usage: i64 = conn
                .query_row("SELECT COUNT(*) FROM proxy_request_logs", [], |row| row.get(0))
                .map_err(|error| error.to_string())?;
            let ledger: i64 = conn
                .query_row("SELECT COUNT(*) FROM usage_session_state", [], |row| row.get(0))
                .map_err(|error| error.to_string())?;
            Ok((usage, ledger))
        })
        .unwrap()
    }

    #[test]
    fn an_exact_envelope_match_is_reported_with_the_shared_grace_window() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:claude:sess-1",
            "claude",
            "claude-x",
            (100, 50, 0, 0),
            1_000_000,
            "request",
        );
        save_ledger_record(
            &db,
            "claude:src",
            "SESSION:claude:sess-1",
            Some("msg-1"),
            None,
        );
        insert_proxy_row(
            &db,
            "SESSION:msg-1",
            "p1",
            "claude",
            "claude-x",
            (100, 50, 0, 0),
            1_000_002,
            200,
            Some("completed"),
            Some(500),
        );

        let report = diagnose_session_dedupe(
            &db,
            Some(&GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Claude)),
            20,
        )
        .unwrap();
        assert_eq!(report.total_inspected, 1);
        assert_eq!(report.matched_count, 1);
        assert_eq!(report.unmatched_count, 0);
        assert_eq!(
            report.window_start_grace_secs,
            PROXY_MATCH_START_GRACE_SECONDS
        );
        assert_eq!(report.window_end_grace_secs, PROXY_MATCH_END_GRACE_SECONDS);
        let item = &report.items[0];
        assert_eq!(item.outcome, "matched_envelope_exact");
        assert_eq!(item.matched_proxy_id.as_deref(), Some("SESSION:msg-1"));
        assert!(item.has_envelope_id);
        assert!(item.unmatched_reason.is_none());
        assert!(item.nearby_candidates.is_empty());
    }

    #[test]
    fn a_ledger_recorded_match_needs_no_live_proxy_row() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:msg-archived",
            "claude",
            "claude-x",
            (10, 20, 0, 0),
            2_000_000,
            "request",
        );
        save_ledger_record(
            &db,
            "claude:src",
            "SESSION:msg-archived",
            Some("msg-archived"),
            Some("SESSION:msg-archived"),
        );

        let report = diagnose_session_dedupe(&db, None, 20).unwrap();
        assert_eq!(report.matched_count, 1);
        assert_eq!(report.items[0].outcome, "matched_recorded");
        assert_eq!(
            report.items[0].matched_proxy_id.as_deref(),
            Some("SESSION:msg-archived")
        );
        assert!(report.items[0].nearby_candidates.is_empty());
    }

    #[test]
    fn equal_usage_in_the_execution_window_matches_heuristically() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:claude:s1",
            "claude",
            "provider/claude-x",
            (10, 20, 30, 40),
            3_000_000,
            "request",
        );
        insert_proxy_row(
            &db,
            "gw-1",
            "p1",
            "claude",
            "claude-x",
            (10, 20, 30, 40),
            3_000_000,
            200,
            Some("completed"),
            Some(0),
        );

        let report = diagnose_session_dedupe(&db, None, 20).unwrap();
        let item = &report.items[0];
        assert_eq!(item.outcome, "matched_heuristic");
        assert_eq!(item.matched_proxy_id.as_deref(), Some("gw-1"));
        assert!(!item.has_envelope_id);
        assert_eq!(report.matched_count, 1);
    }

    #[test]
    fn an_unmatched_row_lists_nearby_candidates_and_exact_mismatch_reasons() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:claude:s2",
            "claude",
            "claude-x",
            (10, 20, 0, 0),
            4_000_000,
            "request",
        );
        insert_proxy_row(
            &db,
            "gw-2",
            "p1",
            "claude",
            "claude-x",
            (11, 20, 0, 0),
            4_000_004,
            200,
            Some("completed"),
            Some(0),
        );
        insert_proxy_row(
            &db,
            "gw-3",
            "p1",
            "claude",
            "claude-x",
            (10, 21, 0, 0),
            4_000_000,
            500,
            None,
            Some(2000),
        );

        let report = diagnose_session_dedupe(&db, None, 20).unwrap();
        assert_eq!(report.matched_count, 0);
        assert_eq!(report.unmatched_count, 1);
        let item = &report.items[0];
        assert_eq!(item.outcome, "unmatched");
        assert_eq!(item.unmatched_reason.as_deref(), Some("proxy_mismatch"));
        assert_eq!(item.nearby_candidates.len(), 2);
        let nearest = &item.nearby_candidates[0];
        // Ordered by absolute time delta: the same-second row comes first.
        assert_eq!(nearest.proxy_request_id, "gw-3");
        assert_eq!(nearest.time_delta_secs, 0);
        assert_eq!(
            nearest.mismatch_reasons,
            vec![
                "status_not_completed".to_string(),
                "token_mismatch".to_string(),
            ]
        );

        let farther = &item.nearby_candidates[1];
        assert_eq!(farther.proxy_request_id, "gw-2");
        assert_eq!(farther.time_delta_secs, -4);
        assert_eq!(farther.mismatch_reasons, vec!["token_mismatch".to_string()]);
        assert!(!farther.has_envelope_id);
    }

    #[test]
    fn a_proxy_row_claimed_by_another_record_is_reported_as_such() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:claude:s3",
            "claude",
            "claude-x",
            (5, 5, 0, 0),
            5_000_000,
            "request",
        );
        save_ledger_record(
            &db,
            "claude:other",
            "SESSION:claude:other-record",
            None,
            Some("gw-4"),
        );
        insert_proxy_row(
            &db,
            "gw-4",
            "p1",
            "claude",
            "claude-x",
            (5, 5, 0, 0),
            5_000_000,
            200,
            Some("completed"),
            Some(0),
        );

        let report = diagnose_session_dedupe(&db, None, 20).unwrap();
        let item = &report
            .items
            .iter()
            .find(|item| item.request_id == "SESSION:claude:s3")
            .expect("session row");
        assert_eq!(item.outcome, "unmatched");
        assert_eq!(
            item.unmatched_reason.as_deref(),
            Some("already_claimed_by_other_record")
        );
        let candidate = &item.nearby_candidates[0];
        assert_eq!(
            candidate.claimed_by_record_id.as_deref(),
            Some("SESSION:claude:other-record")
        );
        assert!(candidate
            .mismatch_reasons
            .contains(&"already_claimed".to_string()));
    }

    #[test]
    fn non_heuristic_granularity_and_zero_tokens_are_named() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:claude:turn",
            "claude",
            "claude-x",
            (10, 10, 0, 0),
            6_000_000,
            "turn",
        );
        insert_session_row(
            &db,
            "SESSION:claude:zero",
            "claude",
            "claude-x",
            (0, 0, 0, 0),
            6_000_001,
            "request",
        );

        let report = diagnose_session_dedupe(&db, None, 20).unwrap();
        let by_id = |id: &str| {
            report
                .items
                .iter()
                .find(|item| item.request_id == id)
                .unwrap()
        };
        assert_eq!(
            by_id("SESSION:claude:turn").unmatched_reason.as_deref(),
            Some("non_request_granularity")
        );
        assert_eq!(
            by_id("SESSION:claude:zero").unmatched_reason.as_deref(),
            Some("zero_tokens")
        );
        assert_eq!(by_id("SESSION:claude:turn").granularity, "turn");
        // No proxy rows exist, so no candidate is invented.
        assert!(by_id("SESSION:claude:turn").nearby_candidates.is_empty());
    }

    #[test]
    fn the_cli_filter_and_limit_select_the_expected_session_rows() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:claude:old",
            "claude",
            "claude-x",
            (10, 10, 0, 0),
            7_000_000,
            "request",
        );
        insert_session_row(
            &db,
            "SESSION:claude:new",
            "claude",
            "claude-x",
            (10, 10, 0, 0),
            7_000_001,
            "request",
        );
        insert_session_row(
            &db,
            "SESSION:codex:s",
            "codex",
            "gpt-x",
            (10, 10, 0, 0),
            7_000_002,
            "request",
        );

        let filtered = diagnose_session_dedupe(
            &db,
            Some(&GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Codex)),
            20,
        )
        .unwrap();
        assert_eq!(filtered.total_inspected, 1);
        assert_eq!(filtered.items[0].request_id, "SESSION:codex:s");

        let limited = diagnose_session_dedupe(
            &db,
            Some(&GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Claude)),
            1,
        )
        .unwrap();
        assert_eq!(limited.total_inspected, 1);
        assert_eq!(limited.items[0].request_id, "SESSION:claude:new");

        // `limit=0` is clamped to one row.
        let clamped = diagnose_session_dedupe(
            &db,
            Some(&GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Claude)),
            0,
        )
        .unwrap();
        assert_eq!(clamped.total_inspected, 1);
    }

    #[test]
    fn unknown_historical_app_type_reports_explicit_unmatched_reason() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:legacy_tool:1",
            "legacy_tool",
            "model-a",
            (10, 5, 0, 0),
            9_000_000,
            "request",
        );
        let report = diagnose_session_dedupe(&db, None, 20).unwrap();
        assert_eq!(report.total_inspected, 1);
        assert_eq!(report.unmatched_count, 1);
        assert_eq!(report.items[0].outcome, "unmatched");
        assert_eq!(
            report.items[0].unmatched_reason.as_deref(),
            Some("unknown_app_type")
        );
    }

    #[test]
    fn the_diagnostic_is_read_only() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_session_row(
            &db,
            "SESSION:claude:ro",
            "claude",
            "claude-x",
            (10, 10, 0, 0),
            8_000_000,
            "request",
        );
        save_ledger_record(&db, "claude:src", "SESSION:claude:ro", Some("ro"), None);
        insert_proxy_row(
            &db,
            "gw-ro",
            "p1",
            "claude",
            "claude-x",
            (10, 10, 0, 0),
            8_000_000,
            200,
            Some("completed"),
            Some(0),
        );
        let before = row_counts(&db);
        let report = diagnose_session_dedupe(&db, None, 20).unwrap();
        assert_eq!(report.total_inspected, 1);
        assert_eq!(row_counts(&db), before);
    }
}
