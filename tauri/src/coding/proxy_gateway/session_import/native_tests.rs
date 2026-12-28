use super::*;
use crate::coding::proxy_gateway::types::{
    GatewayUsageTool, GatewayUsageToolFilter, SessionUsageGranularity,
};

#[path = "cost_tests.rs"]
mod cost_tests;

fn pi_message(id: &str, input: u64, output: u64) -> Value {
    json!({"type":"message","id":id,"timestamp":THEN,
        "message":{"role":"assistant","model":"native-test-model","provider":"historical-provider",
            "usage":{"input":input,"output":output,"cacheRead":80,"cacheWrite":20,
                "reasoningTokens":7,"totalTokens":input+output+100,"cost":{"total":0.0123}}}})
}

#[test]
fn pi_and_omp_usage_round_trip_preserves_native_tokens_cost_and_tool_identity() {
    for tool in [GatewayUsageTool::Pi, GatewayUsageTool::OhMyPi] {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut assistant = pi_message("response", 100, 10);
        assistant["message"]["usage"]["totalTokens"] = json!(240);
        assistant["message"]["usage"]["orchestration"] = json!({"input":30});
        let auxiliary = json!({"type":"model_usage","id":"auxiliary","timestamp":THEN,"model":"native-test-model",
            "usage":{"input":5,"output":2,"cacheRead":0,"cacheWrite":0}});
        let summary = json!({"type":"compaction","id":"summary","timestamp":THEN,
            "usage":{"input":4,"output":1,"cacheRead":0,"cacheWrite":0}});
        let subagent_total = json!({"type":"message","id":"task-summary","timestamp":THEN,
            "message":{"role":"toolResult","toolName":"task","usage":{"input":999,"output":999}}});
        write_jsonl(
            &root.path().join("session.jsonl"),
            &[
                json!({"type":"session","id":"native-session"}),
                assistant,
                auxiliary,
                summary,
                subagent_total,
            ],
        );
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 3);
        let logs = usage_stats::request_logs(
            &db,
            &GatewayRequestLogFilters {
                cli_key: Some(GatewayUsageToolFilter::from(tool)),
                ..Default::default()
            },
            0,
            10,
            true,
        )
        .unwrap();
        assert_eq!(logs.total, 3);
        let row = logs
            .data
            .iter()
            .find(|row| row.trace_id.ends_with(":response"))
            .unwrap();
        assert_eq!(row.output_tokens, 10); // reasoning is already included
        assert_eq!(row.extra_tokens, 30);
        assert_eq!(row.total_tokens, 240);
        assert_eq!(row.total_cost_usd, "0.0123");
        assert_eq!(
            row.usage_metadata
                .as_ref()
                .unwrap()
                .native_provider
                .as_deref(),
            Some("historical-provider")
        );
        let detail = usage_stats::request_log_detail_from_summary(&db, &row.trace_id)
            .unwrap()
            .unwrap();
        assert_eq!(detail.summary.cli_key, Some(tool));
        assert_eq!(detail.summary.total_tokens, Some(240));
        assert_eq!(detail.summary.status_code, None);
        let summary = usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(tool)), true).unwrap();
        assert_eq!(summary.total_tokens, 252);
        assert_eq!(summary.total_requests, 3);
        assert!(usage_stats::usage_summary_by_cli(&db, None, None, true)
            .unwrap()
            .iter()
            .any(|entry| entry.cli_key == tool));
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 0);
        let old = (Utc::now() - chrono::Duration::days(400)).timestamp();
        db.with_conn(|conn| {
            conn.execute("UPDATE proxy_request_logs SET created_at = ?1", [old])
                .map_err(|error| error.to_string())?;
            usage_stats::rollup_and_prune(conn, 7)
        })
        .unwrap();
        assert_eq!(
            usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(tool)), true)
                .unwrap()
                .total_tokens,
            252
        );
        assert_eq!(
            usage_stats::model_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(tool)), true)
                .unwrap()
                .iter()
                .map(|row| row.total_tokens)
                .sum::<u64>(),
            252
        );
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 0);
    }
}

#[test]
fn pi_fork_does_not_reimport_archived_parent_usage_or_zeroed_omp_cost() {
    for tool in [GatewayUsageTool::Pi, GatewayUsageTool::OhMyPi] {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("parent.jsonl");
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut old = pi_message("copied-id", 100, 10);
        old["timestamp"] = json!((Utc::now() - chrono::Duration::days(400)).timestamp());
        write_jsonl(
            &parent,
            &[json!({"type":"session","id":"parent"}), old.clone()],
        );
        run_sync(&db, tool, root.path());
        assert_eq!(count(&db), 1);
        old["message"]["usage"]["cost"]["total"] = json!(0);
        write_jsonl(
            &root.path().join("child.jsonl"),
            &[
                json!({"type":"session","id":"child","parentSession":parent}),
                old,
                pi_message("new-id", 3, 2),
            ],
        );
        run_sync(&db, tool, root.path());
        assert_eq!(count(&db), 2);
        assert_eq!(
            usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(tool)), true)
                .unwrap()
                .total_tokens,
            315
        );
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 0);
    }
}

#[test]
fn pi_fork_whose_parent_is_gone_keeps_only_its_own_usage() {
    for tool in [GatewayUsageTool::Pi, GatewayUsageTool::OhMyPi] {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let parent = root.path().join("parent.jsonl");
        let mut copied = pi_message("copied-id", 100, 10);
        copied["timestamp"] = json!(THEN - 30);
        // A fork can land in the same second as the turn it copies.
        let mut boundary = pi_message("boundary-id", 5, 2);
        boundary["timestamp"] = json!(THEN);
        write_jsonl(
            &parent,
            &[
                json!({"type":"session","id":"parent"}),
                copied.clone(),
                boundary.clone(),
            ],
        );
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 2);
        // OMP only zeroes the inherited cost; entry IDs and timestamps stay.
        for copy in [&mut copied, &mut boundary] {
            copy["message"]["usage"]["cost"]["total"] = json!(0);
        }
        let child = root.path().join("child.jsonl");
        let own = {
            let mut own = pi_message("own-id", 3, 2);
            own["timestamp"] = json!(THEN + 1);
            own
        };
        write_jsonl(
            &child,
            &[
                json!({"type":"session","id":"child","timestamp":THEN,"parentSession":parent}),
                copied,
                boundary,
                own,
            ],
        );
        fs::remove_file(&parent).unwrap();
        let result = run_sync(&db, tool, root.path());
        assert_eq!(result.failed_files, 0);
        assert_eq!(result.inserted_records, 1);
        assert_eq!(count(&db), 3);
        assert_eq!(
            usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(tool)), true)
                .unwrap()
                .total_tokens,
            422
        );
        // The child's ledger entry commits even though the parent is gone, so a
        // settled file is neither reparsed nor warned about on every sync.
        let source_id = format!("{}:{}", tool.as_str(), source_identity(tool, &child));
        assert!(load_states(&db).unwrap().contains_key(&source_id));
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 0);
        assert_eq!(count(&db), 3);
        // A fork without post-fork calls yet settles all the same, so it does
        // not reparse or warn on every sync either. OMP names its parent by
        // session id rather than by path.
        let mut stale = pi_message("copied-id", 100, 10);
        stale["timestamp"] = json!(THEN - 30);
        let unused = root.path().join("unused-fork.jsonl");
        write_jsonl(
            &unused,
            &[
                json!({"type":"session","id":"unused","timestamp":THEN,
                    "parentSession":"019ff36a-9bdb-7000-83f7-23eeb8299161"}),
                stale,
            ],
        );
        let result = run_sync(&db, tool, root.path());
        assert_eq!(result.failed_files, 0);
        assert_eq!(result.inserted_records, 0);
        assert_eq!(count(&db), 3);
        let unused_source = format!("{}:{}", tool.as_str(), source_identity(tool, &unused));
        assert!(load_states(&db).unwrap().contains_key(&unused_source));
    }
}

#[test]
fn pi_fork_chain_drops_ancestor_usage_when_the_oldest_link_is_gone() {
    for tool in [GatewayUsageTool::Pi, GatewayUsageTool::OhMyPi] {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let oldest = root.path().join("oldest.jsonl");
        let middle = root.path().join("middle.jsonl");
        let newest = root.path().join("newest.jsonl");
        let mut ancestor = pi_message("ancestor-id", 100, 10);
        ancestor["timestamp"] = json!(THEN - 80);
        let mut middle_own = pi_message("middle-id", 7, 3);
        middle_own["timestamp"] = json!(THEN - 50);
        let mut newest_own = pi_message("newest-id", 3, 2);
        newest_own["timestamp"] = json!(THEN + 1);
        write_jsonl(
            &oldest,
            &[
                json!({"type":"session","id":"oldest","timestamp":THEN - 90}),
                ancestor.clone(),
            ],
        );
        write_jsonl(
            &middle,
            &[
                json!({"type":"session","id":"middle","timestamp":THEN - 60,"parentSession":oldest}),
                ancestor.clone(),
                middle_own.clone(),
            ],
        );
        write_jsonl(
            &newest,
            &[
                json!({"type":"session","id":"newest","timestamp":THEN,"parentSession":middle}),
                ancestor,
                middle_own,
                newest_own,
            ],
        );
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 3);
        // The middle link is still readable, so only the oldest link can no
        // longer prove the records it handed down the chain.
        fs::remove_file(&oldest).unwrap();
        let mut ancestor_copy = pi_message("ancestor-id", 100, 10);
        ancestor_copy["timestamp"] = json!(THEN - 80);
        let mut middle_copy = pi_message("middle-id", 7, 3);
        middle_copy["timestamp"] = json!(THEN - 50);
        let mut newest_own_again = pi_message("newest-id", 3, 2);
        newest_own_again["timestamp"] = json!(THEN + 1);
        let mut newest_later = pi_message("newest-later-id", 3, 2);
        newest_later["timestamp"] = json!(THEN + 2);
        write_jsonl(
            &newest,
            &[
                json!({"type":"session","id":"newest","timestamp":THEN,"parentSession":middle}),
                ancestor_copy,
                middle_copy,
                newest_own_again,
                newest_later,
            ],
        );
        let result = run_sync(&db, tool, root.path());
        assert_eq!(result.failed_files, 0);
        assert_eq!(result.inserted_records, 1);
        assert_eq!(count(&db), 4);
        assert_eq!(
            usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(tool)), true)
                .unwrap()
                .total_tokens,
            530
        );
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 0);
    }
}

#[test]
fn pi_model_change_backfills_usage_without_a_model_and_keeps_explicit_models() {
    for tool in [GatewayUsageTool::Pi, GatewayUsageTool::OhMyPi] {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        write_jsonl(
            &root.path().join("session.jsonl"),
            &[
                json!({"type":"session","id":"model-change-session"}),
                json!({"type":"model_change","timestamp":THEN-5,"provider":"pi","modelId":"model-a"}),
                json!({"type":"compaction","id":"summary-a","timestamp":THEN,
                    "usage":{"input":4,"output":1,"cacheRead":0,"cacheWrite":0}}),
                json!({"type":"branch_summary","id":"branch-a","timestamp":THEN,
                    "usage":{"input":2,"output":1,"cacheRead":0,"cacheWrite":0}}),
                json!({"type":"model_change","timestamp":THEN,"provider":"pi","model":"model-b"}),
                json!({"type":"model_usage","id":"explicit","timestamp":THEN,"model":"explicit-model",
                    "usage":{"input":3,"output":1,"cacheRead":0,"cacheWrite":0}}),
                json!({"type":"compaction","id":"summary-explicit","timestamp":THEN,
                    "usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0}}),
                json!({"type":"model_usage","id":"message-own","timestamp":THEN,"model":"message-model",
                    "usage":{"input":5,"output":1,"cacheRead":0,"cacheWrite":0}}),
                json!({"type":"compaction","id":"summary-message","timestamp":THEN,
                    "usage":{"input":6,"output":1,"cacheRead":0,"cacheWrite":0}}),
            ],
        );
        assert_eq!(run_sync(&db, tool, root.path()).inserted_records, 6);
        let models: std::collections::HashMap<String, String> = db
            .with_conn(|conn| {
                let mut statement = conn
                    .prepare("SELECT request_id, model FROM proxy_request_logs")
                    .map_err(|error| error.to_string())?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|error| error.to_string())?;
                rows.collect::<Result<std::collections::HashMap<_, _>, _>>()
                    .map_err(|error| error.to_string())
            })
            .unwrap();
        let model_of = |id: &str| {
            models
                .get(&format!(
                    "SESSION:{}:model-change-session:{id}",
                    tool.as_str()
                ))
                .cloned()
                .unwrap_or_else(|| panic!("missing record {id}"))
        };
        assert_eq!(model_of("summary-a"), "model-a");
        assert_eq!(model_of("branch-a"), "model-a");
        assert_eq!(model_of("explicit"), "explicit-model");
        assert_eq!(model_of("summary-explicit"), "explicit-model");
        assert_eq!(model_of("message-own"), "message-model");
        assert_eq!(model_of("summary-message"), "message-model");
    }
}

fn dsh_message(turn: u64, step: u64, input: u64, output: u64) -> Value {
    json!({"type":"assistant/message","seq":turn*100+step,"time":THEN*1000,"surfaceOp":"append",
        "data":{"turn":turn,"step":step,"message":{"id":format!("message-{turn}-{step}"),"source":{"provider":"dsh-provider","model":"dsh-model"}},
            "usage":{"inputTokens":input,"outputTokens":output,"cacheReadTokens":80,"cacheWriteTokens":20}}})
}

fn write_zstd(path: &Path, values: &[Value]) {
    let text = values
        .iter()
        .map(|value| format!("{value}\n"))
        .collect::<String>();
    fs::write(path, zstd::stream::encode_all(text.as_bytes(), 0).unwrap()).unwrap();
}

#[test]
fn dsh_v0_and_v3_generations_keep_retry_and_summary_usage_once() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let file = root.path().join("session.jsonl.zstd");
    let header = json!({"type":"session","id":"dsh-session","version":0});
    let seed =
        json!({"type":"session/end-seed","seq":1,"time":THEN*1000,"data":{"inherited":true}});
    let first = dsh_message(1, 1, 100, 10);
    write_zstd(
        &file,
        &[
            header.clone(),
            dsh_message(9, 9, 999, 999),
            seed.clone(),
            first.clone(),
            json!({"type":"assistant/chunk","data":{"usage":{"inputTokens":100,"outputTokens":10}}}),
        ],
    );
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Dsh, root.path()).inserted_records,
        1
    );
    assert_eq!(
        usage_stats::usage_summary(&db, None, None, None, true)
            .unwrap()
            .total_tokens,
        210
    );
    let mut attempt = first.clone();
    attempt["type"] = json!("assistant/attempt");
    attempt["data"].as_object_mut().unwrap().remove("usage");
    attempt["data"]["stream"] = json!([{"type":"usage","usage":{"inputTokens":100,"outputTokens":10,"cacheReadTokens":80,"cacheWriteTokens":20}}]);
    let mut retried = dsh_message(1, 1, 5, 2);
    retried["data"]["message"]["id"] = json!("retried-message");
    write_zstd(
        &root.path().join("session.v3.jsonl.zstd"),
        &[
            json!({"type":"session","id":"dsh-session","version":3}),
            seed,
            attempt,
            json!({"type":"llm/retry-started","data":{"turn":1,"step":1}}),
            retried,
            json!({"type":"compaction/summary","seq":50,"time":THEN*1000,"data":{"usage":{"inputTokens":10,"outputTokens":5}}}),
        ],
    );
    let result = run_sync(&db, GatewayUsageTool::Dsh, root.path());
    assert_eq!(result.scanned_files, 1);
    assert_eq!(result.failed_files, 0);
    assert_eq!(count(&db), 3);
    assert_eq!(
        usage_stats::usage_summary(&db, None, None, None, true)
            .unwrap()
            .total_tokens,
        332
    );
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Dsh, root.path()).inserted_records,
        0
    );
}

#[test]
fn dsh_truncated_compressed_tail_keeps_committed_prefix_pending() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("session.jsonl.zstd");
    write_zstd(
        &file,
        &[
            json!({"type":"session","id":"tail"}),
            dsh_message(1, 1, 100, 10),
        ],
    );
    let mut tail =
        zstd::stream::encode_all(format!("{}\n", dsh_message(1, 2, 3, 2)).as_bytes(), 0).unwrap();
    tail.truncate(tail.len() / 2);
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(&tail)
        .unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let result = run_sync(&db, GatewayUsageTool::Dsh, root.path());
    assert_eq!(result.failed_files, 0);
    assert_eq!(count(&db), 1);
    assert!(load_states(&db)
        .unwrap()
        .values()
        .any(|state| state.pending));
}

#[test]
fn dsh_resume_markers_preserve_paid_history_while_tagged_seed_excludes_inheritance() {
    for inherited in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut before = dsh_message(1, 1, 100, 10);
        before["data"]["message"]["id"] = json!("original-call");
        let mut after = dsh_message(1, 1, 3, 2);
        after["data"]["message"]["id"] = json!("new-call");
        write_zstd(
            &root.path().join("session.jsonl.zstd"),
            &[
                json!({"type":"session","version":0,"id":"resume"}),
                before,
                json!({"type":"session/end-seed","data":if inherited { json!({"inherited":true}) } else { json!({}) }}),
                after,
                json!({"type":"session/end-seed","data":{}}),
            ],
        );
        let db = SqliteDbState::in_memory_for_test().unwrap();
        run_sync(&db, GatewayUsageTool::Dsh, root.path());
        assert_eq!(count(&db), if inherited { 1 } else { 2 });
        assert_eq!(
            usage_stats::usage_summary(&db, None, None, None, true)
                .unwrap()
                .total_tokens,
            if inherited { 105 } else { 315 }
        );
    }
}

#[test]
fn dsh_parser_upgrade_backfills_resume_history_without_rebilling_old_identities() {
    for archived in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("session.jsonl.zstd");
        let time = if archived {
            (Utc::now() - chrono::Duration::days(400)).timestamp()
        } else {
            THEN
        };
        let mut before = dsh_message(1, 1, 100, 10);
        before["time"] = json!(time * 1000);
        let mut after = dsh_message(1, 2, 3, 2);
        after["time"] = json!(time * 1000);
        let header = json!({"type":"session","version":0,"id":"migrated"});
        let marker = json!({"type":"session/end-seed","data":{}});
        write_zstd(
            &file,
            &[
                header.clone(),
                before.clone(),
                marker.clone(),
                after.clone(),
            ],
        );
        let parsed = dsh::parse(&file, time).unwrap();
        let mut old = parsed
            .records
            .into_iter()
            .find(|record| record.usage.input_tokens == Some(3))
            .unwrap();
        old.request_id = "SESSION:dsh:migrated:turn-1-step-2-attempt-0".into();
        old.legacy_request_ids.clear();
        let source_id = format!("dsh:{}", source_identity(GatewayUsageTool::Dsh, &file));
        let metadata = fs::metadata(&file).unwrap();
        let mut state = SourceState {
            parser_revision: 2,
            modified_nanos: modified_nanos(&metadata),
            size: metadata.len(),
            ..Default::default()
        };
        state.records.insert(
            old.request_id.clone(),
            ImportedRecord {
                fingerprint: old.fingerprint(),
                envelope_id: old.usage.envelope_id.clone(),
                ..Default::default()
            },
        );
        let db = SqliteDbState::in_memory_for_test().unwrap();
        db.with_conn(|conn| {
            write_record(conn, &old)?;
            save_state(conn, &source_id, &state)?;
            usage_stats::rollup_and_prune(conn, 7)
        })
        .unwrap();
        run_sync(&db, GatewayUsageTool::Dsh, root.path());
        assert_eq!(count(&db), 2, "archived={archived}");
        assert_eq!(
            usage_stats::usage_summary(&db, None, None, None, true)
                .unwrap()
                .total_tokens,
            315
        );
        assert!(load_states(&db).unwrap()[&source_id].records[&old.request_id].retired);
        assert_eq!(
            run_sync(&db, GatewayUsageTool::Dsh, root.path()).inserted_records,
            0
        );
        // One old alias must not suppress a newly appended invocation even
        // when an older CLI reuses the same turn/step and usage snapshot.
        let mut new_call = after.clone();
        new_call["data"]["message"]["id"] = json!("later-independent-call");
        write_zstd(&file, &[header, before, marker, after, new_call]);
        run_sync(&db, GatewayUsageTool::Dsh, root.path());
        assert_eq!(count(&db), 3, "archived={archived}");
    }
}

#[test]
fn grok_unified_log_yields_one_request_record_per_inference() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let logs = root.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    // The log's own timestamps must fall inside the default retention window;
    // a months-old fixture would be rolled up and pruned before the read.
    let first = json!({"ts":THEN,"sid":"grok-session","msg":"shell.turn.build_request_done","ctx":{"loop_index":1}});
    let timing_only = json!({"ts":THEN,"sid":"grok-session","msg":"shell.turn.inference_done","ctx":{"loop_index":1,"model_elapsed_ms":900}});
    let inference = json!({"ts":THEN,"sid":"grok-session","msg":"shell.turn.inference_done",
        "ctx":{"loop_index":1,"attempts":1,"prompt_tokens":26132,"cached_prompt_tokens":6132,
            "completion_tokens":409,"reasoning_tokens":155,"model_elapsed_ms":5466}});
    write_jsonl(
        &logs.join("unified.jsonl"),
        // The last entry is a byte-for-byte duplicate: the same inference, not
        // a second one.
        &[first, timing_only, inference.clone(), inference],
    );
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        1
    );
    let logs = usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            cli_key: Some(GatewayUsageToolFilter::from(GatewayUsageTool::Grok)),
            ..Default::default()
        },
        0,
        10,
        true,
    )
    .unwrap();
    assert_eq!(logs.data[0].input_tokens, 20_000);
    assert_eq!(logs.data[0].cache_read_tokens, 6_132);
    // Reasoning is part of the completion count, not an extra bucket.
    assert_eq!(logs.data[0].output_tokens, 409);
    assert_eq!(
        logs.data[0].usage_metadata.as_ref().unwrap().granularity,
        SessionUsageGranularity::Request
    );
}

#[test]
fn grok_turns_preserve_model_call_counts_and_ignore_total_and_subagent_mirrors() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let event = json!({"method":"_x.ai/session/update","timestamp":THEN,"params":{"sessionId":"grok-session","_meta":{"totalTokens":999999},
        "update":{"sessionUpdate":"turn_completed","prompt_id":"prompt-one","usage":{"inputTokens":999,"outputTokens":999,"modelCalls":99,"usageIsIncomplete":true,
            "modelUsage":{"grok-model":{"inputTokens":100,"outputTokens":20,"cachedReadTokens":80,"modelCalls":3,"reasoningTokens":10,"totalTokens":120},
                "aux-model":{"inputTokens":10,"outputTokens":5,"cacheCreationInputTokens":5,"modelCalls":2,"totalTokens":15}}}}}});
    write_jsonl(
        &root.path().join("updates.jsonl"),
        &[event.clone(), event.clone()],
    );
    fs::create_dir_all(root.path().join("subagents/child")).unwrap();
    write_jsonl(&root.path().join("subagents/child/updates.jsonl"), &[event]);
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        2
    );
    let summary =
        usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Grok)), true).unwrap();
    assert_eq!(summary.total_requests, 5);
    assert_eq!(summary.total_tokens, 135);
    assert_eq!(summary.total_output_tokens, 25);
    let logs =
        usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true).unwrap();
    assert_eq!(logs.total, 2);
    assert!(logs
        .data
        .iter()
        .all(|row| row.usage_metadata.as_ref().unwrap().incomplete));
    assert!(logs.data.iter().all(
        |row| row.usage_metadata.as_ref().unwrap().granularity == SessionUsageGranularity::Turn
    ));
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        0
    );
}

#[test]
fn grok_unified_log_recovers_models_per_session_and_clears_on_custom() {
    let root = tempfile::tempdir().unwrap();
    let logs = root.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    write_jsonl(
        &logs.join("unified.jsonl"),
        &[
            json!({"ts":THEN,"sid":"sid-a","msg":"session created",
                "ctx":{"cwd":"/repo/a","model":"grok-4.2"}}),
            json!({"ts":THEN,"sid":"sid-b","msg":"session created",
                "ctx":{"cwd":"/repo/b","model_id":"grok-4.2-mini"}}),
            json!({"ts":THEN+1,"sid":"sid-a","msg":"shell.turn.inference_done",
                "ctx":{"loop_index":1,"attempts":1,"prompt_tokens":100,"completion_tokens":10}}),
            json!({"ts":THEN+2,"sid":"sid-b","msg":"shell.turn.inference_done",
                "ctx":{"loop_index":1,"attempts":1,"model":"grok-own-b",
                    "prompt_tokens":200,"completion_tokens":20}}),
            json!({"ts":THEN+3,"sid":"sid-a","msg":"model changed",
                "ctx":{"modelId":"grok-4.3"}}),
            json!({"ts":THEN+4,"sid":"sid-a","msg":"shell.turn.inference_done",
                "ctx":{"loop_index":2,"attempts":1,"prompt_tokens":300,"completion_tokens":30}}),
            json!({"ts":THEN+5,"sid":"sid-a","msg":"model_changed",
                "ctx":{"model":"custom"}}),
            json!({"ts":THEN+6,"sid":"sid-a","msg":"shell.turn.inference_done",
                "ctx":{"loop_index":3,"attempts":1,"prompt_tokens":400,"completion_tokens":40}}),
            json!({"ts":THEN+7,"sid":"sid-b","msg":"shell.turn.inference_done",
                "ctx":{"loop_index":2,"attempts":1,"prompt_tokens":500,"completion_tokens":50}}),
            json!({"ts":THEN+8,"sid":"sid-a","msg":"shell.turn.inference_done",
                "ctx":{"loop_index":4,"attempts":1,"model_name":"grok-explicit-a",
                    "prompt_tokens":600,"completion_tokens":60}}),
        ],
    );
    let db = SqliteDbState::in_memory_for_test().unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        6
    );
    let rows: Vec<(i64, String, Option<String>)> = db
        .with_conn(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT input_tokens, model, project_path FROM proxy_request_logs
                     WHERE app_type = 'grok' ORDER BY input_tokens",
                )
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(|error| error.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (100, "grok-4.2".to_string(), Some("/repo/a".to_string())),
            (200, "grok-own-b".to_string(), Some("/repo/b".to_string())),
            (300, "grok-4.3".to_string(), Some("/repo/a".to_string())),
            (400, "unknown".to_string(), Some("/repo/a".to_string())),
            (
                500,
                "grok-4.2-mini".to_string(),
                Some("/repo/b".to_string())
            ),
            (
                600,
                "grok-explicit-a".to_string(),
                Some("/repo/a".to_string())
            ),
        ]
    );
}

fn grok_host_epoch_rfc3339(epoch_secs: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(epoch_secs, 0)
        .expect("valid epoch timestamp")
        .to_rfc3339()
}

fn grok_host_turn(
    turn_number: u64,
    turn_id: &str,
    ended_at: i64,
    model: &str,
    input: u64,
    output: u64,
    cached: u64,
) -> Value {
    let counters = json!({
        "inputTokens": input,
        "outputTokens": output,
        "cachedReadTokens": cached,
        "totalTokens": input + output,
        "modelCalls": 1,
    });
    let mut model_usage = serde_json::Map::new();
    model_usage.insert(model.to_string(), counters);
    json!({
        "turnNumber": turn_number,
        "turnId": turn_id,
        "endedAt": grok_host_epoch_rfc3339(ended_at),
        "inputTokens": input,
        "outputTokens": output,
        "cachedReadTokens": cached,
        "totalTokens": input + output,
        "modelCalls": 1,
        "modelUsage": Value::Object(model_usage),
    })
}

fn grok_host_usage_json(session_id: &str, turns: Vec<Value>) -> String {
    json!({ "sessionId": session_id, "turns": turns }).to_string()
}

fn write_grok_host_usage(
    grok_home: &Path,
    storage_root: &str,
    session_id: &str,
    content: &str,
) -> PathBuf {
    let session_dir = grok_home
        .join(storage_root)
        .join("sessions")
        .join(session_id);
    fs::create_dir_all(&session_dir).unwrap();
    let path = session_dir.join("usage.json");
    fs::write(&path, content).unwrap();
    path
}

fn grok_request_ids(db: &SqliteDbState) -> Vec<String> {
    db.with_conn(|conn| {
        let mut statement = conn
            .prepare(
                "SELECT request_id FROM proxy_request_logs
                 WHERE app_type = 'grok' AND data_source = 'session'
                 ORDER BY request_id",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    })
    .unwrap()
}

fn grok_request_logs(
    db: &SqliteDbState,
) -> Vec<crate::coding::proxy_gateway::types::GatewayRequestLogItem> {
    usage_stats::request_logs(
        db,
        &GatewayRequestLogFilters {
            cli_key: Some(GatewayUsageToolFilter::from(GatewayUsageTool::Grok)),
            ..Default::default()
        },
        0,
        100,
        true,
    )
    .unwrap()
    .data
}

#[test]
fn grok_host_usage_json_imports_turns_with_total_input_semantics() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let session_id = "sess-host-basic";
    let content = json!({
        "sessionId": session_id,
        "turns": [
            {
                "turnNumber": 1,
                "turnId": "turn-1",
                "endedAt": grok_host_epoch_rfc3339(THEN),
                "inputTokens": 100,
                "outputTokens": 20,
                "cachedReadTokens": 30,
                "cacheCreationTokens": 10,
                "totalTokens": 120,
                "modelCalls": 2,
                "modelUsage": {
                    "grok-build": {
                        "inputTokens": 100,
                        "outputTokens": 20,
                        "cachedReadTokens": 30,
                        "cacheCreationTokens": 10,
                        "totalTokens": 120,
                        "modelCalls": 2,
                        "apiDurationMs": 1500,
                        "provider": "xai",
                        "costUsdTicks": 2_500_000_000u64
                    },
                    "grok-mini": {
                        "inputTokens": 40,
                        "outputTokens": 5,
                        "cachedReadTokens": 0,
                        "totalTokens": 45,
                        "modelCalls": 1
                    }
                }
            },
            {
                "turnNumber": 2,
                "turnId": "turn-2",
                "endedAt": grok_host_epoch_rfc3339(THEN - 10),
                "inputTokens": 200,
                "outputTokens": 30,
                "cachedReadTokens": 50,
                "totalTokens": 230,
                "modelCalls": 1
            },
            {
                "turnNumber": 3,
                "turnId": "turn-zero",
                "endedAt": grok_host_epoch_rfc3339(THEN - 20),
                "inputTokens": 0,
                "outputTokens": 0,
                "cachedReadTokens": 0,
                "modelCalls": 1
            }
        ]
    })
    .to_string();
    let path = write_grok_host_usage(root.path(), "agent-host", session_id, &content);
    fs::write(
        path.parent().unwrap().join("grok-session-effort"),
        "grok-build\nHigh\n",
    )
    .unwrap();

    let first = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(first.inserted_records, 3);
    let rows = grok_request_logs(&db);
    assert_eq!(rows.len(), 3);

    let build = rows
        .iter()
        .find(|row| row.upstream_model_id == "grok-build")
        .unwrap();
    assert_eq!(build.input_tokens, 60);
    assert_eq!(build.cache_read_tokens, 30);
    assert_eq!(build.cache_creation_tokens, 10);
    assert_eq!(build.output_tokens, 20);
    assert_eq!(build.duration_ms, 1_500);
    assert_eq!(build.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(
        build.total_cost_usd.parse::<rust_decimal::Decimal>().unwrap(),
        rust_decimal::Decimal::new(25, 2)
    );
    let metadata = build.usage_metadata.as_ref().unwrap();
    assert_eq!(metadata.granularity, SessionUsageGranularity::Turn);
    assert_eq!(metadata.call_count, Some(2));
    assert_eq!(metadata.reported_total_tokens, Some(120));
    assert_eq!(metadata.native_provider.as_deref(), Some("xai"));
    assert_eq!(metadata.cost_source.as_deref(), Some("reported"));

    let mini = rows
        .iter()
        .find(|row| row.upstream_model_id == "grok-mini")
        .unwrap();
    assert_eq!(mini.input_tokens, 40);
    assert_eq!(mini.output_tokens, 5);

    let fallback = rows
        .iter()
        .find(|row| row.upstream_model_id == "unknown")
        .unwrap();
    assert_eq!(fallback.input_tokens, 150);
    assert_eq!(fallback.cache_read_tokens, 50);
    assert_eq!(fallback.output_tokens, 30);

    let second = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(second.inserted_records, 0);
    assert_eq!(second.parsed_records, 0);
    assert_eq!(grok_request_logs(&db).len(), 3);
}

#[test]
fn grok_host_usage_json_suppresses_partial_or_incomplete_reported_cost() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO model_pricing (model_id, display_name, input_cost_per_million,
             output_cost_per_million, cache_read_cost_per_million, cache_creation_cost_per_million)
             VALUES ('grok-priced','Test','2','4','0.2','2')",
            [],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    let content = json!({
        "sessionId": "sess-cost",
        "turns": [
            {
                "turnNumber": 1,
                "turnId": "turn-cost-partial",
                "endedAt": grok_host_epoch_rfc3339(THEN),
                "costIsPartial": true,
                "costUsdTicks": 10_000_000_000u64,
                "modelUsage": {
                    "grok-priced": {
                        "inputTokens": 100,
                        "outputTokens": 10,
                        "cachedReadTokens": 0,
                        "modelCalls": 1,
                        "costUsdTicks": 10_000_000_000u64
                    }
                }
            },
            {
                "turnNumber": 2,
                "turnId": "turn-counter-partial",
                "endedAt": grok_host_epoch_rfc3339(THEN - 10),
                "modelUsage": {
                    "grok-priced": {
                        "inputTokens": 100,
                        "outputTokens": 10,
                        "cachedReadTokens": 0,
                        "modelCalls": 1,
                        "costIsPartial": true,
                        "costUSD": "5"
                    }
                }
            },
            {
                "turnNumber": 3,
                "turnId": "turn-incomplete-counter",
                "endedAt": grok_host_epoch_rfc3339(THEN - 20),
                "modelUsage": {
                    "grok-priced": {
                        "inputTokens": 100,
                        "outputTokens": 10,
                        "cachedReadTokens": 0,
                        "modelCalls": 1,
                        "usageIsIncomplete": true,
                        "costUsdTicks": 10_000_000_000u64
                    }
                }
            },
            {
                "turnNumber": 4,
                "turnId": "turn-incomplete-event",
                "endedAt": grok_host_epoch_rfc3339(THEN - 30),
                "usageIsIncomplete": true,
                "modelUsage": {
                    "grok-priced": {
                        "inputTokens": 100,
                        "outputTokens": 10,
                        "cachedReadTokens": 0,
                        "modelCalls": 1,
                        "costUsdTicks": 10_000_000_000u64
                    }
                }
            }
        ]
    })
    .to_string();
    write_grok_host_usage(root.path(), "agent-host", "sess-cost", &content);

    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        4
    );
    let rows = grok_request_logs(&db);
    assert_eq!(rows.len(), 4);
    for row in &rows {
        let total = row.total_cost_usd.parse::<rust_decimal::Decimal>().unwrap();
        assert!(
            total > rust_decimal::Decimal::ZERO && total < rust_decimal::Decimal::ONE,
            "partial/incomplete reported cost must not be used: {}",
            row.total_cost_usd
        );
        assert_eq!(
            row.usage_metadata.as_ref().unwrap().cost_source.as_deref(),
            Some("model_pricing")
        );
    }
    assert_eq!(
        rows.iter()
            .filter(|row| row.usage_metadata.as_ref().unwrap().incomplete)
            .count(),
        2,
        "both the per-model and turn-level incomplete flags count"
    );
}

#[test]
fn grok_host_usage_json_unpriced_model_records_zero_cost() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let content = grok_host_usage_json(
        "sess-unpriced",
        vec![grok_host_turn(
            1,
            "t1",
            THEN,
            "unpriced-local-alias",
            100,
            10,
            0,
        )],
    );
    write_grok_host_usage(root.path(), "agent-host", "sess-unpriced", &content);

    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        1
    );
    let rows = grok_request_logs(&db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].input_tokens, 100);
    assert_eq!(rows[0].output_tokens, 10);
    assert_eq!(
        rows[0].total_cost_usd.parse::<rust_decimal::Decimal>().unwrap(),
        rust_decimal::Decimal::ZERO
    );
    assert_eq!(
        rows[0].usage_metadata.as_ref().unwrap().cost_source.as_deref(),
        Some("unavailable")
    );
}

#[test]
fn grok_host_usage_json_tolerates_malformed_fields_and_disambiguates_fallback_keys() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let session_id = "sess-tolerant";
    let old_ms = THEN * 1000;
    let content = format!(
        r#"{{"sessionId":"{session_id}","turns":[
            {{"turnNumber":1,"turnId":"good","endedAt":"{good_time}","inputTokens":100,"outputTokens":10,"cachedReadTokens":0,"modelUsage":{{"grok-4.5-build":{{"inputTokens":100,"outputTokens":10,"cachedReadTokens":0,"modelCalls":1}}}}}},
            "not-an-object",
            {{"turnNumber":7,"endedAt":{old_ms},"inputTokens":"200","outputTokens":2.9,"cachedReadTokens":null,"modelCalls":1.0,"costIsPartial":"true","costUsdTicks":1000000000}},
            {{"turnNumber":7,"endedAt":{old_secs},"inputTokens":300,"outputTokens":30,"cachedReadTokens":0,"modelUsage":{{"grok-4.5-build":{{"inputTokens":300,"outputTokens":30,"cachedReadTokens":0,"modelCalls":1}},"bad":"x"}}}},
            {{"turnNumber":9,"turnId":"","endedAt":"not-a-date","inputTokens":999,"outputTokens":99,"cachedReadTokens":0}}
        ]}}"#,
        good_time = grok_host_epoch_rfc3339(THEN),
        old_ms = old_ms,
        old_secs = THEN - 30,
    );
    write_grok_host_usage(root.path(), "agent-host", session_id, &content);

    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        3
    );
    assert_eq!(
        grok_request_ids(&db),
        vec![
            format!("SESSION:grok:{session_id}:prompt:good:grok-4.5-build"),
            format!("SESSION:grok:{session_id}:prompt:turn7#3:grok-4.5-build"),
            format!("SESSION:grok:{session_id}:prompt:turn7:unknown"),
        ]
    );
    let rows = grok_request_logs(&db);
    let unknown = rows
        .iter()
        .find(|row| row.upstream_model_id == "unknown")
        .unwrap();
    assert_eq!(unknown.input_tokens, 200);
    assert_eq!(unknown.output_tokens, 2);
    assert_eq!(
        unknown.total_cost_usd.parse::<rust_decimal::Decimal>().unwrap(),
        rust_decimal::Decimal::ZERO,
        "string costIsPartial must suppress the reported cost"
    );
    assert_eq!(
        unknown.usage_metadata.as_ref().unwrap().cost_source.as_deref(),
        Some("unavailable")
    );
}

#[test]
fn grok_host_usage_json_defers_recent_turns_until_settled() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let content = grok_host_usage_json(
        "sess-settle",
        vec![
            grok_host_turn(1, "old", THEN, "grok-build", 100, 10, 0),
            grok_host_turn(2, "recent", NOW - 30, "grok-build", 200, 20, 0),
        ],
    );
    write_grok_host_usage(root.path(), "agent-host", "sess-settle", &content);

    let first = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(first.inserted_records, 1);
    assert_eq!(grok_request_logs(&db).len(), 1);

    let second = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(second.inserted_records, 0);
    assert_eq!(grok_request_logs(&db).len(), 1);

    let settled = sync_sources(
        &db,
        &[(GatewayUsageTool::Grok, root.path().to_path_buf())],
        NOW + 40,
        false,
    )
    .unwrap();
    assert_eq!(settled.inserted_records, 1);
    assert_eq!(grok_request_logs(&db).len(), 2);
}

#[test]
fn grok_host_usage_json_rewrites_and_gate_sibling_changes_trigger_rescan() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let session_id = "sess-rewrite";
    let first = grok_host_usage_json(
        session_id,
        vec![grok_host_turn(1, "t1", THEN, "grok-build", 100, 10, 0)],
    );
    let path = write_grok_host_usage(root.path(), "agent-host", session_id, &first);
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        1
    );
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        0
    );

    fs::write(&path, format!("{first}\n")).unwrap();
    let rewritten = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(rewritten.inserted_records, 0);
    assert_eq!(rewritten.parsed_records, 1);
    assert_eq!(rewritten.skipped_records, 1);

    let with_second = grok_host_usage_json(
        session_id,
        vec![
            grok_host_turn(1, "t1", THEN, "grok-build", 100, 10, 0),
            grok_host_turn(2, "t2", THEN - 10, "grok-build", 200, 20, 0),
        ],
    );
    fs::write(&path, with_second).unwrap();
    let appended = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(appended.inserted_records, 1);
    assert_eq!(appended.skipped_records, 1);
    assert_eq!(grok_request_logs(&db).len(), 2);

    fs::write(
        path.parent().unwrap().join("meta.json"),
        r#"{"origin":"host-native","createdAtMs":1700000000000}"#,
    )
    .unwrap();
    let rescan = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(rescan.inserted_records, 0);
    assert_eq!(rescan.parsed_records, 2);
    assert_eq!(rescan.skipped_records, 2);
}

#[test]
fn grok_host_usage_json_imported_sessions_count_only_turns_after_import() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let cutoff = NOW - 200;

    let marker_session = "sess-imported-marker";
    let marker_path = write_grok_host_usage(
        root.path(),
        "agent-host",
        marker_session,
        &grok_host_usage_json(
            marker_session,
            vec![
                grok_host_turn(1, "old", NOW - 300, "grok-build", 100, 10, 0),
                grok_host_turn(2, "new", NOW - 100, "grok-build", 200, 20, 0),
            ],
        ),
    );
    let marker_dir = marker_path.parent().unwrap();
    fs::write(
        marker_dir.join("grok-imported-created-at"),
        "2020-01-01T00:00:00Z",
    )
    .unwrap();
    fs::write(
        marker_dir.join("meta.json"),
        json!({"origin": "host-native", "createdAtMs": cutoff * 1000}).to_string(),
    )
    .unwrap();

    let origin_session = "sess-imported-origin";
    let origin_path = write_grok_host_usage(
        root.path(),
        "agent-host-daemon",
        origin_session,
        &grok_host_usage_json(
            origin_session,
            vec![
                grok_host_turn(1, "old", NOW - 300, "grok-build", 100, 10, 0),
                grok_host_turn(2, "new", NOW - 100, "grok-build", 200, 20, 0),
            ],
        ),
    );
    fs::write(
        origin_path.parent().unwrap().join("meta.json"),
        json!({"origin": "cursor-cli", "createdAtMs": cutoff * 1000}).to_string(),
    )
    .unwrap();

    let result = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(result.inserted_records, 2);
    let mut expected = vec![
        format!("SESSION:grok:{marker_session}:prompt:new:grok-build"),
        format!("SESSION:grok:{origin_session}:prompt:new:grok-build"),
    ];
    expected.sort();
    assert_eq!(grok_request_ids(&db), expected);
}

#[test]
fn grok_host_usage_json_skips_imported_and_forked_sessions_without_a_valid_cutoff() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let cases = [
        ("sess-import-no-time", "grok-imported-model", None),
        (
            "sess-import-placeholder",
            "grok-imported-updated-at",
            Some(json!({"origin": "host-native", "createdAtMs": 12345})),
        ),
        (
            "sess-fork-no-time",
            "grok-fork",
            Some(json!({"origin": "migrated-from-renderer-cas"})),
        ),
        (
            "sess-fork-seconds-placeholder",
            "grok-side-question",
            Some(json!({"createdAtMs": 100})),
        ),
    ];
    for (session_id, marker, meta) in cases {
        let path = write_grok_host_usage(
            root.path(),
            "agent-host",
            session_id,
            &grok_host_usage_json(
                session_id,
                vec![grok_host_turn(
                    1,
                    "t1",
                    NOW - 100,
                    "grok-build",
                    100,
                    10,
                    0,
                )],
            ),
        );
        let dir = path.parent().unwrap();
        fs::write(dir.join(marker), "marker").unwrap();
        if let Some(meta) = meta {
            fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
        }
    }

    let result = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(result.inserted_records, 0);
    assert_eq!(result.scanned_files, 4);
    assert_eq!(grok_request_logs(&db).len(), 0);

    let second = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(second.inserted_records, 0);
    assert_eq!(second.parsed_records, 0);
    assert_eq!(second.scanned_files, 4);
}

#[test]
fn grok_host_usage_json_fork_counts_only_turns_after_fork_time() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();

    let fork_session = "sess-fork";
    let fork_path = write_grok_host_usage(
        root.path(),
        "agent-host",
        fork_session,
        &grok_host_usage_json(
            fork_session,
            vec![
                grok_host_turn(1, "before-fork", NOW - 500, "grok-build", 100, 10, 0),
                grok_host_turn(2, "after-fork", NOW - 100, "grok-build", 200, 20, 0),
            ],
        ),
    );
    let fork_dir = fork_path.parent().unwrap();
    fs::write(fork_dir.join("grok-fork"), "source-session").unwrap();
    fs::write(
        fork_dir.join("grok-fork-created-at"),
        grok_host_epoch_rfc3339(NOW - 200),
    )
    .unwrap();
    fs::write(
        fork_dir.join("meta.json"),
        json!({"origin": "migrated-from-renderer-cas", "createdAtMs": (NOW - 1000) * 1000})
            .to_string(),
    )
    .unwrap();

    let inherited_session = "sess-fork-imported";
    let inherited_path = write_grok_host_usage(
        root.path(),
        "agent-host-daemon",
        inherited_session,
        &grok_host_usage_json(
            inherited_session,
            vec![
                grok_host_turn(1, "before-fork", NOW - 500, "grok-build", 100, 10, 0),
                grok_host_turn(2, "after-fork", NOW - 100, "grok-build", 200, 20, 0),
            ],
        ),
    );
    let inherited_dir = inherited_path.parent().unwrap();
    fs::write(inherited_dir.join("grok-imported-model"), "grok-build").unwrap();
    fs::write(inherited_dir.join("grok-fork"), "source-session").unwrap();
    fs::write(
        inherited_dir.join("grok-fork-created-at"),
        grok_host_epoch_rfc3339(NOW - 200),
    )
    .unwrap();

    let side_session = "sess-side";
    let side_path = write_grok_host_usage(
        root.path(),
        "agent-host",
        side_session,
        &grok_host_usage_json(
            side_session,
            vec![
                grok_host_turn(1, "before", NOW - 500, "grok-build", 100, 10, 0),
                grok_host_turn(2, "after", NOW - 100, "grok-build", 200, 20, 0),
            ],
        ),
    );
    let side_dir = side_path.parent().unwrap();
    fs::write(side_dir.join("grok-side-question"), "parent").unwrap();
    fs::write(
        side_dir.join("meta.json"),
        json!({"createdAtMs": (NOW - 200) * 1000}).to_string(),
    )
    .unwrap();

    let result = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(result.inserted_records, 3);
    let ids = grok_request_ids(&db);
    for expected in [
        format!("SESSION:grok:{fork_session}:prompt:after-fork:grok-build"),
        format!("SESSION:grok:{inherited_session}:prompt:after-fork:grok-build"),
        format!("SESSION:grok:{side_session}:prompt:after:grok-build"),
    ] {
        assert!(ids.contains(&expected), "missing {expected}: {ids:?}");
    }
}

#[test]
fn grok_host_usage_json_late_gate_marker_triggers_rescan() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let session_id = "sess-late-meta";
    let path = write_grok_host_usage(
        root.path(),
        "agent-host",
        session_id,
        &grok_host_usage_json(
            session_id,
            vec![
                grok_host_turn(1, "shared", NOW - 500, "grok-build", 100, 10, 0),
                grok_host_turn(2, "own", NOW - 100, "grok-build", 200, 20, 0),
            ],
        ),
    );
    let dir = path.parent().unwrap();
    fs::write(dir.join("grok-fork"), "parent").unwrap();

    let first = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(first.inserted_records, 0);
    assert_eq!(grok_request_logs(&db).len(), 0);

    fs::write(
        dir.join("meta.json"),
        json!({"origin": "migrated-from-renderer-cas", "createdAtMs": (NOW - 200) * 1000})
            .to_string(),
    )
    .unwrap();
    let second = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(second.inserted_records, 1);
    assert_eq!(
        grok_request_ids(&db),
        vec![format!("SESSION:grok:{session_id}:prompt:own:grok-build")]
    );
}

#[test]
fn grok_host_usage_json_unreadable_meta_defers_without_advancing_cursor() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let session_id = "sess-bad-meta";
    let path = write_grok_host_usage(
        root.path(),
        "agent-host",
        session_id,
        &grok_host_usage_json(
            session_id,
            vec![grok_host_turn(
                1,
                "t1",
                NOW - 100,
                "grok-build",
                100,
                10,
                0,
            )],
        ),
    );
    let dir = path.parent().unwrap();
    fs::write(dir.join("meta.json"), b"{not json").unwrap();

    let first = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(first.inserted_records, 0);
    assert_eq!(grok_request_logs(&db).len(), 0);
    let source_id = format!(
        "grok:{}",
        super::super::source_identity(GatewayUsageTool::Grok, &path)
    );
    assert!(
        !load_states(&db).unwrap().contains_key(&source_id),
        "unreadable meta.json must not advance the cursor"
    );

    fs::write(
        dir.join("meta.json"),
        r#"{"origin":"host-native","createdAtMs":1700000000000}"#,
    )
    .unwrap();
    let second = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(second.inserted_records, 1);
}

#[test]
fn grok_host_usage_json_skips_sessions_already_imported_from_unified_log() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let logs = root.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    write_jsonl(
        &logs.join("unified.jsonl"),
        &[
            json!({"ts": THEN, "sid": "sess-unified", "msg": "session created",
                "ctx": {"cwd": "/repo/unified", "model": "grok-build"}}),
            json!({"ts": THEN, "sid": "sess-unified", "msg": "shell.turn.inference_done",
                "ctx": {"loop_index": 1, "attempts": 1, "prompt_tokens": 1000,
                    "cached_prompt_tokens": 200, "completion_tokens": 100}}),
        ],
    );
    let unified_session = "sess-unified";
    write_grok_host_usage(
        root.path(),
        "agent-host",
        unified_session,
        &grok_host_usage_json(
            unified_session,
            vec![grok_host_turn(1, "t1", THEN, "grok-build", 100, 10, 0)],
        ),
    );
    let host_only_session = "sess-host-only";
    write_grok_host_usage(
        root.path(),
        "agent-host",
        host_only_session,
        &grok_host_usage_json(
            host_only_session,
            vec![grok_host_turn(1, "t1", THEN, "grok-build", 200, 20, 0)],
        ),
    );

    let result = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(result.inserted_records, 2);
    let rows = grok_request_logs(&db);
    assert_eq!(rows.len(), 2);
    let mut inputs: Vec<u64> = rows.iter().map(|row| row.input_tokens).collect();
    inputs.sort_unstable();
    assert_eq!(inputs, vec![200, 800]);

    let second = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(second.inserted_records, 0);
    assert_eq!(second.parsed_records, 0);
    assert_eq!(grok_request_logs(&db).len(), 2);
}

#[test]
fn grok_host_usage_json_dedups_against_updates_jsonl_turn_identity() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let session_id = "sess-both";
    let updates_path = root
        .path()
        .join("sessions")
        .join(session_id)
        .join("updates.jsonl");
    fs::create_dir_all(updates_path.parent().unwrap()).unwrap();
    write_jsonl(
        &updates_path,
        &[json!({
            "method": "_x.ai/session/update",
            "timestamp": THEN,
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "turn_completed",
                    "prompt_id": "turn-1",
                    "usage": {
                        "modelUsage": {
                            "grok-build": {
                                "inputTokens": 100,
                                "outputTokens": 10,
                                "cachedReadTokens": 0,
                                "totalTokens": 110,
                                "modelCalls": 1
                            }
                        }
                    }
                }
            }
        })],
    );
    write_grok_host_usage(
        root.path(),
        "agent-host",
        session_id,
        &grok_host_usage_json(
            session_id,
            vec![
                grok_host_turn(1, "turn-1", THEN, "grok-build", 100, 10, 0),
                grok_host_turn(2, "turn-2", THEN - 10, "grok-build", 200, 20, 0),
            ],
        ),
    );

    let result = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(result.inserted_records, 2);
    assert_eq!(result.skipped_records, 1);
    assert_eq!(
        grok_request_ids(&db),
        vec![
            format!("SESSION:grok:{session_id}:prompt:turn-1:grok-build"),
            format!("SESSION:grok:{session_id}:prompt:turn-2:grok-build"),
        ]
    );
}

#[test]
fn grok_host_usage_json_proxy_takeover_skips_turn_and_survives_prune_rescan() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let session_id = "sess-proxy";
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO proxy_request_logs (request_id, provider_id, app_type, model,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                created_at, status_code, data_source)
             VALUES ('proxy-grok-turn', 'provider', 'grok', 'grok-build', 999, 99, 0, 0, ?1, 200, 'proxy')",
            params![NOW - 280],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
    let path = write_grok_host_usage(
        root.path(),
        "agent-host",
        session_id,
        &grok_host_usage_json(
            session_id,
            vec![grok_host_turn(
                1,
                "guarded",
                NOW - 300,
                "grok-build",
                100,
                10,
                0,
            )],
        ),
    );

    let first = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(first.inserted_records, 0);
    assert_eq!(first.skipped_records, 1);
    assert_eq!(grok_request_logs(&db).len(), 1, "only the proxy row exists");

    let source_id = format!(
        "grok:{}",
        super::super::source_identity(GatewayUsageTool::Grok, &path)
    );
    let guarded_id = format!("SESSION:grok:{session_id}:prompt:guarded:grok-build");
    assert!(
        load_states(&db)
            .unwrap()
            .get(&source_id)
            .unwrap()
            .records
            .contains_key(&guarded_id),
        "takeover guard must leave a ledger tombstone"
    );

    let old = (Utc::now() - chrono::Duration::days(400)).timestamp();
    db.with_conn(|conn| {
        conn.execute("UPDATE proxy_request_logs SET created_at = ?1", [old])
            .map_err(|error| error.to_string())?;
        usage_stats::rollup_and_prune(conn, 7)
    })
    .unwrap();
    assert_eq!(grok_request_logs(&db).len(), 0);

    fs::write(
        &path,
        grok_host_usage_json(
            session_id,
            vec![
                grok_host_turn(1, "guarded", NOW - 300, "grok-build", 100, 10, 0),
                grok_host_turn(2, "new", NOW - 100, "grok-build", 200, 20, 0),
            ],
        ),
    )
    .unwrap();
    let second = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(second.inserted_records, 1);
    assert_eq!(
        grok_request_ids(&db),
        vec![format!("SESSION:grok:{session_id}:prompt:new:grok-build")]
    );
}

#[test]
fn grok_host_usage_json_resume_after_prune_imports_only_new_turns() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let session_id = "sess-resume";
    let old_turn_at = NOW - 7200;
    let new_turn_at = NOW - 3600;
    let path = write_grok_host_usage(
        root.path(),
        "agent-host",
        session_id,
        &grok_host_usage_json(
            session_id,
            vec![grok_host_turn(
                1,
                "t-old",
                old_turn_at,
                "grok-build",
                100,
                20,
                0,
            )],
        ),
    );
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Grok, root.path()).inserted_records,
        1
    );
    let old = (Utc::now() - chrono::Duration::days(400)).timestamp();
    db.with_conn(|conn| {
        conn.execute("UPDATE proxy_request_logs SET created_at = ?1", [old])
            .map_err(|error| error.to_string())?;
        usage_stats::rollup_and_prune(conn, 7)
    })
    .unwrap();
    assert_eq!(grok_request_logs(&db).len(), 0);

    fs::write(
        &path,
        grok_host_usage_json(
            session_id,
            vec![
                grok_host_turn(1, "t-old", old_turn_at, "grok-build", 100, 20, 0),
                grok_host_turn(2, "t-new", new_turn_at, "grok-build", 200, 40, 0),
            ],
        ),
    )
    .unwrap();
    let resumed = run_sync(&db, GatewayUsageTool::Grok, root.path());
    assert_eq!(resumed.inserted_records, 1);
    assert_eq!(resumed.skipped_records, 1);
    assert_eq!(
        grok_request_ids(&db),
        vec![format!("SESSION:grok:{session_id}:prompt:t-new:grok-build")]
    );

    db.with_conn(|conn| {
        conn.execute("UPDATE proxy_request_logs SET created_at = ?1", [old])
            .map_err(|error| error.to_string())?;
        usage_stats::rollup_and_prune(conn, 7)
    })
    .unwrap();
    let summary = usage_stats::usage_summary(
        &db,
        None,
        None,
        Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Grok)),
        true,
    )
    .unwrap();
    assert_eq!(summary.total_requests, 2);
}

#[test]
fn grok_host_usage_files_discovers_both_storage_roots_and_rebuild_counts_them() {
    let root = tempfile::tempdir().unwrap();
    let host_path = write_grok_host_usage(
        root.path(),
        "agent-host",
        "sess-cli",
        &grok_host_usage_json(
            "sess-cli",
            vec![grok_host_turn(1, "t1", THEN, "grok-build", 100, 10, 0)],
        ),
    );
    let daemon_path = write_grok_host_usage(
        root.path(),
        "agent-host-daemon",
        "sess-desktop",
        &grok_host_usage_json(
            "sess-desktop",
            vec![grok_host_turn(1, "t1", THEN, "grok-build", 100, 10, 0)],
        ),
    );
    let nested = root.path().join("agent-host/sessions/sess-nested/extra");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested.join("usage.json"),
        grok_host_usage_json("sess-nested", vec![]),
    )
    .unwrap();

    let mut expected = vec![host_path.clone(), daemon_path.clone()];
    expected.sort();
    let mut files = super::super::grok::host_usage_files(&[root.path().to_path_buf()]);
    files.sort();
    assert_eq!(files, expected);

    let direct = super::super::grok::host_usage_files(&[root
        .path()
        .join("agent-host")
        .join("sessions")]);
    assert_eq!(direct, vec![host_path]);

    let mut legacy = super::super::grok::host_usage_files(&[root.path().join("sessions")]);
    legacy.sort();
    assert_eq!(legacy, expected);

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let scanned = scan_rebuild_sources(
        &db,
        &[(GatewayUsageTool::Grok, root.path().to_path_buf())],
        None,
        NOW,
        &[],
    )
    .unwrap();
    assert_eq!(scanned, 2);
}

fn desktop_fixture(root: &Path, include_transcript: bool, timestamp: i64) -> (PathBuf, Value) {
    let audit = root.join("local-session/audit.jsonl");
    fs::create_dir_all(audit.parent().unwrap()).unwrap();
    let mut message = claude_message("desktop-message", 10);
    message["timestamp"] = json!(timestamp);
    message["sessionId"] = json!("desktop-session");
    let result = json!({"type":"result","uuid":"desktop-result","session_id":"desktop-session","timestamp":timestamp,
        "usage":message["message"]["usage"],"modelUsage":{"usage-test-model":{"inputTokens":100,"outputTokens":10,"cacheReadInputTokens":80,"cacheCreationInputTokens":20}},"total_cost_usd":0.002});
    let mut partial = message.clone();
    partial["message"]["usage"] = json!({"input_tokens":1,"output_tokens":1});
    write_jsonl(&audit, &[partial, result.clone()]);
    if include_transcript {
        let projects = audit.parent().unwrap().join(".claude/projects/project");
        fs::create_dir_all(&projects).unwrap();
        write_jsonl(&projects.join("desktop-session.jsonl"), &[message]);
    }
    (audit, result)
}

#[test]
fn desktop_transcript_replaces_audit_fallback_before_and_after_archival() {
    for archive_first in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let time = if archive_first {
            (Utc::now() - chrono::Duration::days(400)).timestamp()
        } else {
            THEN
        };
        desktop_fixture(root.path(), false, time);
        run_sync(&db, GatewayUsageTool::ClaudeDesktop, root.path());
        assert_eq!(
            usage_stats::usage_summary(&db, None, None, None, true)
                .unwrap()
                .total_tokens,
            210
        );
        desktop_fixture(root.path(), true, time);
        run_sync(&db, GatewayUsageTool::ClaudeDesktop, root.path());
        assert_eq!(
            usage_stats::usage_summary(&db, None, None, None, true)
                .unwrap()
                .total_tokens,
            210,
            "archive_first={archive_first}"
        );
        assert_eq!(count(&db), 1);
        assert!(load_states(&db)
            .unwrap()
            .values()
            .flat_map(|state| state.records.values())
            .any(|record| record.retired));
        run_sync(&db, GatewayUsageTool::ClaudeDesktop, root.path());
        assert_eq!(count(&db), 1);
    }
}

#[test]
fn desktop_legacy_unknown_rollup_is_repaired_only_when_the_bucket_reconciles() {
    for unrelated_unknown in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let time = (Utc::now() - chrono::Duration::days(400)).timestamp();
        let (_, result) = desktop_fixture(root.path(), true, time);
        let record = parsers::parse_value(
            GatewayUsageTool::ClaudeDesktop,
            &result,
            "desktop-session",
            1,
            time,
        )
        .unwrap();
        let mut state = SourceState::default();
        state.records.insert(
            record.request_id.clone(),
            ImportedRecord {
                fingerprint: record.legacy_fingerprint(),
                ..Default::default()
            },
        );
        db.with_conn(|conn| {
            save_state(conn, "claude_desktop:audit", &state)?;
            conn.execute("INSERT INTO usage_daily_rollups (date,app_type,provider_id,model,request_count,success_count,input_tokens,output_tokens,cache_read_tokens,cache_creation_tokens,total_cost_usd,avg_latency_ms,latency_sample_count)
                VALUES (date(?1,'unixepoch','localtime'),'claude_desktop','session','unknown',?2,?2,?3,10,80,20,'0',0,0)", params![time, if unrelated_unknown {2} else {1}, if unrelated_unknown {107} else {100}]).map_err(|error| error.to_string())?;
            Ok(())
        }).unwrap();
        run_sync(&db, GatewayUsageTool::ClaudeDesktop, root.path());
        let states = load_states(&db).unwrap();
        assert_eq!(
            states["claude_desktop:audit"].records[&record.request_id].retired,
            !unrelated_unknown
        );
        assert_eq!(count(&db), if unrelated_unknown { 3 } else { 1 });
        run_sync(&db, GatewayUsageTool::ClaudeDesktop, root.path());
        assert_eq!(count(&db), if unrelated_unknown { 3 } else { 1 });
    }
}

#[test]
fn kimi_wire_and_store_mirrors_use_the_same_native_event_identity() {
    let root = tempfile::tempdir().unwrap();
    let wire_dir = root.path().join("sessions/kimi-session/agents/main");
    let tree_dir = root.path().join("store/trees/kimi-session");
    fs::create_dir_all(&wire_dir).unwrap();
    fs::create_dir_all(&tree_dir).unwrap();
    let usage = json!({"type":"usage.record","agentId":"main","model":"kimi-test","time":THEN*1000,
        "usageScope":"turn","usage":{"inputOther":20,"output":10,"inputCacheRead":80,"inputCacheCreation":5}});
    write_jsonl(
        &wire_dir.join("wire.jsonl"),
        &[
            json!({"type":"metadata","protocol_version":"1.0"}),
            usage.clone(),
            json!({"type":"agent.status.updated","usage":{"total":{"inputOther":999999,"output":999999}}}),
        ],
    );
    write_jsonl(
        &tree_dir.join("main.jsonl"),
        &[
            json!({"version":1,"tree":"kimi-session","branch":"main","createdAt":THEN*1000}),
            json!({"kind":"entry","seq":1,"ts":THEN*1000,"type":"usage.record","payload":{"kind":"event","data":usage}}),
        ],
    );
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let result = run_sync(&db, GatewayUsageTool::Kimi, root.path());
    assert_eq!(result.failed_files, 0);
    assert_eq!(count(&db), 1);
    assert_eq!(
        usage_stats::usage_summary(&db, None, None, None, true)
            .unwrap()
            .total_tokens,
        115
    );
    let logs =
        usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true).unwrap();
    assert_eq!(logs.data[0].upstream_model_id, "kimi-test");
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Kimi, root.path()).inserted_records,
        0
    );
}

#[test]
fn kimi_loop_request_recovers_models_effort_and_provider_without_step_end() {
    let root = tempfile::tempdir().unwrap();
    let wire_dir = root.path().join("sessions/kimi-recover/agents/main");
    fs::create_dir_all(&wire_dir).unwrap();
    let base = THEN * 1000;
    write_jsonl(
        &wire_dir.join("wire.jsonl"),
        &[
            json!({"type":"context.append_loop_event","time":base,"agentId":"main",
                "event":{"type":"step.begin","uuid":"step-loop","turnId":"0","step":1}}),
            json!({"type":"llm.request","time":base+10,"agentId":"main","kind":"loop",
                "turnStep":"0.1","model":"kimi-k3","modelAlias":"kimi-code/kimi-k3",
                "thinkingEffort":"off"}),
            json!({"type":"usage.record","agentId":"main","model":"agent-loop",
                "messageId":"msg-loop","time":base+500,"usageScope":"turn",
                "usage":{"inputOther":100,"output":20,"inputCacheRead":10,
                    "inputCacheCreation":0}}),
            json!({"type":"context.append_loop_event","time":base+1_000,"agentId":"main",
                "event":{"type":"step.begin","uuid":"step-missing","turnId":"0","step":2}}),
            json!({"type":"llm.request","time":base+1_010,"agentId":"main","kind":"loop",
                "turnStep":"0.2","model":"kimi-k3-turbo","modelAlias":"axon/kimi",
                "thinkingEffort":" MAX "}),
            json!({"type":"usage.record","agentId":"main","messageId":"msg-missing",
                "time":base+1_500,"usageScope":"turn",
                "usage":{"inputOther":200,"output":30,"inputCacheRead":0,
                    "inputCacheCreation":0}}),
            json!({"type":"context.append_loop_event","time":base+2_000,"agentId":"main",
                "event":{"type":"step.end","uuid":"step-missing","messageId":"msg-missing",
                    "llmFirstTokenLatencyMs":200,"llmStreamDurationMs":800}}),
        ],
    );
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let result = run_sync(&db, GatewayUsageTool::Kimi, root.path());
    assert_eq!(result.failed_files, 0);
    let rows: Vec<(
        String,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
    )> = db
        .with_conn(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT model, reasoning_effort,
                            json_extract(usage_metadata, '$.native_provider'),
                            duration_ms, first_token_ms
                     FROM proxy_request_logs WHERE app_type = 'kimi'
                     ORDER BY created_at",
                )
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                    ))
                })
                .map_err(|error| error.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "kimi-k3".to_string(),
                Some("none".to_string()),
                Some("kimi-code".to_string()),
                None,
                None,
            ),
            (
                "kimi-k3-turbo".to_string(),
                Some("max".to_string()),
                Some("axon".to_string()),
                Some(1_000),
                Some(200),
            ),
        ]
    );
}

#[test]
fn kimi_step_end_usage_is_imported_once_and_skips_steps_with_usage_record() {
    let root = tempfile::tempdir().unwrap();
    let wire_dir = root.path().join("sessions/kimi-multi/agents/main");
    fs::create_dir_all(&wire_dir).unwrap();
    let base = THEN * 1000;
    write_jsonl(
        &wire_dir.join("wire.jsonl"),
        &[
            json!({"type":"context.append_loop_event","time":base,"agentId":"main",
                "event":{"type":"step.begin","uuid":"step-only","turnId":"0","step":1}}),
            json!({"type":"llm.request","time":base+10,"agentId":"main","kind":"loop",
                "turnStep":"0.1","model":"kimi-step-end",
                "modelAlias":"kimi-code/kimi-step-end","thinkingEffort":"high"}),
            json!({"type":"context.append_loop_event","time":base+1_000,"agentId":"main",
                "event":{"type":"step.end","uuid":"step-only","messageId":"step-only-msg",
                    "llmFirstTokenLatencyMs":300,"llmStreamDurationMs":700,
                    "usage":{"inputOther":100,"output":20,"inputCacheRead":10,
                        "inputCacheCreation":0}}}),
            json!({"type":"context.append_loop_event","time":base+2_000,"agentId":"main",
                "event":{"type":"step.begin","uuid":"step-both","turnId":"0","step":2}}),
            json!({"type":"llm.request","time":base+2_010,"agentId":"main","kind":"loop",
                "turnStep":"0.2","model":"kimi-both","thinkingEffort":"low"}),
            json!({"type":"usage.record","agentId":"main","model":"agent-loop",
                "messageId":"both-msg","time":base+2_500,"usageScope":"turn",
                "usage":{"inputOther":200,"output":30,"inputCacheRead":0,
                    "inputCacheCreation":0}}),
            json!({"type":"context.append_loop_event","time":base+3_000,"agentId":"main",
                "event":{"type":"step.end","uuid":"step-both","messageId":"both-msg",
                    "llmFirstTokenLatencyMs":100,"llmStreamDurationMs":900,
                    "usage":{"inputOther":200,"output":30,"inputCacheRead":0,
                        "inputCacheCreation":0}}}),
            json!({"type":"context.append_loop_event","time":base+4_000,"agentId":"main",
                "event":{"type":"step.begin","uuid":"no-msg","turnId":"0","step":3}}),
            json!({"type":"llm.request","time":base+4_010,"agentId":"main","kind":"loop",
                "turnStep":"0.3","model":"kimi-no-msg"}),
            json!({"type":"context.append_loop_event","time":base+5_000,"agentId":"main",
                "event":{"type":"step.end","uuid":"no-msg",
                    "llmFirstTokenLatencyMs":50,"llmStreamDurationMs":450,
                    "usage":{"inputOther":40,"output":5,"inputCacheRead":0,
                        "inputCacheCreation":0}}}),
        ],
    );
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let result = run_sync(&db, GatewayUsageTool::Kimi, root.path());
    assert_eq!(result.failed_files, 0);
    assert_eq!(result.inserted_records, 3);
    let rows: Vec<(
        String,
        String,
        i64,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
        Option<String>,
    )> = db
        .with_conn(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT request_id, model, input_tokens, output_tokens,
                            cache_read_tokens, duration_ms, first_token_ms, reasoning_effort
                     FROM proxy_request_logs WHERE app_type = 'kimi' ORDER BY created_at",
                )
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, Option<i64>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                })
                .map_err(|error| error.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())
        })
        .unwrap();
    assert_eq!(rows.len(), 3);
    let row_for = |model: &str| {
        rows.iter()
            .find(|row| row.1 == model)
            .unwrap_or_else(|| panic!("missing row for {model}"))
    };
    let step_end = row_for("kimi-step-end");
    assert_eq!(
        (
            step_end.2,
            step_end.3,
            step_end.4,
            step_end.5,
            step_end.6,
            step_end.7.as_deref(),
        ),
        (100, 20, 10, Some(1_000), Some(300), Some("high"))
    );
    let both = row_for("kimi-both");
    assert_eq!(
        (
            both.2,
            both.3,
            both.5,
            both.6,
            both.7.as_deref(),
        ),
        (200, 30, Some(1_000), Some(100), Some("low"))
    );
    let no_msg = row_for("kimi-no-msg");
    assert_eq!(
        no_msg.0,
        "SESSION:kimi:kimi-multi:main:step:no-msg"
    );
    assert_eq!(
        (
            no_msg.2,
            no_msg.3,
            no_msg.5,
            no_msg.6,
        ),
        (40, 5, Some(500), Some(50))
    );
}

#[test]
fn python_kimi_status_updates_and_nested_subagents_preserve_usage_without_guessing_models() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("session");
    fs::create_dir_all(session.join("subagents/child")).unwrap();
    let status = json!({"type":"StatusUpdate","payload":{"message_id":"kimi-response","context_tokens":99999,
        "token_usage":{"input_other":10,"output":5,"input_cache_read":80,"input_cache_creation":20}}});
    write_jsonl(
        &session.join("wire.jsonl"),
        &[
            json!({"timestamp":THEN as f64+0.25,"message":status}),
            json!({"timestamp":THEN as f64+0.5,"message":{"type":"SubagentEvent","payload":{"agent_id":"child","event":status}}}),
            json!({"timestamp":THEN,"message":{"type":"StatusUpdate","payload":{"context_usage":0.9,"context_tokens":999999}}}),
        ],
    );
    write_jsonl(
        &session.join("subagents/child/wire.jsonl"),
        &[json!({"timestamp":THEN,"message":status})],
    );
    let db = SqliteDbState::in_memory_for_test().unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::KimiCli, root.path()).failed_files,
        0
    );
    assert_eq!(count(&db), 1);
    let logs = usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            cli_key: Some(GatewayUsageToolFilter::from(GatewayUsageTool::KimiCli)),
            ..Default::default()
        },
        0,
        10,
        true,
    )
    .unwrap();
    assert_eq!(logs.data[0].total_tokens, 115);
    assert_eq!(logs.data[0].upstream_model_id, "unknown");
    assert_eq!(logs.data[0].created_at.timestamp(), THEN);
}

/// Legacy Python Kimi stores sessions under `sessions/<md5(project)>/<session>/`
/// and lists the real paths in `kimi.json`. The directory key is an MD5, so a
/// lookup hashing with SHA-256 never matches and the project silently stays
/// empty.
#[test]
fn python_kimi_resolves_the_project_through_the_md5_directory_name() {
    let root = tempfile::tempdir().unwrap();
    let project = "D:/work/kimi-repo";
    let digest = format!("{:x}", md5::compute(project.as_bytes()));
    let session = root
        .path()
        .join("sessions")
        .join(&digest)
        .join("legacy-session");
    fs::create_dir_all(&session).unwrap();
    fs::write(
        root.path().join("kimi.json"),
        serde_json::to_string(&json!({"work_dirs": [{"path": project}]})).unwrap(),
    )
    .unwrap();
    write_jsonl(
        &session.join("wire.jsonl"),
        &[
            json!({"timestamp": THEN as f64,"message":{"type":"StatusUpdate",
            "payload":{"message_id":"legacy","token_usage":{"input_other":7,"output":3}}}}),
        ],
    );
    let db = SqliteDbState::in_memory_for_test().unwrap();
    run_sync(&db, GatewayUsageTool::KimiCli, root.path());
    let projects = usage_stats::project_stats(&db, None, None, None, true).unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].project_path, project);
}

#[test]
fn hermes_cumulative_wal_updates_charge_only_deltas_and_reconcile_actual_cost() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state.db");
    let source = Connection::open(&path).unwrap();
    source.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
        CREATE TABLE sessions(id TEXT PRIMARY KEY, input_tokens INTEGER, output_tokens INTEGER, api_call_count INTEGER);
        CREATE TABLE session_model_usage(session_id TEXT, model TEXT, billing_provider TEXT, billing_base_url TEXT, billing_mode TEXT, task TEXT,
            api_call_count INTEGER, input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER,
            estimated_cost_usd REAL, actual_cost_usd REAL, first_seen REAL, last_seen REAL, cost_status TEXT);
        INSERT INTO sessions VALUES ('hermes-session',999999,999999,999);").unwrap();
    source.execute("INSERT INTO session_model_usage VALUES ('hermes-session','hermes-model','historical','https://example.test/v1','api','',3,100,20,80,10,0.03,0,?1,?2,'estimated')", params![THEN-86400, THEN]).unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        1
    );
    let first = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
    assert_eq!(first.total_tokens, 210);
    assert_eq!(first.total_requests, 3);
    assert_eq!(first.total_cost_usd, "0.030000");
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        0
    );
    source.execute("UPDATE session_model_usage SET input_tokens = 120, output_tokens = 25, api_call_count = 4, estimated_cost_usd = 0.04, last_seen = ?1", [THEN+10]).unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        1
    );
    let summary = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
    assert_eq!(summary.total_tokens, 235);
    assert_eq!(summary.total_requests, 4);
    assert_eq!(summary.total_cost_usd, "0.040000");
    // Final actual billing is smaller than the original estimate.
    source.execute("UPDATE session_model_usage SET actual_cost_usd = 0.035, cost_status = 'actual', last_seen = ?1", [THEN+20]).unwrap();
    run_sync(&db, GatewayUsageTool::Hermes, root.path());
    let corrected = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
    assert_eq!(corrected.total_requests, 4);
    assert_eq!(corrected.total_tokens, 235);
    assert_eq!(corrected.total_cost_usd, "0.035000");
    let correction_only =
        usage_stats::usage_summary_by_cli(&db, Some(THEN + 20), Some(THEN + 20), true).unwrap();
    assert_eq!(correction_only.len(), 1);
    assert_eq!(correction_only[0].cli_key, GatewayUsageTool::Hermes);
    assert_eq!(correction_only[0].summary.total_requests, 0);
    assert_eq!(correction_only[0].summary.total_tokens, 0);
    assert_eq!(correction_only[0].summary.total_cost_usd, "-0.005000");
    let logs =
        usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true).unwrap();
    assert!(logs
        .data
        .iter()
        .all(|row| row.usage_metadata.as_ref().unwrap().granularity
            == SessionUsageGranularity::Session));
    assert!(logs
        .data
        .iter()
        .any(|row| row.total_cost_usd.starts_with('-')));
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        0
    );
    assert_eq!(
        source
            .query_row("SELECT input_tokens FROM sessions", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        999999
    );
}

#[test]
fn hermes_equal_model_counters_and_repeated_cost_corrections_stay_independent() {
    let root = tempfile::tempdir().unwrap();
    let source = Connection::open(root.path().join("state.db")).unwrap();
    source.execute_batch("CREATE TABLE session_model_usage(session_id TEXT, model TEXT, input_tokens INTEGER, output_tokens INTEGER,
        api_call_count INTEGER, estimated_cost_usd REAL, actual_cost_usd REAL, cost_status TEXT, last_seen INTEGER);").unwrap();
    for model in ["model-a", "model-b"] {
        source.execute("INSERT INTO session_model_usage VALUES ('shared-session',?1,100,20,1,0.04,0,'estimated',?2)", params![model, THEN]).unwrap();
    }
    let db = SqliteDbState::in_memory_for_test().unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        2
    );
    for (cost, total) in [(0.03, "0.070000"), (0.04, "0.080000"), (0.03, "0.070000")] {
        source.execute("UPDATE session_model_usage SET actual_cost_usd=?1,cost_status='actual' WHERE model='model-a'", [cost]).unwrap();
        assert_eq!(
            run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
            1
        );
        let summary = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.total_tokens, 240);
        assert_eq!(summary.total_cost_usd, total);
        assert_eq!(
            run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
            0
        );
    }
    let models = usage_stats::model_stats(&db, None, None, None, true).unwrap();
    assert_eq!(models.len(), 2);
    assert!(models.iter().all(|model| model.total_tokens == 120));
}

#[test]
fn hermes_richer_schema_does_not_rebill_an_imported_legacy_total() {
    let root = tempfile::tempdir().unwrap();
    let source = Connection::open(root.path().join("state.db")).unwrap();
    source.execute_batch("CREATE TABLE sessions(id TEXT,model TEXT,input_tokens INTEGER,output_tokens INTEGER,api_call_count INTEGER);
        INSERT INTO sessions VALUES ('old-session','latest-model',100,10,2)").unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    run_sync(&db, GatewayUsageTool::Hermes, root.path());
    assert_eq!(count(&db), 2);
    source.execute_batch("CREATE TABLE session_model_usage(session_id TEXT,model TEXT,input_tokens INTEGER,output_tokens INTEGER,api_call_count INTEGER);
        INSERT INTO session_model_usage VALUES ('old-session','model-a',60,6,1),('old-session','model-b',40,4,1);").unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        0
    );
    assert_eq!(count(&db), 2);
    source.execute("UPDATE session_model_usage SET input_tokens = 70, output_tokens = 8, api_call_count = 2 WHERE model = 'model-a'", []).unwrap();
    run_sync(&db, GatewayUsageTool::Hermes, root.path());
    assert_eq!(count(&db), 3);
    assert_eq!(
        usage_stats::usage_summary(&db, None, None, None, true)
            .unwrap()
            .total_tokens,
        122
    );
}

#[test]
fn hermes_merges_the_v21_table_and_keeps_the_larger_row_per_key() {
    let root = tempfile::tempdir().unwrap();
    let source = Connection::open(root.path().join("state.db")).unwrap();
    source
        .execute_batch(
            "CREATE TABLE session_model_usage_v21(session_id TEXT, model TEXT, input_tokens INTEGER,
                output_tokens INTEGER, api_call_count INTEGER, last_seen INTEGER);
             CREATE TABLE session_model_usage(session_id TEXT, model TEXT, input_tokens INTEGER,
                output_tokens INTEGER, api_call_count INTEGER, last_seen INTEGER);
             -- One shared logical row: the newer table holds more of it.
             INSERT INTO session_model_usage_v21 VALUES ('shared','model-a',100,10,1,?1);
             INSERT INTO session_model_usage     VALUES ('shared','model-a',120,12,1,?1);
             -- A session that only exists in the retired table.
             INSERT INTO session_model_usage_v21 VALUES ('old-only','model-b',50,5,1,?1);",
        )
        .unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        2
    );
    let summary = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
    assert_eq!(summary.total_tokens, 187);
}

#[test]
fn hermes_reads_one_database_per_profile() {
    let root = tempfile::tempdir().unwrap();
    let root_db = Connection::open(root.path().join("state.db")).unwrap();
    root_db
        .execute_batch(
            "CREATE TABLE session_model_usage(session_id TEXT, model TEXT, input_tokens INTEGER,
                output_tokens INTEGER, api_call_count INTEGER, last_seen INTEGER);
             INSERT INTO session_model_usage VALUES ('root-session','model-a',100,10,1,0);",
        )
        .unwrap();
    let profile_dir = root.path().join("profiles/alt");
    fs::create_dir_all(&profile_dir).unwrap();
    let profile_db = Connection::open(profile_dir.join("state.db")).unwrap();
    profile_db
        .execute_batch(
            "CREATE TABLE session_model_usage(session_id TEXT, model TEXT, input_tokens INTEGER,
                output_tokens INTEGER, api_call_count INTEGER, last_seen INTEGER);
             INSERT INTO session_model_usage VALUES ('profile-session','model-b',200,20,1,0);",
        )
        .unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        2
    );
    let summary = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
    assert_eq!(summary.total_tokens, 330);
    // A second pass is still a no-op, which proves the two databases kept
    // separate ledger identities instead of overwriting one another.
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        0
    );
}

#[test]
fn hermes_does_not_add_the_session_rollup_when_a_main_loop_row_exists() {
    let root = tempfile::tempdir().unwrap();
    let source = Connection::open(root.path().join("state.db")).unwrap();
    source
        .execute_batch(
            "CREATE TABLE sessions(id TEXT PRIMARY KEY, input_tokens INTEGER, output_tokens INTEGER,
                api_call_count INTEGER);
             CREATE TABLE session_model_usage(session_id TEXT, model TEXT, task TEXT,
                input_tokens INTEGER, output_tokens INTEGER, api_call_count INTEGER,
                last_seen INTEGER);
             INSERT INTO sessions VALUES ('loop-session',999999,999999,999);
             INSERT INTO session_model_usage VALUES ('loop-session','model-a','',100,10,1,0);",
        )
        .unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    assert_eq!(
        run_sync(&db, GatewayUsageTool::Hermes, root.path()).inserted_records,
        1
    );
    let summary = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
    assert_eq!(summary.total_tokens, 110);
}

#[test]
fn openclaw_prefers_sqlite_and_deduplicates_file_and_database_archives() {
    let root = tempfile::tempdir().unwrap();
    let agent = root.path().join("main/agent");
    let sessions = root.path().join("main/sessions");
    fs::create_dir_all(&agent).unwrap();
    fs::create_dir_all(&sessions).unwrap();
    let source = Connection::open(agent.join("openclaw-agent.sqlite")).unwrap();
    source.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
        CREATE TABLE transcript_events(session_id TEXT, seq INTEGER, event_json TEXT, created_at INTEGER);
        CREATE TABLE session_transcript_archives(session_id TEXT,generation TEXT,encoding TEXT,archive_blob BLOB,created_at INTEGER);").unwrap();
    let mut message = pi_message("openclaw-message", 100, 10);
    message["message"]["usage"] = json!({"input_tokens":100,"output_tokens":20,"input_tokens_details":{"cached_tokens":80},"reasoning_tokens":10});
    source
        .execute(
            "INSERT INTO transcript_events VALUES ('openclaw-session',1,?1,?2)",
            params![message.to_string(), THEN * 1000],
        )
        .unwrap();
    let mut stale_file = message.clone();
    stale_file["message"]["usage"]["output_tokens"] = json!(1);
    write_jsonl(
        &sessions.join("openclaw-session.jsonl"),
        &[
            json!({"type":"session","id":"openclaw-session"}),
            stale_file,
        ],
    );
    let archived = format!(
        "{}\n{}\n",
        json!({"type":"session","id":"archived-session"}),
        pi_message("archive-message", 5, 2)
    );
    let compressed = zstd::stream::encode_all(archived.as_bytes(), 0).unwrap();
    source
        .execute(
            "INSERT INTO session_transcript_archives VALUES ('archived-session','g1','zstd',?1,?2)",
            params![compressed, THEN * 1000],
        )
        .unwrap();
    fs::write(
        sessions.join("archived-session.jsonl.reset.2026-09-10T00-00-00Z.zst"),
        compressed,
    )
    .unwrap();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let result = run_sync(&db, GatewayUsageTool::OpenClaw, root.path());
    assert_eq!(result.failed_files, 0);
    assert_eq!(count(&db), 2);
    assert_eq!(
        usage_stats::usage_summary(&db, None, None, None, true)
            .unwrap()
            .total_tokens,
        227
    );
    source.execute("UPDATE transcript_events SET event_json = json_set(event_json,'$.message.usage.output_tokens',30)", []).unwrap();
    run_sync(&db, GatewayUsageTool::OpenClaw, root.path());
    assert_eq!(count(&db), 2);
    assert_eq!(
        usage_stats::usage_summary(&db, None, None, None, true)
            .unwrap()
            .total_tokens,
        237
    );
    assert_eq!(
        run_sync(&db, GatewayUsageTool::OpenClaw, root.path()).inserted_records,
        0
    );
}

#[test]
fn usage_source_and_historical_provider_filters_round_trip() {
    let root = tempfile::tempdir().unwrap();
    write_jsonl(
        &root.path().join("session.jsonl"),
        &[pi_message("filter", 10, 2)],
    );
    let db = SqliteDbState::in_memory_for_test().unwrap();
    run_sync(&db, GatewayUsageTool::Pi, root.path());
    insert_proxy(&db, "proxy-filter");
    let filters = GatewayRequestLogFilters {
        data_source: Some("session".into()),
        provider_name: Some("historical-provider".into()),
        ..Default::default()
    };
    let logs = usage_stats::request_logs(&db, &filters, 0, 10, true).unwrap();
    assert_eq!(logs.total, 1);
    assert_eq!(logs.data[0].cli_key, GatewayUsageTool::Pi);
    assert_eq!(
        usage_stats::request_logs(
            &db,
            &GatewayRequestLogFilters {
                data_source: Some("proxy".into()),
                ..Default::default()
            },
            0,
            10,
            true,
        )
        .unwrap()
        .total,
        1
    );
}

#[test]
#[ignore = "Read-only developer session verification; writes usage to a temporary database only"]
fn local_native_sources_read_only_smoke() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let sources = [
        GatewayUsageTool::Pi,
        GatewayUsageTool::OhMyPi,
        GatewayUsageTool::Dsh,
        GatewayUsageTool::Grok,
        GatewayUsageTool::ClaudeDesktop,
    ]
    .into_iter()
    .flat_map(|tool| {
        default_session_roots(&db, tool)
            .into_iter()
            .map(move |root| (tool, root))
    })
    .collect::<Vec<_>>();
    let result = sync_sources(&db, &sources, Utc::now().timestamp(), false).unwrap();
    assert_eq!(result.failed_files, 0);
    let before = usage_stats::usage_summary_by_cli(&db, None, None, true).unwrap();
    for item in &before {
        println!(
            "{}: calls={} tokens={}",
            item.cli_key.as_str(),
            item.summary.total_requests,
            item.summary.total_tokens
        );
    }
    let repeated = sync_sources(&db, &sources, Utc::now().timestamp(), false).unwrap();
    assert_eq!(repeated.inserted_records, 0);
    assert_eq!(
        usage_stats::usage_summary_by_cli(&db, None, None, true).unwrap(),
        before
    );
    println!(
        "scanned={} parsed={} inserted={} updated={} repeated_inserted={}",
        result.scanned_files,
        result.parsed_records,
        result.inserted_records,
        result.updated_records,
        repeated.inserted_records
    );
}

#[test]
#[ignore = "Copies the local application database through a read-only connection; reconciles only the temporary copy"]
fn local_database_reconciliation_on_a_snapshot() {
    let source_path = dirs::data_dir()
        .unwrap()
        .join("com.ai-toolbox/ai-toolbox.db");
    let source =
        Connection::open_with_flags(&source_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let copy = temporary.path().join("usage-reconciliation.db");
    source.backup(rusqlite::MAIN_DB, &copy, None).unwrap();
    drop(source);
    let db = SqliteDbState::open(copy).unwrap();
    let before = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
    let proxy_count = |db: &SqliteDbState| {
        db.with_conn(|conn| {
        conn.query_row("SELECT COUNT(*) FROM proxy_request_logs WHERE COALESCE(data_source,'proxy')='proxy'",[],|row| row.get::<_,u32>(0)).map_err(|error|error.to_string())
    }).unwrap()
    };
    let before_proxies = proxy_count(&db);
    let mut states = load_states(&db).unwrap();
    let mut claims = states
        .values()
        .flat_map(|state| state.records.iter())
        .filter_map(|(id, state)| {
            state
                .matched_proxy_id
                .as_ref()
                .map(|proxy| (proxy.clone(), id.clone()))
        })
        .collect();
    let reconciled = reconcile_late_proxy_rows(&db, &mut states, &mut claims).unwrap();
    let after = usage_stats::usage_summary(&db, None, None, None, true).unwrap();
    assert_eq!(proxy_count(&db), before_proxies);
    assert_eq!(before.total_requests - after.total_requests, reconciled);
    assert_eq!(
        reconcile_late_proxy_rows(&db, &mut states, &mut claims).unwrap(),
        0
    );
    println!("snapshot_reconciled={reconciled} token_contribution_removed={} gateway_rows_preserved={before_proxies}",before.total_tokens-after.total_tokens);
}

#[test]
#[ignore = "Verifies the local DSH parser upgrade on a temporary database copy; requires all original DSH transcripts"]
fn local_dsh_parser_upgrade_on_a_snapshot() {
    let source_path = dirs::data_dir()
        .unwrap()
        .join("com.ai-toolbox/ai-toolbox.db");
    let source =
        Connection::open_with_flags(&source_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let copy = temporary.path().join("dsh-parser-upgrade.db");
    source.backup(rusqlite::MAIN_DB, &copy, None).unwrap();
    drop(source);
    let db = SqliteDbState::open(copy).unwrap();
    let sources = default_session_roots(&db, GatewayUsageTool::Dsh)
        .into_iter()
        .map(|root| (GatewayUsageTool::Dsh, root))
        .collect::<Vec<_>>();
    let before =
        usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Dsh)), true).unwrap();
    let fresh = SqliteDbState::in_memory_for_test().unwrap();
    let now = Utc::now().timestamp();
    assert_eq!(
        sync_sources(&fresh, &sources, now, false)
            .unwrap()
            .failed_files,
        0
    );
    let expected =
        usage_stats::usage_summary(&fresh, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Dsh)), true).unwrap();
    let upgraded = sync_sources(&db, &sources, now, false).unwrap();
    assert_eq!(upgraded.failed_files, 0);
    let after =
        usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Dsh)), true).unwrap();
    println!("dsh_snapshot_before_calls={} before_tokens={} after_calls={} after_tokens={} fresh_calls={} fresh_tokens={} inserted={}", before.total_requests, before.total_tokens, after.total_requests, after.total_tokens, expected.total_requests, expected.total_tokens, upgraded.inserted_records);
    assert_eq!(after.total_requests, expected.total_requests);
    assert_eq!(after.total_tokens, expected.total_tokens);
    assert_eq!(
        sync_sources(&db, &sources, now, false)
            .unwrap()
            .inserted_records,
        0
    );
    assert_eq!(
        usage_stats::usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Dsh)), true).unwrap(),
        after
    );
}
