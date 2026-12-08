//! End-to-end import of plugin CLI agent usage (`magpie.agent` +
//! `sessions.usage`) into the Gateway session ledger.
//!
//! The agent manifests are built directly with a temporary home so the tests
//! never depend on the machine's real `~`; production discovery is covered by
//! `agent_commands` and by the manifest unit tests.

use super::*;
use crate::coding::proxy_gateway::types::{GatewayRequestLogFilters, GatewayUsageToolFilter};
use crate::coding::proxy_gateway::usage_stats;
use crate::plugins::agent_rt::{manifest_from_agent_value, AgentManifest, AgentSource};
use serde_json::{json, Value};

const AGENT_MODEL: &str = "agent-test-model";

fn usage_plugin_js(agent_id: &str, honors_since: bool) -> String {
    format!(
        r#"
        export const agent = {{ id: "{agent_id}", name: "{agent_id}", config: "~/.{agent_id}/config.json" }};

        export function collectSessionUsage({{ roots, sinceMs, parserRevision, nowMs }}) {{
          const files = host.listFiles("logs", "", 100);
          const out = [];
          for (const file of files) {{
            const text = String(host.readFileText("logs", file.relPath, 1048576));
            for (const line of text.split("\n")) {{
              if (!line.trim()) continue;
              const row = JSON.parse(line);
              if ({honors_since} && sinceMs !== null && sinceMs !== undefined && row.createdAt <= sinceMs) continue;
              out.push({{
                recordId: row.recordId,
                sessionId: row.sessionId || row.recordId,
                model: row.model,
                createdAt: row.createdAt,
                inputTokens: row.inputTokens,
                outputTokens: row.outputTokens,
                cacheReadTokens: row.cacheReadTokens || 0,
                cacheCreationTokens: row.cacheCreationTokens || 0,
                reportedCostUsd: row.reportedCostUsd === undefined ? null : row.reportedCostUsd,
                projectPath: row.projectPath === undefined ? null : row.projectPath,
                envelopeId: row.envelopeId === undefined ? null : row.envelopeId,
                granularity: row.granularity || "request",
                callCount: 1,
                nativeProvider: "plugin-rev-" + parserRevision,
                nowMs,
                rootsSeen: roots.length,
              }});
            }}
          }}
          return out;
        }}
        "#
    )
}

fn agent_manifest(home: &Path, agent_id: &str, js: &str) -> AgentManifest {
    let package = home.join(format!("{agent_id}-package"));
    fs::create_dir_all(&package).unwrap();
    let entry = package.join("agent.js");
    fs::write(&entry, js).unwrap();
    let value = json!({
        "id": agent_id,
        "name": agent_id,
        "config": format!("~/.{agent_id}/config.json"),
        "sessions": {
            "readOnly": true,
            "roots": [{
                "id": "logs",
                "kind": "dir",
                "path": format!("~/.{agent_id}/logs"),
                "extensions": ["jsonl"]
            }],
            "usage": { "enabled": true, "parserRevision": 2 }
        }
    });
    manifest_from_agent_value(
        &package,
        &entry,
        &value,
        home,
        AgentSource::Plugin(agent_id.to_string()),
        "1.0.0".to_string(),
    )
    .expect("agent manifest")
}

fn write_usage_rows(home: &Path, agent_id: &str, rows: &[Value]) {
    let directory = home.join(format!(".{agent_id}/logs"));
    fs::create_dir_all(&directory).unwrap();
    write_jsonl(&directory.join("usage.jsonl"), rows);
}

fn usage_row(record_id: &str, session_id: &str, offset: i64, project: &str) -> Value {
    json!({
        "recordId": record_id,
        "sessionId": session_id,
        "model": AGENT_MODEL,
        "createdAt": (THEN + offset) * 1000,
        "inputTokens": 100,
        "outputTokens": 50,
        "cacheReadTokens": 0,
        "cacheCreationTokens": 0,
        "projectPath": project,
    })
}

fn insert_agent_pricing(db: &SqliteDbState) {
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO model_pricing (model_id, display_name, input_cost_per_million,
             output_cost_per_million, cache_read_cost_per_million, cache_creation_cost_per_million)
             VALUES (?1, 'Agent Test', '2', '4', '0', '0')",
            [AGENT_MODEL],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();
}

fn ledger_rows(db: &SqliteDbState) -> Vec<(String, String, String, String)> {
    db.with_conn(|conn| {
        let mut statement = conn
            .prepare(
                "SELECT request_id, app_type, COALESCE(data_source, ''), COALESCE(session_id, '')
                 FROM proxy_request_logs ORDER BY request_id",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    })
    .unwrap()
}

fn alpha_beta_agents(home: &Path) -> (AgentManifest, AgentManifest) {
    let alpha = agent_manifest(home, "alpha", &usage_plugin_js("alpha", false));
    let beta = agent_manifest(home, "beta", &usage_plugin_js("beta", true));
    write_usage_rows(
        home,
        "alpha",
        &[
            usage_row("alpha-1", "alpha-session", 0, "/work/alpha"),
            usage_row("alpha-2", "alpha-session", 1, "/work/alpha"),
        ],
    );
    write_usage_rows(
        home,
        "beta",
        &[
            usage_row("beta-1", "beta-session", 0, "/work/beta"),
            usage_row("beta-2", "beta-session", 1, "/work/beta"),
        ],
    );
    (alpha, beta)
}

#[test]
fn two_plugin_agents_sync_into_independent_usage_namespaces() {
    let home = tempfile::tempdir().unwrap();
    let (alpha, beta) = alpha_beta_agents(home.path());
    let db = SqliteDbState::in_memory_for_test().unwrap();
    insert_agent_pricing(&db);

    let result = sync_sources_with_agent_usage(
        &db,
        &[],
        &[GatewayUsageTool::Agent],
        NOW,
        &[alpha, beta],
    )
    .unwrap();
    assert_eq!(result.failed_files, 0);
    assert_eq!(result.inserted_records, 4);

    let rows = ledger_rows(&db);
    assert_eq!(rows.len(), 4);
    let alpha_ids = rows
        .iter()
        .filter(|(_, app_type, _, _)| app_type == "agent:alpha")
        .map(|(request_id, _, source, session_id)| {
            assert_eq!(source, "session");
            assert_eq!(session_id, "alpha-session");
            request_id.clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        alpha_ids,
        vec![
            "SESSION:agent:alpha:alpha-1".to_string(),
            "SESSION:agent:alpha:alpha-2".to_string(),
        ]
    );
    let beta_ids = rows
        .iter()
        .filter(|(_, app_type, _, _)| app_type == "agent:beta")
        .map(|(request_id, _, _, _)| request_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        beta_ids,
        vec![
            "SESSION:agent:beta:beta-1".to_string(),
            "SESSION:agent:beta:beta-2".to_string(),
        ]
    );

    // Pricing comes from `model_pricing` exactly like every other session row.
    let alpha_filter = GatewayUsageToolFilter::Agent("alpha".to_string());
    let beta_filter = GatewayUsageToolFilter::Agent("beta".to_string());
    let alpha_summary = usage_stats::usage_summary(&db, None, None, Some(&alpha_filter), true).unwrap();
    let beta_summary = usage_stats::usage_summary(&db, None, None, Some(&beta_filter), true).unwrap();
    assert_eq!(alpha_summary.total_requests, 2);
    assert_eq!(alpha_summary.total_tokens, 300);
    assert_eq!(alpha_summary.total_cost_usd, "0.000800");
    assert_eq!(beta_summary.total_requests, 2);
    assert_eq!(beta_summary.total_cost_usd, "0.000800");

    // The per-CLI summary expands the agent group into one row per plugin.
    let by_cli = usage_stats::usage_summary_by_cli(&db, None, None, true).unwrap();
    let agent_rows = by_cli
        .iter()
        .filter(|row| row.cli_key == GatewayUsageTool::Agent)
        .collect::<Vec<_>>();
    assert_eq!(agent_rows.len(), 2);
    let app_types = agent_rows
        .iter()
        .filter_map(|row| row.app_type.as_deref())
        .collect::<Vec<_>>();
    assert!(app_types.contains(&"agent:alpha"));
    assert!(app_types.contains(&"agent:beta"));

    let providers =
        usage_stats::provider_stats(&db, None, None, Some(&alpha_filter), true).unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].app_type.as_deref(), Some("agent:alpha"));
    assert_eq!(providers[0].request_count, 2);

    let models = usage_stats::model_stats(&db, None, None, Some(&beta_filter), true).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].app_type.as_deref(), Some("agent:beta"));
    assert_eq!(models[0].model, AGENT_MODEL);
    assert!(models[0].has_pricing);

    let projects = usage_stats::project_stats(&db, None, None, Some(&alpha_filter), true).unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].project_path, "/work/alpha");
    assert_eq!(projects[0].app_types, vec!["agent:alpha".to_string()]);

    let logs = usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            cli_key: Some(alpha_filter),
            ..Default::default()
        },
        0,
        50,
        true,
    )
    .unwrap();
    assert_eq!(logs.total, 2);
    assert!(logs
        .data
        .iter()
        .all(|row| row.app_type.as_deref() == Some("agent:alpha")));
}

#[test]
fn repeated_sync_skips_known_records_and_honors_the_watermark() {
    let home = tempfile::tempdir().unwrap();
    let (alpha, beta) = alpha_beta_agents(home.path());
    let db = SqliteDbState::in_memory_for_test().unwrap();
    insert_agent_pricing(&db);

    let first = sync_sources_with_agent_usage(
        &db,
        &[],
        &[GatewayUsageTool::Agent],
        NOW,
        &[alpha.clone(), beta.clone()],
    )
    .unwrap();
    assert_eq!(first.inserted_records, 4);

    // Alpha ignores `sinceMs`: the host ledger still recognizes every record
    // by identity and fingerprint. Beta honors it and returns nothing.
    let second = sync_sources_with_agent_usage(
        &db,
        &[],
        &[GatewayUsageTool::Agent],
        NOW + 10,
        &[alpha, beta],
    )
    .unwrap();
    assert_eq!(second.inserted_records, 0);
    assert_eq!(second.parsed_records, 2);
    assert_eq!(second.skipped_records, 2);
    assert_eq!(ledger_rows(&db).len(), 4);

    let summary = usage_stats::usage_summary(
        &db,
        None,
        None,
        Some(&GatewayUsageToolFilter::Agent("alpha".to_string())),
        true,
    )
    .unwrap();
    assert_eq!(summary.total_requests, 2, "the second pass adds nothing");
    assert_eq!(summary.total_tokens, 300);
}

#[test]
fn proxy_rows_with_the_same_envelope_suppress_duplicate_session_imports() {
    let home = tempfile::tempdir().unwrap();
    let agent = agent_manifest(home.path(), "alpha", &usage_plugin_js("alpha", false));
    let mut row = usage_row("alpha-1", "alpha-session", 0, "/work/alpha");
    row["envelopeId"] = json!("env-alpha-1");
    write_usage_rows(home.path(), "alpha", &[row]);

    let db = SqliteDbState::in_memory_for_test().unwrap();
    insert_agent_pricing(&db);
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO proxy_request_logs (
                request_id, provider_id, app_type, model, request_model,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                created_at, status_code, data_source, request_kind)
             VALUES ('SESSION:agent:alpha:provider-alpha:env-alpha-1', 'provider-alpha', 'agent:alpha',
                     ?1, ?1, 100, 50, 0, 0, ?2, 200, 'proxy', 'request')",
            params![AGENT_MODEL, THEN],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();

    let result =
        sync_sources_with_agent_usage(&db, &[], &[GatewayUsageTool::Agent], NOW, &[agent]).unwrap();
    assert_eq!(result.inserted_records, 0, "the proxy row represents the call");
    assert_eq!(result.skipped_records, 1);
    let rows = ledger_rows(&db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "SESSION:agent:alpha:provider-alpha:env-alpha-1");
    assert_eq!(rows[0].2, "proxy");
}

#[test]
fn a_proxy_row_that_arrives_later_reconciles_the_plugin_session_row() {
    let home = tempfile::tempdir().unwrap();
    let agent = agent_manifest(home.path(), "alpha", &usage_plugin_js("alpha", true));
    let mut row = usage_row("alpha-1", "alpha-session", 0, "/work/alpha");
    row["envelopeId"] = json!("env-late-alpha");
    write_usage_rows(home.path(), "alpha", &[row]);

    let db = SqliteDbState::in_memory_for_test().unwrap();
    insert_agent_pricing(&db);
    let first =
        sync_sources_with_agent_usage(&db, &[], &[GatewayUsageTool::Agent], NOW, &[agent.clone()])
            .unwrap();
    assert_eq!(first.inserted_records, 1);

    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO proxy_request_logs (
                request_id, provider_id, app_type, model, request_model,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                created_at, status_code, data_source, request_kind)
             VALUES ('SESSION:agent:alpha:provider-alpha:env-late-alpha', 'provider-alpha', 'agent:alpha',
                     ?1, ?1, 100, 50, 0, 0, ?2, 200, 'proxy', 'request')",
            params![AGENT_MODEL, THEN],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
    .unwrap();

    let second =
        sync_sources_with_agent_usage(&db, &[], &[GatewayUsageTool::Agent], NOW + 10, &[agent])
            .unwrap();
    assert_eq!(second.inserted_records, 0);
    let rows = ledger_rows(&db);
    assert_eq!(rows.len(), 1, "the late proxy row absorbs the session row");
    assert_eq!(rows[0].0, "SESSION:agent:alpha:provider-alpha:env-late-alpha");
    assert_eq!(rows[0].2, "proxy");
}

#[test]
fn a_rebuild_preserves_uninstalled_plugin_history() {
    let _panel = super::rebuild_panel_test_lock();
    let home = tempfile::tempdir().unwrap();
    let alpha = agent_manifest(home.path(), "alpha", &usage_plugin_js("alpha", false));
    let removed = agent_manifest(home.path(), "removed-cli", &usage_plugin_js("removed-cli", false));
    write_usage_rows(
        home.path(),
        "alpha",
        &[usage_row("alpha-1", "alpha-session", 0, "/work/alpha")],
    );
    write_usage_rows(
        home.path(),
        "removed-cli",
        &[usage_row("removed-1", "removed-session", 0, "/work/removed")],
    );

    let db = SqliteDbState::in_memory_for_test().unwrap();
    insert_agent_pricing(&db);
    let initial = sync_sources_with_agent_usage(
        &db,
        &[],
        &[GatewayUsageTool::Agent],
        NOW,
        &[alpha.clone(), removed],
    )
    .unwrap();
    assert_eq!(initial.inserted_records, 2);

    // The removed plugin is no longer discoverable; only alpha is a rebuild
    // target, and only `agent:alpha` belongs to the clear set.
    let rebuilt = rebuild_sources_with_agent_usage(
        &db,
        &[],
        &[GatewayUsageTool::Agent],
        NOW + 60,
        &[alpha],
    )
    .unwrap();
    assert_eq!(rebuilt.inserted_records, 1, "alpha is re-imported");

    let rows = ledger_rows(&db);
    assert_eq!(rows.len(), 2);
    let removed_rows = rows
        .iter()
        .filter(|(_, app_type, _, _)| app_type == "agent:removed-cli")
        .collect::<Vec<_>>();
    assert_eq!(removed_rows.len(), 1, "uninstalled history must survive");
    assert_eq!(removed_rows[0].0, "SESSION:agent:removed-cli:removed-1");
    assert_eq!(removed_rows[0].2, "session");
    assert!(rows
        .iter()
        .any(|(request_id, app_type, _, _)| app_type == "agent:alpha"
            && request_id == "SESSION:agent:alpha:alpha-1"));

    // The ledger entry for the removed plugin must survive too: it is the only
    // record that can still suppress a re-import if the plugin returns.
    let states = load_states(&db).unwrap();
    assert!(states.contains_key("agent:removed-cli:agent_usage"));
}

#[test]
fn a_failing_plugin_aborts_the_rebuild_before_clearing() {
    let _panel = super::rebuild_panel_test_lock();
    let home = tempfile::tempdir().unwrap();
    let alpha = agent_manifest(home.path(), "alpha", &usage_plugin_js("alpha", false));
    write_usage_rows(
        home.path(),
        "alpha",
        &[usage_row("alpha-1", "alpha-session", 0, "/work/alpha")],
    );

    let db = SqliteDbState::in_memory_for_test().unwrap();
    insert_agent_pricing(&db);
    let initial =
        sync_sources_with_agent_usage(&db, &[], &[GatewayUsageTool::Agent], NOW, &[alpha.clone()])
            .unwrap();
    assert_eq!(initial.inserted_records, 1);

    let broken = agent_manifest(
        home.path(),
        "alpha",
        r#"
        export const agent = { id: "alpha", name: "alpha", config: "~/.alpha/config.json" };
        export function collectSessionUsage() { throw new Error("collect boom"); }
        "#,
    );
    let error = rebuild_sources_with_agent_usage(
        &db,
        &[],
        &[GatewayUsageTool::Agent],
        NOW + 60,
        &[broken],
    )
    .unwrap_err();
    assert!(error.contains("could not collect session usage"), "{error}");
    assert_eq!(ledger_rows(&db).len(), 1, "the existing ledger stays intact");
    assert!(!load_states(&db).unwrap().is_empty(), "the ledger state is untouched");
}

// ---- bound SourceReader feeds a `magpie.agent` plugin ----------------------

/// Synthetic worker content. The declared agent root does not exist on disk,
/// so any native file read would produce zero rows.
const AGENT_READER_WORKER_JS: &str = r#"#!/usr/bin/env node
'use strict';
const crypto = require('crypto');
const readline = require('readline');

const FILES = {
  "reader-usage-a.jsonl": '{"recordId":"reader-1","sessionId":"reader-session","model":"agent-test-model","createdAt":__CREATED_A__,"inputTokens":100,"outputTokens":50}',
  "reader-usage-b.jsonl": '{"recordId":"reader-2","sessionId":"reader-session","model":"agent-test-model","createdAt":__CREATED_B__,"inputTokens":100,"outputTokens":50}',
};

function send(frame) { process.stdout.write(JSON.stringify(frame) + "\n"); }

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  let request;
  try { request = JSON.parse(line); } catch (error) { return; }
  const { id, op, params } = request;

  if (op === "initialize") {
    send({ v: 1, id, event: "initialize", protocolVersion: 1, capabilities: ["discover", "read"] });
    return;
  }
  if (op === "discover") {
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
    if (text === undefined) {
      send({ v: 1, id, error: { code: "not_found", message: "mock missing" } });
      return;
    }
    const data = Buffer.from(text, "utf8");
    send({ v: 1, id, event: "read_start", size: data.length, mtimeNanos: 1700000000000000000 });
    send({ v: 1, id, event: "read_chunk", seq: 0, offset: 0, b64: data.toString("base64") });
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

/// Installed `magpie.agent` package whose exported agent declares one
/// directory root plus `sessions.usage`.
fn install_reader_agent_plugin(
    db: &SqliteDbState,
    root: &Path,
    agent_id: &str,
) -> String {
    let plugin_id = format!("agent-plugin-{agent_id}");
    let package = root.join(&plugin_id);
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("package.json"),
        json!({
            "name": plugin_id,
            "version": "1.0.0",
            "magpie": { "agent": "./agent.js" },
        })
        .to_string(),
    )
    .unwrap();
    let definition = json!({
        "id": agent_id,
        "name": agent_id,
        "config": format!("~/.{agent_id}/config.json"),
        "sessions": {
            "readOnly": true,
            "roots": [{
                "id": "logs",
                "kind": "dir",
                "path": format!("~/.{agent_id}/logs"),
                "extensions": ["jsonl"],
            }],
            "usage": { "enabled": true, "parserRevision": 1 },
        },
    });
    fs::write(
        package.join("agent.js"),
        format!(
            r#"
            export const agent = {};

            export function collectSessionUsage() {{
              const out = [];
              for (const file of host.listFiles("logs", "", 100)) {{
                const text = String(host.readFileText("logs", file.relPath, 1048576));
                for (const line of text.split("\n")) {{
                  if (!line.trim()) continue;
                  const row = JSON.parse(line);
                  if (row.recordId) out.push(row);
                }}
              }}
              return out;
            }}
            "#,
            serde_json::to_string(&definition).unwrap()
        ),
    )
    .unwrap();
    crate::plugins::store::upsert_installed_plugin(
        db,
        &crate::plugins::types::InstalledPluginRecord {
            id: plugin_id.clone(),
            spec: plugin_id.clone(),
            package_name: plugin_id.clone(),
            display_name: "Agent Reader Plugin".to_string(),
            version: "1.0.0".to_string(),
            kind: crate::plugins::types::PluginKind::Agent,
            enabled: true,
            source_type: "local".to_string(),
            local_path: package.to_string_lossy().to_string(),
            contributions: crate::plugins::types::PluginContributions {
                has_agent: true,
                ..Default::default()
            },
            ..crate::plugins::types::InstalledPluginRecord::default()
        },
    )
    .unwrap();
    plugin_id
}

fn install_agent_reader_worker_plugin(db: &SqliteDbState, root: &Path) -> String {
    let plugin_id = "mock-agent-reader".to_string();
    let package = root.join(&plugin_id);
    fs::create_dir_all(&package).unwrap();
    // Keep the rows recent so the shared retention pass keeps them, while
    // staying deterministic relative to the test's `settled` watermark.
    let now_ms = chrono::Utc::now().timestamp_millis();
    let worker = AGENT_READER_WORKER_JS
        .replace("__CREATED_A__", &(now_ms - 2_000).to_string())
        .replace("__CREATED_B__", &(now_ms - 1_000).to_string());
    fs::write(package.join("worker.js"), worker).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"mock-agent-reader","version":"1.0.0"}"#,
    )
    .unwrap();
    crate::plugins::store::upsert_installed_plugin(
        db,
        &crate::plugins::types::InstalledPluginRecord {
            id: plugin_id.clone(),
            spec: plugin_id.clone(),
            package_name: plugin_id.clone(),
            display_name: "Mock Agent Reader".to_string(),
            version: "1.0.0".to_string(),
            kind: crate::plugins::types::PluginKind::Reader,
            enabled: true,
            source_type: "local".to_string(),
            local_path: package.to_string_lossy().to_string(),
            readers: vec![crate::plugins::types::PluginReaderManifest {
                id: "transcript".to_string(),
                protocol_version: 1,
                runtime: "node".to_string(),
                entry: "worker.js".to_string(),
                capabilities: vec!["discover".to_string(), "read".to_string()],
                supports: vec![crate::plugins::types::PluginReaderSupport {
                    source_kind: "transcript".to_string(),
                    tools: vec!["agent:*".to_string()],
                }],
            }],
            ..crate::plugins::types::InstalledPluginRecord::default()
        },
    )
    .unwrap();
    plugin_id
}

#[test]
fn bound_reader_feeds_plugin_agent_usage_into_the_ledger() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let manager =
        crate::plugins::PluginManager::new(db.clone(), dir.path().join("appdata"));

    let node = crate::coding::cli_resolver::resolve_local_cli_by_name("node")
        .expect("reader tests require Node.js on PATH");
    let mut settings = crate::plugins::types::PluginSettings::default();
    settings
        .reader_runtimes
        .insert("node".to_string(), node.path.to_string_lossy().to_string());
    crate::plugins::store::save_plugin_settings(&db, &settings).unwrap();

    install_reader_agent_plugin(&db, dir.path(), "reader_agent");
    let reader_plugin_id = install_agent_reader_worker_plugin(&db, dir.path());
    crate::plugins::store::upsert_reader_binding(
        &db,
        &crate::plugins::types::ReaderBindingRecord {
            id: String::new(),
            tool_key: "agent:reader_agent".to_string(),
            source_kind: "transcript".to_string(),
            plugin_id: reader_plugin_id,
            reader_id: "transcript".to_string(),
            enabled: true,
            bound_plugin_version: String::new(),
            updated_at: String::new(),
        },
    )
    .unwrap();
    insert_agent_pricing(&db);

    // Full production discovery: `active_agents` finds the installed
    // `magpie.agent` plugin, and its bound reader supplies the rows.
    let result = sync_sources_core(
        &db,
        &[],
        &[GatewayUsageTool::Agent],
        NOW,
        false,
        Some(&manager),
        None,
    )
    .unwrap();
    assert_eq!(result.failed_files, 0, "{result:?}");
    assert_eq!(result.inserted_records, 2);

    let rows = ledger_rows(&db);
    let agent_rows = rows
        .iter()
        .filter(|(_, app_type, _, _)| app_type == "agent:reader_agent")
        .collect::<Vec<_>>();
    assert_eq!(agent_rows.len(), 2);
    let request_ids = agent_rows
        .iter()
        .map(|(request_id, _, source, _)| {
            assert_eq!(source, "session");
            request_id.clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        request_ids,
        vec![
            "SESSION:agent:reader_agent:reader-1".to_string(),
            "SESSION:agent:reader_agent:reader-2".to_string(),
        ]
    );

    // The per-CLI summary exposes the dynamic app type as its own row.
    let by_cli = usage_stats::usage_summary_by_cli(&db, None, None, true).unwrap();
    let agent_row = by_cli
        .iter()
        .find(|row| row.app_type.as_deref() == Some("agent:reader_agent"))
        .expect("agent reader usage appears in the per-CLI summary");
    assert_eq!(agent_row.cli_key, GatewayUsageTool::Agent);
    assert_eq!(agent_row.summary.total_requests, 2);
    assert_eq!(agent_row.summary.total_tokens, 300);
}
