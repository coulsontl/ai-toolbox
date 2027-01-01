//! Deterministic performance regressions for the session-import cache and gate
//! pipeline. Assertions use query plans, SQLite VM step counters, test call
//! metrics and real database rows instead of wall-clock thresholds.

use super::super::state_cache;
use super::super::*;
use super::{claude_message, count, relative_iso_timestamp, run_sync, write_jsonl, NOW, THEN};
use rusqlite::{params, Connection, StatementStatus};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::Path;

fn explain_plan(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<String>, String> {
    let mut statement = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(params, |row| row.get::<_, String>(3))
        .map_err(|error| error.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())
}

fn query_rows_and_steps(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<(Vec<String>, i32), String> {
    let mut statement = conn.prepare(sql).map_err(|error| error.to_string())?;
    let before = statement.get_status(StatementStatus::VmStep);
    let rows = statement
        .query_map(params, |row| row.get::<_, String>(0))
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let steps = statement.get_status(StatementStatus::VmStep) - before;
    Ok((rows, steps))
}

#[allow(clippy::too_many_arguments)]
fn insert_proxy_request_row(
    db: &SqliteDbState,
    request_id: &str,
    app_type: &str,
    provider_id: &str,
    model: &str,
    tokens: (i64, i64, i64, i64),
    created_at: i64,
    duration_ms: i64,
    stream_outcome: Option<&str>,
) {
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO proxy_request_logs (
                request_id, provider_id, app_type, model,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                created_at, duration_ms, status_code, stream_outcome, request_kind, data_source
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 200, ?11, 'request', 'proxy')",
            params![
                request_id,
                provider_id,
                app_type,
                model,
                tokens.0,
                tokens.1,
                tokens.2,
                tokens.3,
                created_at,
                duration_ms,
                stream_outcome,
            ],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
}

fn insert_session_request_row(
    db: &SqliteDbState,
    request_id: &str,
    app_type: &str,
    model: &str,
    tokens: (i64, i64, i64, i64),
    created_at: i64,
) {
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO proxy_request_logs (
                request_id, provider_id, app_type, model,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                created_at, request_kind, data_source
             ) VALUES (?1, 'session', ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'request', 'session')",
            params![
                request_id,
                app_type,
                model,
                tokens.0,
                tokens.1,
                tokens.2,
                tokens.3,
                created_at,
            ],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
}

fn state_with_records(record_ids: &[&str]) -> SourceState {
    let mut state = SourceState::default();
    for record_id in record_ids {
        state
            .records
            .insert((*record_id).to_string(), ImportedRecord::default());
    }
    state
}

fn write_desktop_audit_fixture(root: &Path, timestamp: i64) {
    let audit = root.join("local-session/audit.jsonl");
    fs::create_dir_all(audit.parent().unwrap()).unwrap();
    let mut message = claude_message("desktop-message", 10);
    message["timestamp"] = json!(timestamp);
    message["sessionId"] = json!("desktop-session");
    let result = json!({
        "type": "result",
        "uuid": "desktop-result",
        "session_id": "desktop-session",
        "timestamp": timestamp,
        "modelCalls": 1,
        "usage": message["message"]["usage"],
        "modelUsage": {
            "usage-test-model": {
                "inputTokens": 100,
                "outputTokens": 10,
                "cacheReadInputTokens": 80,
                "cacheCreationInputTokens": 20
            }
        },
        "total_cost_usd": 0.002
    });
    write_jsonl(&audit, &[result]);
}

#[test]
fn late_proxy_reconcile_short_circuits_without_proxy_rows_on_large_session_history() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    db.with_conn(|conn| {
        conn.execute_batch(
            "WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM numbers WHERE n<8000)
             INSERT INTO proxy_request_logs
                (request_id, provider_id, app_type, model, input_tokens, output_tokens,
                 cache_read_tokens, cache_creation_tokens, created_at, request_kind, data_source)
             SELECT 'SESSION:codex:session:native-' || n, 'session', 'codex', 'gpt-5',
                    100, 10, 80, 0, 1800000000 + n, 'request', 'session'
             FROM numbers;",
        )
        .map_err(|error| error.to_string())?;
        let plan = explain_plan(conn, LATE_PROXY_UNCLAIMED_LOOKUP, [])?;
        assert!(
            plan.iter().any(|line| {
                line.contains("idx_proxy_native_match")
                    || line.contains("idx_request_logs_proxy_envelope")
            }),
            "the unclaimed probe must stay on a proxy-only partial index: {plan:?}"
        );
        let (rows, steps) = query_rows_and_steps(conn, LATE_PROXY_UNCLAIMED_LOOKUP, [])?;
        assert!(rows.is_empty(), "session history must never appear as proxy rows");
        assert!(
            steps < 200,
            "{steps} VM steps; the probe must not scan session history"
        );
        Ok(())
    })
    .unwrap();

    state_cache::test_reset_cache_metrics(&db);
    let mut ledger = LazyLedger::open(&db).unwrap();
    let updated = reconcile_late_proxy_rows_lazy(&db, &mut ledger).unwrap();
    ledger.finish();
    assert_eq!(updated, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.load_prefix_calls, 0);
    assert_eq!(metrics.load_single_state_calls, 0);
}

#[test]
fn late_proxy_reconcile_merges_distant_windows_without_scanning_the_gap() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let t0 = 1_800_000_000_i64;
    let t1 = t0 + 60 * 86_400;
    let gap_rows = 5_000_i64;
    let tokens = (100, 10, 80, 0);
    insert_proxy_request_row(
        &db,
        "gw-window-a",
        "gemini",
        "provider",
        "gemini-2.5-pro",
        tokens,
        t0,
        1_000,
        Some("completed"),
    );
    insert_proxy_request_row(
        &db,
        "gw-window-b",
        "gemini",
        "provider",
        "gemini-2.5-pro",
        tokens,
        t1,
        1_000,
        Some("completed"),
    );
    insert_session_request_row(
        &db,
        "SESSION:window-a",
        "gemini",
        "gemini-2.5-pro",
        tokens,
        t0,
    );
    insert_session_request_row(
        &db,
        "SESSION:window-b",
        "gemini",
        "gemini-2.5-pro",
        tokens,
        t1,
    );
    db.with_conn(|conn| {
        conn.execute_batch(&format!(
            "WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM numbers WHERE n<{gap_rows})
             INSERT INTO proxy_request_logs
                (request_id, provider_id, app_type, model, input_tokens, output_tokens,
                 cache_read_tokens, cache_creation_tokens, created_at, request_kind, data_source)
             SELECT 'SESSION:gap-' || n, 'session', 'gemini', 'gemini-2.5-pro',
                    999, 999, 0, 0, {t0} + 100 + n, 'request', 'session'
             FROM numbers;"
        ))
        .map_err(|error| error.to_string())?;
        let plan = explain_plan(
            conn,
            LATE_PROXY_WINDOW_LOOKUP,
            params!["gemini", t0 - 11, t0 + 30],
        )?;
        assert!(
            plan.iter()
                .any(|line| line.contains("idx_request_logs_app_created_at")),
            "the window lookup must use the app_type/created_at index: {plan:?}"
        );
        let (rows, steps) = query_rows_and_steps(
            conn,
            LATE_PROXY_WINDOW_LOOKUP,
            params!["gemini", t0 - 11, t0 + 30],
        )?;
        assert_eq!(rows, vec!["SESSION:window-a".to_string()]);
        assert!(
            steps < 200,
            "{steps} VM steps; a bounded window must not walk the {gap_rows}-row gap"
        );
        let (rows, steps) = query_rows_and_steps(
            conn,
            LATE_PROXY_WINDOW_LOOKUP,
            params!["gemini", t1 - 11, t1 + 30],
        )?;
        assert_eq!(rows, vec!["SESSION:window-b".to_string()]);
        assert!(steps < 200, "{steps} VM steps for the second window");
        Ok(())
    })
    .unwrap();

    db.with_conn(|conn| {
        save_state(
            conn,
            "gemini:window-a",
            &state_with_records(&["SESSION:window-a"]),
        )?;
        save_state(
            conn,
            "gemini:window-b",
            &state_with_records(&["SESSION:window-b"]),
        )
    })
    .unwrap();

    state_cache::test_reset_cache_metrics(&db);
    let mut ledger = LazyLedger::open(&db).unwrap();
    let updated = reconcile_late_proxy_rows_lazy(&db, &mut ledger).unwrap();
    ledger.finish();
    assert_eq!(updated, 2);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.load_prefix_calls, 1);
    assert_eq!(metrics.load_prefix_rows, 2);
    assert_eq!(metrics.load_single_state_calls, 0);

    db.with_conn(|conn| {
        let remaining_sessions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_request_logs WHERE data_source = 'session'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(
            remaining_sessions, gap_rows,
            "only the two matched window rows may be removed"
        );
        let proxies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_request_logs WHERE data_source = 'proxy'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(proxies, 2);
        Ok(())
    })
    .unwrap();
    let states = load_states(&db).unwrap();
    assert_eq!(
        states["gemini:window-a"].records["SESSION:window-a"]
            .matched_proxy_id
            .as_deref(),
        Some("gw-window-a")
    );
    assert_eq!(
        states["gemini:window-b"].records["SESSION:window-b"]
            .matched_proxy_id
            .as_deref(),
        Some("gw-window-b")
    );
}

#[test]
fn merge_time_windows_merges_overlapping_and_adjacent_ranges() {
    let mut windows = vec![(10, 20), (0, 5), (6, 9), (30, 40), (35, 50), (100, 110)];
    merge_time_windows(&mut windows);
    assert_eq!(windows, vec![(0, 20), (30, 50), (100, 110)]);

    let mut disjoint = vec![(500, 510), (0, 10)];
    merge_time_windows(&mut disjoint);
    assert_eq!(disjoint, vec![(0, 10), (500, 510)]);
}

#[test]
fn late_proxy_reconcile_matches_envelopes_without_a_time_window() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let t0 = 1_800_000_000_i64;
    let far_away = t0 + 30 * 86_400;
    let codex_session_id = "SESSION:codex:session:env-codex";
    let claude_session_id = "SESSION:claude:session:env-claude-row";
    insert_session_request_row(
        &db,
        codex_session_id,
        "codex",
        "native-codex-model",
        (100, 10, 80, 0),
        t0,
    );
    insert_session_request_row(
        &db,
        claude_session_id,
        "claude",
        "native-claude-model",
        (200, 20, 40, 5),
        t0,
    );
    // Same envelopes, but a month later and with completely different
    // heuristic fields: only the envelope identity can match them.
    insert_proxy_request_row(
        &db,
        "SESSION:codex:provider:env-codex",
        "codex",
        "provider",
        "proxy-codex-model",
        (1, 1, 0, 0),
        far_away,
        1_000,
        Some("completed"),
    );
    insert_proxy_request_row(
        &db,
        "SESSION:claude-env-1",
        "claude",
        "provider",
        "proxy-claude-model",
        (1, 1, 0, 0),
        far_away,
        1_000,
        Some("completed"),
    );

    let mut codex_state = state_with_records(&[codex_session_id]);
    codex_state
        .records
        .get_mut(codex_session_id)
        .unwrap()
        .envelope_id = Some("env-codex".to_string());
    let mut claude_state = state_with_records(&[claude_session_id]);
    claude_state
        .records
        .get_mut(claude_session_id)
        .unwrap()
        .envelope_id = Some("claude-env-1".to_string());
    db.with_conn(|conn| {
        save_state(conn, "codex:session-env", &codex_state)?;
        save_state(conn, "claude:session-env", &claude_state)
    })
    .unwrap();

    state_cache::test_reset_cache_metrics(&db);
    let mut ledger = LazyLedger::open(&db).unwrap();
    let updated = reconcile_late_proxy_rows_lazy(&db, &mut ledger).unwrap();
    ledger.finish();
    assert_eq!(updated, 2);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.load_prefix_calls, 2);
    assert_eq!(metrics.load_prefix_rows, 2);
    assert_eq!(metrics.load_single_state_calls, 0);

    db.with_conn(|conn| {
        let sessions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_request_logs WHERE data_source = 'session'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(sessions, 0, "matched session duplicates must be deleted");
        let proxies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_request_logs WHERE data_source = 'proxy'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(proxies, 2);
        Ok(())
    })
    .unwrap();
    let states = load_states(&db).unwrap();
    assert_eq!(
        states["codex:session-env"].records[codex_session_id]
            .matched_proxy_id
            .as_deref(),
        Some("SESSION:codex:provider:env-codex")
    );
    assert_eq!(
        states["claude:session-env"].records[claude_session_id]
            .matched_proxy_id
            .as_deref(),
        Some("SESSION:claude-env-1")
    );
}

#[test]
fn late_proxy_reconcile_matches_across_workbuddy_and_codebuddy_spellings() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let t0 = 1_800_000_000_i64;
    let far_away = t0 + 30 * 86_400;
    let wb_envelope_session = "SESSION:workbuddy:message:msg-wb-env";
    let cb_envelope_session = "SESSION:codebuddy:message:msg-cb-env";
    let wb_heuristic_session = "SESSION:workbuddy:message:msg-wb-heur";
    let cb_heuristic_session = "SESSION:codebuddy:message:msg-cb-heur";

    // Envelope-matched rows: proxy rows use the gateway spelling
    // (`workbuddy_desktop` / `codebuddy_cli`), session rows use the usage
    // spelling (`workbuddy` / `codebuddy`), and the timestamps are a month
    // apart with unrelated token counts.
    insert_session_request_row(
        &db,
        wb_envelope_session,
        "workbuddy",
        "wb-native-model",
        (600, 100, 400, 0),
        t0,
    );
    insert_session_request_row(
        &db,
        cb_envelope_session,
        "codebuddy",
        "cb-native-model",
        (500, 50, 100, 0),
        t0,
    );
    insert_proxy_request_row(
        &db,
        "SESSION:workbuddy_desktop:provider:wb-env",
        "workbuddy_desktop",
        "provider",
        "wb-proxy-model",
        (1, 1, 0, 0),
        far_away,
        1_000,
        Some("completed"),
    );
    insert_proxy_request_row(
        &db,
        "SESSION:codebuddy_cli:provider:cb-env",
        "codebuddy_cli",
        "provider",
        "cb-proxy-model",
        (1, 1, 0, 0),
        far_away,
        1_000,
        Some("completed"),
    );

    // Heuristic-matched rows: same model and tokens, proxy rows use the
    // gateway spelling and session rows use the usage spelling.
    insert_session_request_row(
        &db,
        wb_heuristic_session,
        "workbuddy",
        "wb-heur-model",
        (700, 70, 300, 0),
        t0,
    );
    insert_session_request_row(
        &db,
        cb_heuristic_session,
        "codebuddy",
        "cb-heur-model",
        (800, 80, 200, 0),
        t0,
    );
    insert_proxy_request_row(
        &db,
        "gw-wb-heur",
        "workbuddy_desktop",
        "provider",
        "wb-heur-model",
        (700, 70, 300, 0),
        t0,
        1_000,
        Some("completed"),
    );
    insert_proxy_request_row(
        &db,
        "gw-cb-heur",
        "codebuddy_cli",
        "provider",
        "cb-heur-model",
        (800, 80, 200, 0),
        t0,
        1_000,
        Some("completed"),
    );

    let mut wb_envelope_state = state_with_records(&[wb_envelope_session]);
    wb_envelope_state
        .records
        .get_mut(wb_envelope_session)
        .unwrap()
        .envelope_id = Some("wb-env".to_string());
    let mut cb_envelope_state = state_with_records(&[cb_envelope_session]);
    cb_envelope_state
        .records
        .get_mut(cb_envelope_session)
        .unwrap()
        .envelope_id = Some("cb-env".to_string());
    db.with_conn(|conn| {
        save_state(conn, "workbuddy:wb-env-session", &wb_envelope_state)?;
        save_state(conn, "codebuddy:cb-env-session", &cb_envelope_state)?;
        save_state(
            conn,
            "workbuddy:wb-heur-session",
            &state_with_records(&[wb_heuristic_session]),
        )?;
        save_state(
            conn,
            "codebuddy:cb-heur-session",
            &state_with_records(&[cb_heuristic_session]),
        )
    })
    .unwrap();

    state_cache::test_reset_cache_metrics(&db);
    let mut ledger = LazyLedger::open(&db).unwrap();
    let updated = reconcile_late_proxy_rows_lazy(&db, &mut ledger).unwrap();
    ledger.finish();
    assert_eq!(updated, 4);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.load_prefix_calls, 2);
    assert_eq!(metrics.load_prefix_rows, 4);
    assert_eq!(metrics.load_single_state_calls, 0);

    db.with_conn(|conn| {
        let sessions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_request_logs WHERE data_source = 'session'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(sessions, 0);
        let proxies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM proxy_request_logs WHERE data_source = 'proxy'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(proxies, 4);
        Ok(())
    })
    .unwrap();
    let states = load_states(&db).unwrap();
    assert_eq!(
        states["workbuddy:wb-env-session"].records[wb_envelope_session]
            .matched_proxy_id
            .as_deref(),
        Some("SESSION:workbuddy_desktop:provider:wb-env")
    );
    assert_eq!(
        states["codebuddy:cb-env-session"].records[cb_envelope_session]
            .matched_proxy_id
            .as_deref(),
        Some("SESSION:codebuddy_cli:provider:cb-env")
    );
    assert_eq!(
        states["workbuddy:wb-heur-session"].records[wb_heuristic_session]
            .matched_proxy_id
            .as_deref(),
        Some("gw-wb-heur")
    );
    assert_eq!(
        states["codebuddy:cb-heur-session"].records[cb_heuristic_session]
            .matched_proxy_id
            .as_deref(),
        Some("gw-cb-heur")
    );
}

#[test]
fn lazy_ledger_warms_once_and_serves_idle_syncs_without_state_reads() {
    let _hold = state_cache::test_hold_cache_invalidations();
    let root = tempfile::tempdir().unwrap();
    write_jsonl(&root.path().join("session.jsonl"), &[claude_message("msg-1", 10)]);
    let db = SqliteDbState::in_memory_for_test().unwrap();
    state_cache::test_reset_cache_metrics(&db);
    let first = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(first.failed_files, 0, "{first:?}");
    assert_eq!(first.inserted_records, 1);
    assert_eq!(
        state_cache::test_cache_metrics(&db).build_index_calls,
        1
    );

    state_cache::test_reset_cache_metrics(&db);
    for _ in 0..3 {
        let idle = run_sync(&db, GatewayUsageTool::Claude, root.path());
        assert_eq!(idle.failed_files, 0, "{idle:?}");
        assert_eq!(idle.inserted_records, 0);
        assert_eq!(idle.updated_records, 0);
        assert_eq!(idle.parsed_records, 0);
    }
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(metrics.load_single_state_calls, 0);
    assert_eq!(metrics.load_prefix_calls, 0);
    assert_eq!(count(&db), 1);
}

#[test]
fn lazy_ledger_reloads_only_the_changed_source_file() {
    let _hold = state_cache::test_hold_cache_invalidations();
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("session.jsonl");
    write_jsonl(&file, &[claude_message("msg-1", 10)]);
    let db = SqliteDbState::in_memory_for_test().unwrap();
    state_cache::test_reset_cache_metrics(&db);
    let first = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(first.inserted_records, 1);
    let idle = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(idle.inserted_records, 0);
    assert_eq!(idle.updated_records, 0);

    // Rewrite the same response with a different output count: only this
    // source row is loaded; the cached index is never rebuilt.
    state_cache::test_reset_cache_metrics(&db);
    write_jsonl(&file, &[claude_message("msg-1", 300)]);
    let changed = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(changed.failed_files, 0, "{changed:?}");
    assert_eq!(changed.updated_records, 1);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(metrics.load_single_state_calls, 1);
    assert_eq!(metrics.load_prefix_calls, 1);
}

#[test]
fn lazy_ledger_rebuild_clears_and_rebuilds_the_cached_index() {
    let root = tempfile::tempdir().unwrap();
    write_jsonl(&root.path().join("session.jsonl"), &[claude_message("msg-1", 10)]);
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let first = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(first.inserted_records, 1);

    state_cache::test_reset_cache_metrics(&db);
    let rebuilt = rebuild_sources(
        &db,
        &[(GatewayUsageTool::Claude, root.path().to_path_buf())],
        &[GatewayUsageTool::Claude],
        NOW,
    )
    .unwrap();
    assert_eq!(rebuilt.failed_files, 0, "{rebuilt:?}");
    assert_eq!(rebuilt.inserted_records, 1);
    assert_eq!(count(&db), 1);
    assert_eq!(
        state_cache::test_cache_metrics(&db).build_index_calls,
        1,
        "clear_imported_usage must invalidate the cached index"
    );
    let states = load_states(&db).unwrap();
    assert!(
        states["claude:session"]
            .records
            .contains_key("SESSION:msg-1"),
        "the rebuilt ledger must contain the re-imported record"
    );

    // The rebuilt index serves the following idle pass without another rebuild.
    let _hold = state_cache::test_hold_cache_invalidations();
    run_sync(&db, GatewayUsageTool::Claude, root.path());
    state_cache::test_reset_cache_metrics(&db);
    let idle = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(idle.failed_files, 0, "{idle:?}");
    assert_eq!(idle.inserted_records, 0);
    assert_eq!(idle.updated_records, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(metrics.load_single_state_calls, 0);
    assert_eq!(metrics.load_prefix_calls, 0);
}

#[test]
fn lazy_ledger_invalidate_caches_picks_up_restored_state() {
    let root = tempfile::tempdir().unwrap();
    write_jsonl(&root.path().join("session.jsonl"), &[claude_message("msg-1", 10)]);
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let hold = state_cache::test_hold_cache_invalidations();
    let first = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(first.inserted_records, 1);

    // Simulate a backup restore that removed the ledger row behind the cache's
    // back: while the cached metadata is trusted, the unchanged file is skipped.
    db.with_conn(|conn| {
        conn.execute(
            "DELETE FROM usage_session_state WHERE id = 'claude:session'",
            [],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    state_cache::test_reset_cache_metrics(&db);
    let stale = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(stale.inserted_records, 0);
    assert_eq!(stale.updated_records, 0);
    assert_eq!(state_cache::test_cache_metrics(&db).load_single_state_calls, 0);
    assert!(!load_states(&db).unwrap().contains_key("claude:session"));
    drop(hold);

    // The backup restore hook drops every cached index and advances the epoch.
    invalidate_caches();
    state_cache::test_reset_cache_metrics(&db);
    let restored = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(restored.failed_files, 0, "{restored:?}");
    assert_eq!(restored.updated_records, 1);
    assert_eq!(
        state_cache::test_cache_metrics(&db).build_index_calls,
        1
    );
    assert!(load_states(&db).unwrap().contains_key("claude:session"));
}

#[test]
fn lazy_ledger_mark_archived_invalidates_and_observes_archived_flags() {
    let root = tempfile::tempdir().unwrap();
    write_desktop_audit_fixture(root.path(), THEN);
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let hold = state_cache::test_hold_cache_invalidations();
    let first = run_sync(&db, GatewayUsageTool::ClaudeDesktop, root.path());
    assert_eq!(first.failed_files, 0, "{first:?}");
    assert_eq!(first.inserted_records, 1);
    let desktop_state_id = {
        let states = load_states(&db).unwrap();
        let mut ids = states
            .into_keys()
            .filter(|id| id.starts_with("claude_desktop:"))
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 1, "expected one claude_desktop ledger row");
        ids.remove(0)
    };
    let state_before = load_states(&db).unwrap().remove(&desktop_state_id).unwrap();
    assert_eq!(state_before.records.len(), 1);
    assert!(!state_before
        .records
        .values()
        .next()
        .unwrap()
        .accounting
        .as_ref()
        .unwrap()
        .archived);

    state_cache::test_reset_cache_metrics(&db);
    let idle = run_sync(&db, GatewayUsageTool::ClaudeDesktop, root.path());
    assert_eq!(idle.failed_files, 0, "{idle:?}");
    assert_eq!(idle.updated_records, 0);
    assert_eq!(
        state_cache::test_cache_metrics(&db).build_index_calls,
        0,
        "the desktop sync must be served from the warm index"
    );
    drop(hold);

    // Archival writes the `claude_desktop:*` ledger rows through
    // `save_state_unchecked` and must invalidate the cached index itself.
    db.with_conn(|conn| mark_archived_contributions(conn, THEN + 1))
        .unwrap();
    let archived_state = load_states(&db).unwrap().remove(&desktop_state_id).unwrap();
    assert!(archived_state
        .records
        .values()
        .next()
        .unwrap()
        .accounting
        .as_ref()
        .unwrap()
        .archived);

    state_cache::test_reset_cache_metrics(&db);
    let next = run_sync(&db, GatewayUsageTool::ClaudeDesktop, root.path());
    assert_eq!(next.failed_files, 0, "{next:?}");
    assert_eq!(next.updated_records, 0);
    assert_eq!(count(&db), 1);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(
        metrics.build_index_calls, 1,
        "mark_archived must invalidate the cached index"
    );
    assert_eq!(
        metrics.load_single_state_calls, 1,
        "the next pass must reload the archived state row from SQLite"
    );
    assert_eq!(
        metrics.load_prefix_calls, 1,
        "the desktop pass reloads the tool's ledger states for cost reconciliation"
    );
    let after_sync = load_states(&db).unwrap().remove(&desktop_state_id).unwrap();
    assert!(
        after_sync
            .records
            .values()
            .next()
            .unwrap()
            .accounting
            .as_ref()
            .unwrap()
            .archived,
        "the sync pass must keep the archived accounting flag"
    );
}

#[test]
fn lazy_ledger_direct_save_state_invalidates_the_cache() {
    let root = tempfile::tempdir().unwrap();
    write_jsonl(&root.path().join("session.jsonl"), &[claude_message("msg-1", 10)]);
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let source_id = "claude:session";
    {
        let _hold = state_cache::test_hold_cache_invalidations();
        state_cache::test_reset_cache_metrics(&db);
        let first = run_sync(&db, GatewayUsageTool::Claude, root.path());
        assert_eq!(first.inserted_records, 1);
        state_cache::test_reset_cache_metrics(&db);
        let idle = run_sync(&db, GatewayUsageTool::Claude, root.path());
        assert_eq!(idle.inserted_records, 0);
        assert_eq!(idle.updated_records, 0);
        assert_eq!(state_cache::test_cache_metrics(&db).build_index_calls, 0);
    }

    // Out-of-band ledger write through the direct helper: lower the cached
    // parser revision so the unchanged file must be re-parsed next pass.
    let mut state = load_states(&db).unwrap().remove(source_id).unwrap();
    state.parser_revision = 0;
    db.with_conn(|conn| save_state(conn, source_id, &state))
        .unwrap();

    state_cache::test_reset_cache_metrics(&db);
    let result = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(result.failed_files, 0, "{result:?}");
    assert_eq!(result.parsed_records, 1);
    assert_eq!(result.skipped_records, 1);
    assert_eq!(result.updated_records, 0);
    assert_eq!(
        state_cache::test_cache_metrics(&db).build_index_calls,
        1,
        "direct save_state must invalidate the cached index"
    );
    let repaired = load_states(&db).unwrap().remove(source_id).unwrap();
    assert_eq!(
        repaired.parser_revision,
        parsers::revision(GatewayUsageTool::Claude)
    );
}

#[test]
fn lazy_ledger_dropped_without_finish_rebuilds_from_database() {
    let root = tempfile::tempdir().unwrap();
    write_jsonl(&root.path().join("session.jsonl"), &[claude_message("msg-1", 10)]);
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let hold = state_cache::test_hold_cache_invalidations();
    state_cache::test_reset_cache_metrics(&db);
    let first = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(first.inserted_records, 1);
    assert_eq!(state_cache::test_cache_metrics(&db).build_index_calls, 1);

    // Simulate a pass that mutated the in-memory index and errored before
    // finish(): dropping the ledger must not leave those mutations cached.
    let mut dropped = LazyLedger::open(&db).unwrap();
    assert_eq!(state_cache::test_cache_metrics(&db).build_index_calls, 1);
    let mut phantom = state_with_records(&["SESSION:phantom"]);
    phantom
        .records
        .get_mut("SESSION:phantom")
        .unwrap()
        .matched_proxy_id = Some("proxy-phantom".to_string());
    dropped.record_committed("claude:phantom", phantom);
    assert!(dropped.claimed_proxies().contains_key("proxy-phantom"));
    drop(dropped);

    state_cache::test_reset_cache_metrics(&db);
    let idle = run_sync(&db, GatewayUsageTool::Claude, root.path());
    assert_eq!(idle.failed_files, 0, "{idle:?}");
    assert_eq!(idle.inserted_records, 0);
    assert_eq!(idle.updated_records, 0);
    assert_eq!(
        state_cache::test_cache_metrics(&db).build_index_calls,
        1,
        "a pass without finish() must not leave a cached index"
    );
    let ledger = LazyLedger::open(&db).unwrap();
    assert!(!ledger.has_source("claude:phantom"));
    assert!(!ledger.claimed_proxies().contains_key("proxy-phantom"));
    ledger.finish();
    drop(hold);
}

#[test]
fn phase_a_without_plugin_agents_reuses_the_warm_index() {
    let _hold = state_cache::test_hold_cache_invalidations();
    let root = tempfile::tempdir().unwrap();
    let now = Utc::now().timestamp();
    let mut message = claude_message("msg-1", 10);
    message["timestamp"] = json!(now - 60);
    write_jsonl(&root.path().join("session.jsonl"), &[message]);
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let sources = vec![(GatewayUsageTool::Claude, root.path().to_path_buf())];

    state_cache::test_reset_cache_metrics(&db);
    let first = sync_sources(&db, &sources, now, false).unwrap();
    assert_eq!(first.failed_files, 0, "{first:?}");
    assert_eq!(first.inserted_records, 1);
    assert_eq!(state_cache::test_cache_metrics(&db).build_index_calls, 1);

    state_cache::test_reset_cache_metrics(&db);
    let result = crate::host::async_runtime::block_on(import_session_usage_for_test(
        db.clone(),
        vec![GatewayUsageTool::Claude],
        sources,
        Vec::new(),
        false,
    ))
    .unwrap();
    assert_eq!(result.failed_files, 0, "{result:?}");
    assert_eq!(result.inserted_records, 0);
    assert_eq!(result.updated_records, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(
        metrics.build_index_calls, 0,
        "phase A must reuse the warm ledger index"
    );
    assert_eq!(metrics.load_single_state_calls, 0);
    assert_eq!(metrics.load_prefix_calls, 0);
}

#[test]
fn open_code_external_database_gate_tracks_wal_changes_and_pending_sessions() {
    let _hold = state_cache::test_hold_cache_invalidations();
    let root = tempfile::tempdir().unwrap();
    let native_path = root.path().join("opencode.db");
    let native = Connection::open(&native_path).unwrap();
    native
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA wal_autocheckpoint=0;
             CREATE TABLE session (id TEXT PRIMARY KEY, time_updated INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
             INSERT INTO session VALUES ('ses-1', 1);",
        )
        .unwrap();
    let message = |id: &str, output: u64, created: i64, completed: Option<i64>| {
        let mut time = json!({"created": created * 1000});
        if let Some(completed) = completed {
            time["completed"] = json!(completed * 1000);
        }
        json!({
            "id": id,
            "sessionID": "ses-1",
            "role": "assistant",
            "modelID": "native-model",
            "time": time,
            "tokens": {"input": 100, "output": output, "reasoning": 0, "cache": {"read": 80, "write": 20}},
            "cost": 0.0012
        })
    };
    native
        .execute(
            "INSERT INTO message VALUES ('msg-1', 'ses-1', ?1, 2, ?2)",
            params![THEN * 1000, message("msg-1", 10, THEN, Some(THEN)).to_string()],
        )
        .unwrap();

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let first = run_sync(&db, GatewayUsageTool::OpenCode, root.path());
    assert_eq!(first.failed_files, 0, "{first:?}");
    assert_eq!(first.scanned_files, 1);
    assert_eq!(first.inserted_records, 1);

    // Unchanged main database and WAL, no pending session: the external
    // database is not opened again.
    let stamp_before = sqlite_file_stamp(&native_path).unwrap();
    let idle = run_sync(&db, GatewayUsageTool::OpenCode, root.path());
    assert_eq!(idle.failed_files, 0, "{idle:?}");
    assert_eq!(idle.scanned_files, 0);
    assert_eq!(idle.inserted_records, 0);

    // Append a settled message in WAL mode without checkpointing: the main
    // database file stays byte- and mtime-identical while the WAL changes.
    native
        .execute(
            "INSERT INTO message VALUES ('msg-2', 'ses-1', ?1, 3, ?2)",
            params![
                (THEN + 1) * 1000,
                message("msg-2", 20, THEN + 1, Some(THEN + 1)).to_string()
            ],
        )
        .unwrap();
    let stamp_after = sqlite_file_stamp(&native_path).unwrap();
    assert_eq!(
        stamp_after.db_modified_nanos, stamp_before.db_modified_nanos,
        "a WAL append must not touch the main database file"
    );
    assert_eq!(stamp_after.db_size, stamp_before.db_size);
    assert!(
        stamp_after.wal_exists && stamp_after.wal_size != stamp_before.wal_size,
        "the WAL sidecar must carry the new write: {stamp_before:?} -> {stamp_after:?}"
    );
    let wal_update = run_sync(&db, GatewayUsageTool::OpenCode, root.path());
    assert_eq!(wal_update.failed_files, 0, "{wal_update:?}");
    assert_eq!(wal_update.scanned_files, 1);
    assert_eq!(wal_update.inserted_records, 1);
    assert_eq!(count(&db), 2);
    assert_eq!(
        run_sync(&db, GatewayUsageTool::OpenCode, root.path()).scanned_files,
        0
    );

    // A pending message without `time.completed` keeps the session unfinished.
    native
        .execute(
            "INSERT INTO message VALUES ('msg-3', 'ses-1', ?1, 4, ?2)",
            params![
                (THEN + 2) * 1000,
                message("msg-3", 30, THEN + 2, None).to_string()
            ],
        )
        .unwrap();
    let pending_sync = run_sync(&db, GatewayUsageTool::OpenCode, root.path());
    assert_eq!(pending_sync.failed_files, 0, "{pending_sync:?}");
    assert_eq!(pending_sync.scanned_files, 1);
    assert_eq!(pending_sync.inserted_records, 0);
    assert!(load_states(&db).unwrap()["opencode:session:ses-1"].pending);

    // Even with unchanged files, a pending session forces a re-check.
    let recheck = run_sync(&db, GatewayUsageTool::OpenCode, root.path());
    assert_eq!(recheck.failed_files, 0, "{recheck:?}");
    assert_eq!(recheck.scanned_files, 1);
    assert_eq!(recheck.inserted_records, 0);

    // Completing the message imports it, clears pending, and closes the gate.
    native
        .execute(
            "UPDATE message SET data = ?1 WHERE id = 'msg-3'",
            [message("msg-3", 30, THEN + 2, Some(THEN + 2)).to_string()],
        )
        .unwrap();
    let settled = run_sync(&db, GatewayUsageTool::OpenCode, root.path());
    assert_eq!(settled.failed_files, 0, "{settled:?}");
    assert_eq!(settled.scanned_files, 1);
    assert_eq!(settled.inserted_records, 1);
    assert!(!load_states(&db).unwrap()["opencode:session:ses-1"].pending);
    assert_eq!(count(&db), 3);
    assert_eq!(
        run_sync(&db, GatewayUsageTool::OpenCode, root.path()).scanned_files,
        0
    );
}

#[test]
fn qoder_fork_run_gate_skips_index_and_log_reads_until_a_run_changes() {
    let _hold = state_cache::test_hold_cache_invalidations();
    let dir = tempfile::tempdir().unwrap();
    let projects = dir.path().join("projects");
    let run_dir = dir.path().join("logs/runs/run-001");
    fs::create_dir_all(&projects).unwrap();
    fs::create_dir_all(&run_dir).unwrap();
    let fork_line = |timestamp: &str, request_id: &str, input: u64, output: u64| {
        format!(
            "{timestamp} INFO  fork.agent.completed fork_label=\"compact\" session=fork-session request_id={request_id} model=qfmodel input_tokens={input} output_tokens={output} cache_read_input_tokens=0"
        )
    };
    fs::write(
        run_dir.join("qodercli.log"),
        fork_line(&relative_iso_timestamp(60), "fork-gate-1", 100, 10),
    )
    .unwrap();

    let db = SqliteDbState::in_memory_for_test().unwrap();
    state_cache::test_reset_cache_metrics(&db);
    let first = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(first.failed_files, 0, "{first:?}");
    assert_eq!(first.scanned_files, 1);
    assert_eq!(first.inserted_records, 1);
    assert_eq!(count(&db), 1);
    assert_eq!(
        state_cache::test_cache_metrics(&db).probe("load_existing_qoder_index"),
        1
    );

    state_cache::test_reset_cache_metrics(&db);
    let idle = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(idle.failed_files, 0, "{idle:?}");
    assert_eq!(idle.scanned_files, 0);
    assert_eq!(idle.inserted_records, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(metrics.load_single_state_calls, 0);
    assert_eq!(metrics.load_prefix_calls, 0);
    assert_eq!(
        metrics.probe("load_existing_qoder_index"),
        0,
        "an unchanged run must skip the existing Qoder index load"
    );

    // Appending a settled call to an existing run re-scans only that run.
    let mut append = fs::OpenOptions::new()
        .append(true)
        .open(run_dir.join("qodercli.log"))
        .unwrap();
    writeln!(
        append,
        "{}",
        fork_line(&relative_iso_timestamp(30), "fork-gate-2", 200, 20)
    )
    .unwrap();
    drop(append);
    let appended = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(appended.failed_files, 0, "{appended:?}");
    assert_eq!(appended.scanned_files, 1);
    assert_eq!(appended.inserted_records, 1);
    assert_eq!(
        state_cache::test_cache_metrics(&db).probe("load_existing_qoder_index"),
        1
    );
    assert_eq!(count(&db), 2);

    // A new run directory is discovered on the next pass.
    state_cache::test_reset_cache_metrics(&db);
    let run_two = dir.path().join("logs/runs/run-002");
    fs::create_dir_all(&run_two).unwrap();
    fs::write(
        run_two.join("qodercli.log"),
        fork_line(&relative_iso_timestamp(20), "fork-gate-3", 300, 30),
    )
    .unwrap();
    let added = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(added.failed_files, 0, "{added:?}");
    assert_eq!(added.scanned_files, 1);
    assert_eq!(added.inserted_records, 1);
    assert_eq!(
        state_cache::test_cache_metrics(&db).probe("load_existing_qoder_index"),
        1
    );
    assert_eq!(count(&db), 3);
}
