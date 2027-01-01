//! End-to-end tests for importing session usage through a plugin source reader.

use super::super::state_cache;
use super::super::*;
use super::{count, qoder_cli_assistant, relative_iso_timestamp, run_sync, write_jsonl, NOW};
use crate::coding::cli_resolver::resolve_local_cli_by_name;
use crate::coding::proxy_gateway::usage_stats;
use crate::plugins::store as plugin_store;
use crate::plugins::types::{
    InstalledPluginRecord, PluginKind, PluginReaderManifest, PluginReaderSupport,
};
use crate::plugins::{PluginManager, PluginManagerState};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// A minimal worker for the import integration tests. It speaks protocol v1,
/// walks directory roots, streams raw bytes and records every operation so a
/// test can prove which side read a file.
const READER_WORKER_TEMPLATE: &str = r#"#!/usr/bin/env node
'use strict';
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const readline = require('readline');

const MODE = "__MODE__";
let roots = [];
const opsLog = path.join(__dirname, "worker-ops.log");

function logOp(op, detail) {
  fs.appendFileSync(opsLog, op + ":" + (detail || "") + "\n");
}
function send(frame) { process.stdout.write(JSON.stringify(frame) + "\n"); }
function sendError(id, code, message) { send({ v: 1, id, error: { code, message } }); }

function walk(root, dir, output) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isSymbolicLink()) continue;
    if (entry.isDirectory()) {
      walk(root, full, output);
    } else if (entry.isFile()) {
      const stat = fs.statSync(full);
      output.push({
        relPath: path.relative(root.path, full).split(path.sep).join("/"),
        size: stat.size,
        mtimeNanos: Math.round(stat.mtimeMs * 1e6),
      });
    }
  }
}

function resolveFile(root, relPath) {
  if (root.mode === "file") return root.path;
  return path.join(root.path, relPath.split("/").join(path.sep));
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  let request;
  try { request = JSON.parse(line); } catch (error) { return; }
  const { id, op, params } = request;

  if (op === "initialize") {
    logOp("initialize", "");
    roots = (params && params.roots) || [];
    send({ v: 1, id, event: "initialize", protocolVersion: 1, capabilities: ["discover", "stat", "read"] });
    return;
  }

  if (op === "discover") {
    logOp("discover", params.rootId);
    if (MODE === "discover_denied") { sendError(id, "permission_denied", "mock denied"); return; }
    if (MODE === "deny_root_1" && params.rootId === "root-1") {
      sendError(id, "permission_denied", "mock denied");
      return;
    }
    const root = roots.find((item) => item.rootId === params.rootId);
    if (!root) { sendError(id, "not_found", "unknown root"); return; }
    let entries = [];
    try {
      if (root.mode === "file") {
        const stat = fs.statSync(root.path);
        entries = [{
          relPath: path.basename(root.path),
          size: stat.size,
          mtimeNanos: Math.round(stat.mtimeMs * 1e6),
        }];
      } else {
        walk(root, root.path, entries);
      }
    } catch (error) {
      sendError(id, error.code === "ENOENT" ? "not_found" : "permission_denied", String(error.message));
      return;
    }
    const extensions = (params && params.extensions) || [];
    if (extensions.length) {
      entries = entries.filter((entry) => extensions.includes(path.extname(entry.relPath).slice(1).toLowerCase()));
    }
    send({ v: 1, id, event: "discover", entries, nextCursor: null, complete: true });
    return;
  }

  if (op === "stat") {
    const root = roots.find((item) => item.rootId === params.rootId);
    if (!root) { sendError(id, "not_found", "unknown root"); return; }
    const stat = fs.statSync(resolveFile(root, params.relPath));
    send({ v: 1, id, event: "stat", size: stat.size, mtimeNanos: Math.round(stat.mtimeMs * 1e6) });
    return;
  }

  if (op === "read") {
    logOp("read", params.rootId + ":" + params.relPath);
    const root = roots.find((item) => item.rootId === params.rootId);
    if (!root) { sendError(id, "not_found", "unknown root"); return; }
    const full = resolveFile(root, params.relPath);
    if (MODE === "fail_bad_read" && params.relPath.indexOf("bad") >= 0) {
      const stat = fs.statSync(full);
      send({ v: 1, id, event: "read_start", size: stat.size, mtimeNanos: Math.round(stat.mtimeMs * 1e6) });
      process.exit(0);
    }
    let data;
    try {
      data = fs.readFileSync(full);
    } catch (error) {
      sendError(id, error.code === "ENOENT" ? "not_found" : "permission_denied", String(error.message));
      return;
    }
    const stat = fs.statSync(full);
    send({ v: 1, id, event: "read_start", size: data.length, mtimeNanos: Math.round(stat.mtimeMs * 1e6) });
    if (MODE === "read_truncate") { process.exit(0); }
    let seq = 0;
    for (let offset = 0; offset < data.length; offset += 4096) {
      send({
        v: 1,
        id,
        event: "read_chunk",
        seq,
        offset,
        b64: data.subarray(offset, Math.min(offset + 4096, data.length)).toString("base64"),
      });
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

struct ReaderFixture {
    _root: tempfile::TempDir,
    package_root: PathBuf,
    manager: PluginManagerState,
    plugin_id: String,
}

fn write_reader_package(package_root: &Path, mode: &str) {
    fs::create_dir_all(package_root).unwrap();
    fs::write(
        package_root.join("worker.js"),
        READER_WORKER_TEMPLATE.replace("__MODE__", mode),
    )
    .unwrap();
    fs::write(
        package_root.join("package.json"),
        r#"{"name":"session-import-reader","version":"1.0.0"}"#,
    )
    .unwrap();
}

fn configure_node_reader_runtime(db: &SqliteDbState) {
    let node = resolve_local_cli_by_name("node").expect("Node.js is required for reader tests");
    let mut settings = plugin_store::get_plugin_settings(db).unwrap();
    settings
        .reader_runtimes
        .insert("node".to_string(), node.path.to_string_lossy().to_string());
    plugin_store::save_plugin_settings(db, &settings).unwrap();
}

fn install_reader_plugin(
    db: &SqliteDbState,
    package_root: &Path,
    plugin_id: &str,
    reader_id: &str,
    supports: Vec<PluginReaderSupport>,
    sort_order: Option<i64>,
) {
    plugin_store::upsert_installed_plugin(
        db,
        &InstalledPluginRecord {
            id: plugin_id.to_string(),
            spec: plugin_id.to_string(),
            package_name: plugin_id.to_string(),
            display_name: plugin_id.to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            local_path: package_root.to_string_lossy().to_string(),
            readers: vec![PluginReaderManifest {
                id: reader_id.to_string(),
                protocol_version: 1,
                runtime: "node".to_string(),
                entry: "worker.js".to_string(),
                capabilities: vec![
                    "discover".to_string(),
                    "stat".to_string(),
                    "read".to_string(),
                ],
                supports,
            }],
            sort_order,
            ..InstalledPluginRecord::default()
        },
    )
    .unwrap();
}

/// Install a real (Node-backed) reader plugin into `db` and start a manager.
fn reader_fixture(db: &SqliteDbState, mode: &str) -> ReaderFixture {
    reader_fixture_with_supports(
        db,
        mode,
        vec![PluginReaderSupport {
            source_kind: "transcript".to_string(),
            tools: vec!["qodercli".to_string()],
        }],
    )
}

fn reader_fixture_with_supports(
    db: &SqliteDbState,
    mode: &str,
    supports: Vec<PluginReaderSupport>,
) -> ReaderFixture {
    let root = tempfile::tempdir().unwrap();
    let package_root = root.path().join("package");
    write_reader_package(&package_root, mode);
    configure_node_reader_runtime(db);
    let plugin_id = "session-import-reader".to_string();
    install_reader_plugin(
        db,
        &package_root,
        &plugin_id,
        "transcript",
        supports,
        None,
    );
    let manager = PluginManager::new(db.clone(), root.path().join("appdata"));
    ReaderFixture {
        _root: root,
        package_root,
        manager,
        plugin_id,
    }
}

fn plugin_sync(
    db: &SqliteDbState,
    root: &Path,
    now: i64,
    fixture: &ReaderFixture,
) -> GatewaySessionUsageImportResult {
    sync_sources_with_plugins(
        db,
        &[(GatewayUsageTool::QoderCli, root.to_path_buf())],
        now,
        false,
        Some(&fixture.manager),
    )
    .unwrap()
}

fn worker_ops_at(package_root: &Path) -> Vec<String> {
    fs::read_to_string(package_root.join("worker-ops.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn worker_ops(fixture: &ReaderFixture) -> Vec<String> {
    worker_ops_at(&fixture.package_root)
}

fn clear_worker_ops(package_root: &Path) {
    let _ = fs::remove_file(package_root.join("worker-ops.log"));
}

fn count_op(ops: &[String], exact: &str) -> usize {
    ops.iter().filter(|line| line.as_str() == exact).count()
}

fn count_op_prefix(ops: &[String], prefix: &str) -> usize {
    ops.iter().filter(|line| line.starts_with(prefix)).count()
}

/// One Qoder config dir: `projects/<name>` plus the model-label catalog.
fn write_qoder_reader_fixture(config: &Path, name: &str, requests: &[&str]) {
    let project = config.join("projects").join("demo");
    fs::create_dir_all(&project).unwrap();
    let auth = config.join(".auth");
    fs::create_dir_all(&auth).unwrap();
    fs::write(
        auth.join("dynamic-texts.json"),
        json!({
            "schemaVersion": 3,
            "locales": {
                "en": { "modelSelector.item.qfmodel": "Qwen3.8-Flash" }
            }
        })
        .to_string(),
    )
    .unwrap();
    let mut rows: Vec<Value> = Vec::new();
    let count = requests.len() as i64;
    for (index, request) in requests.iter().enumerate() {
        rows.push(qoder_cli_assistant(
            request,
            "qfmodel",
            0.25,
            &relative_iso_timestamp((count - index as i64) * 10),
        ));
    }
    write_jsonl(&project.join(name), &rows);
}

fn ledger_is_empty(db: &SqliteDbState) -> bool {
    load_states(db).unwrap().is_empty()
}

fn qoder_reader_supports() -> Vec<PluginReaderSupport> {
    vec![
        PluginReaderSupport {
            source_kind: "transcript".to_string(),
            tools: vec!["qodercli".to_string()],
        },
        PluginReaderSupport {
            source_kind: "dynamic_model_labels".to_string(),
            tools: vec!["qodercli".to_string()],
        },
    ]
}

#[test]
fn an_enabled_reader_imports_every_file_and_shares_the_label_worker() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "one.jsonl", &["req-a"]);
    // The second file needs its own provider response identity.
    write_jsonl(
        &config.path().join("projects/demo/two.jsonl"),
        &[qoder_cli_assistant(
            "req-b",
            "qfmodel",
            0.5,
            &relative_iso_timestamp(20),
        )],
    );

    let fixture = reader_fixture_with_supports(&db, "normal", qoder_reader_supports());
    let result = plugin_sync(&db, &config.path().join("projects"), NOW, &fixture);

    assert_eq!(result.failed_files, 0);
    assert_eq!(result.inserted_records, 2);
    assert_eq!(count(&db), 2);
    let models = usage_stats::model_stats(&db, None, None, None, true).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model, "Qwen3.8-Flash");

    let ops = worker_ops(&fixture);
    // The transcript session also carries the label catalog, so the whole job
    // (import + pricing) runs on one worker.
    assert_eq!(
        ops.iter()
            .filter(|line| line.as_str() == "initialize:")
            .count(),
        1,
        "{ops:?}"
    );
    // Import read both files through the reader; pricing reopened both through
    // the same reader.
    assert_eq!(
        ops.iter()
            .filter(|line| line.as_str() == "read:root-0:demo/one.jsonl")
            .count(),
        2,
        "{ops:?}"
    );
    assert_eq!(
        ops.iter()
            .filter(|line| line.as_str() == "read:root-0:demo/two.jsonl")
            .count(),
        2,
        "{ops:?}"
    );
    // The label catalog was read exactly once for the whole job.
    assert_eq!(
        ops.iter()
            .filter(|line| line.as_str() == "read:dynamic_model_labels:dynamic-texts.json")
            .count(),
        1,
        "{ops:?}"
    );
}

#[test]
fn native_and_plugin_reader_imports_agree_on_identity_and_models() {
    // Native first, then the same tree through an enabled plugin reader.
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let projects = config.path().join("projects");

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let native = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(native.inserted_records, 1);
    let mut native_ledger_ids = load_states(&db)
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    native_ledger_ids.sort();
    let fixture = reader_fixture_with_supports(&db, "normal", qoder_reader_supports());
    let plugin = plugin_sync(&db, &projects, NOW + 60, &fixture);
    // Same `source_identity` and the same model resolution: nothing is billed
    // a second time.
    assert_eq!(plugin.inserted_records, 0);
    assert_eq!(count(&db), 1);
    let mut plugin_ledger_ids = load_states(&db)
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    plugin_ledger_ids.sort();
    assert_eq!(
        native_ledger_ids, plugin_ledger_ids,
        "the plugin reader must derive byte-identical source identities"
    );
    let models = usage_stats::model_stats(&db, None, None, None, true).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model, "Qwen3.8-Flash");

    // The reverse order on a fresh database.
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let fixture = reader_fixture_with_supports(&db, "normal", qoder_reader_supports());
    let plugin = plugin_sync(&db, &projects, NOW, &fixture);
    assert_eq!(plugin.inserted_records, 1);
    // Turning the plugin switch off restores the native importer, which must
    // find the plugin-imported ledger row instead of importing a duplicate.
    plugin_store::set_plugin_enabled(&db, &fixture.plugin_id, false).unwrap();
    let native = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(native.inserted_records, 0);
    assert_eq!(count(&db), 1);
}

#[test]
fn wildcard_supports_never_auto_route_a_cli() {
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let projects = config.path().join("projects");

    for wildcard in ["*", "agent:*"] {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let fixture = reader_fixture_with_supports(
            &db,
            "normal",
            vec![PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: vec![wildcard.to_string()],
            }],
        );
        let result = plugin_sync(&db, &projects, NOW, &fixture);
        // The native parser handled the file: the generic reader was never
        // opened, so no worker operation was logged.
        assert_eq!(result.failed_files, 0, "{wildcard}: {result:?}");
        assert_eq!(result.inserted_records, 1, "{wildcard}");
        assert_eq!(count(&db), 1, "{wildcard}");
        assert!(worker_ops(&fixture).is_empty(), "{wildcard}: the reader must stay unused");

        // An empty `tools` list is just as generic as a wildcard.
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let fixture = reader_fixture_with_supports(
            &db,
            "normal",
            vec![PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: Vec::new(),
            }],
        );
        let result = plugin_sync(&db, &projects, NOW, &fixture);
        assert_eq!(result.inserted_records, 1);
        assert!(worker_ops(&fixture).is_empty());
    }
}

#[test]
fn a_broken_active_reader_fails_the_tool_without_native_fallback() {
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let projects = config.path().join("projects");

    // An enabled plugin whose worker entry cannot be resolved still owns the
    // target: the host must fail the tool instead of reading the transcript.
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let fixture = reader_fixture(&db, "normal");
    fs::remove_file(fixture.package_root.join("worker.js")).unwrap();
    let result = plugin_sync(&db, &projects, NOW, &fixture);
    assert_eq!(result.inserted_records, 0);
    assert_eq!(result.failed_files, 1);
    assert_eq!(count(&db), 0);
    assert!(
        ledger_is_empty(&db),
        "a failed open must not advance the ledger"
    );

    // A worker that opens but refuses to discover is equally fatal: the host
    // must not read the transcript itself.
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let fixture = reader_fixture(&db, "discover_denied");
    let result = plugin_sync(&db, &projects, NOW, &fixture);
    assert_eq!(result.inserted_records, 0);
    assert_eq!(result.failed_files, 1);
    assert_eq!(count(&db), 0);
    assert!(ledger_is_empty(&db));
    assert!(worker_ops(&fixture)
        .iter()
        .any(|line| line == "discover:root-0"));
}

#[test]
fn a_truncated_reader_stream_fails_without_advancing_the_ledger() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let fixture = reader_fixture(&db, "read_truncate");

    let result = plugin_sync(&db, &config.path().join("projects"), NOW, &fixture);
    assert_eq!(result.inserted_records, 0);
    assert!(result.failed_files >= 1);
    assert_eq!(count(&db), 0);
    assert!(
        ledger_is_empty(&db),
        "a truncated stream must not advance the ledger"
    );
}

#[test]
fn a_broken_reader_file_is_skipped_and_the_next_file_rebuilds_the_worker() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-base"]);
    let project = config.path().join("projects/demo");
    fs::remove_file(project.join("session.jsonl")).unwrap();
    write_jsonl(
        &project.join("a-bad.jsonl"),
        &[qoder_cli_assistant(
            "req-bad",
            "qfmodel",
            0.25,
            &relative_iso_timestamp(30),
        )],
    );
    write_jsonl(
        &project.join("b-good.jsonl"),
        &[qoder_cli_assistant(
            "req-good",
            "qfmodel",
            0.5,
            &relative_iso_timestamp(20),
        )],
    );

    let fixture = reader_fixture(&db, "fail_bad_read");
    let result = plugin_sync(&db, &config.path().join("projects"), NOW, &fixture);

    assert_eq!(result.failed_files, 1, "{result:?}");
    assert_eq!(result.inserted_records, 1, "{result:?}");
    assert_eq!(count(&db), 1);
    let ops = worker_ops(&fixture);
    // The broken file kills its sidecar; the next file is served by a rebuilt
    // worker instead of falling back to a native disk read.
    assert_eq!(
        ops.iter()
            .filter(|line| line.as_str() == "initialize:")
            .count(),
        2,
        "{ops:?}"
    );
    assert!(
        ops.iter()
            .any(|line| line == "read:root-0:demo/b-good.jsonl"),
        "{ops:?}"
    );
}

#[test]
fn a_missing_reader_root_is_an_empty_source_and_other_roots_still_import() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let projects = config.path().join("projects");
    let missing = config.path().join("missing-projects");
    let sources = vec![
        (GatewayUsageTool::QoderCli, projects),
        (GatewayUsageTool::QoderCli, missing),
    ];
    let fixture = reader_fixture(&db, "normal");

    let result =
        sync_sources_with_plugins(&db, &sources, NOW, false, Some(&fixture.manager)).unwrap();
    assert_eq!(result.failed_files, 0, "{result:?}");
    assert_eq!(result.inserted_records, 1, "{result:?}");
    assert_eq!(count(&db), 1);
    let ops = worker_ops(&fixture);
    assert!(ops.iter().any(|line| line == "discover:root-0"), "{ops:?}");
    assert!(ops.iter().any(|line| line == "discover:root-1"), "{ops:?}");
    assert!(
        ops.iter()
            .any(|line| line == "read:root-0:demo/session.jsonl"),
        "{ops:?}"
    );

    // The rebuild pre-scan and its cost pass share the same per-root rule.
    let rebuilt = rebuild_sources_with_plugins(
        &db,
        &sources,
        &[GatewayUsageTool::QoderCli],
        NOW + 60,
        Some(&fixture.manager),
    )
    .unwrap();
    assert_eq!(rebuilt.failed_files, 0, "{rebuilt:?}");
    assert_eq!(rebuilt.inserted_records, 1, "{rebuilt:?}");
    assert_eq!(count(&db), 1);
}

#[test]
fn a_permission_denied_reader_root_still_fails_the_tool() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let projects = config.path().join("projects");
    let other = config.path().join("projects-2");
    fs::create_dir_all(&other).unwrap();
    let sources = vec![
        (GatewayUsageTool::QoderCli, projects),
        (GatewayUsageTool::QoderCli, other),
    ];
    let fixture = reader_fixture(&db, "deny_root_1");

    let result =
        sync_sources_with_plugins(&db, &sources, NOW, false, Some(&fixture.manager)).unwrap();
    assert_eq!(result.failed_files, 1, "{result:?}");
    assert_eq!(result.inserted_records, 0, "{result:?}");
    assert_eq!(count(&db), 0);
    assert!(
        ledger_is_empty(&db),
        "a denied root must not let the tool import a partial result"
    );
    let ops = worker_ops(&fixture);
    assert!(ops.iter().any(|line| line == "discover:root-0"), "{ops:?}");
    assert!(ops.iter().any(|line| line == "discover:root-1"), "{ops:?}");
}

#[test]
fn the_plugin_reader_ledger_tracks_open_time_metadata_and_picks_up_appends() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let projects = config.path().join("projects");
    let fixture = reader_fixture(&db, "normal");

    let first = plugin_sync(&db, &projects, NOW, &fixture);
    assert_eq!(first.failed_files, 0);
    assert_eq!(first.inserted_records, 1);

    let expected_size = fs::metadata(projects.join("demo").join("session.jsonl"))
        .unwrap()
        .len();
    let ledger = load_states(&db).unwrap();
    let state = ledger
        .iter()
        .find(|(id, _)| id.starts_with("qodercli:"))
        .map(|(_, state)| state)
        .expect("one file ledger");
    assert_eq!(state.size, expected_size);
    assert!(state.modified_nanos > 0);

    // The transcript keeps growing after the read: the next sync must see the
    // larger size and import only the appended response.
    let mut append = fs::OpenOptions::new()
        .append(true)
        .open(projects.join("demo").join("session.jsonl"))
        .unwrap();
    writeln!(
        append,
        "{}",
        qoder_cli_assistant("req-2", "qfmodel", 0.4, &relative_iso_timestamp(5))
    )
    .unwrap();
    drop(append);

    let second = plugin_sync(&db, &projects, NOW + 60, &fixture);
    assert_eq!(second.failed_files, 0);
    assert_eq!(second.inserted_records, 1);
    assert_eq!(count(&db), 2);
    let ledger = load_states(&db).unwrap();
    let state = ledger
        .iter()
        .find(|(id, _)| id.starts_with("qodercli:"))
        .map(|(_, state)| state)
        .expect("one file ledger");
    assert!(state.size > expected_size);
}

#[test]
fn a_rebuild_with_a_failing_active_reader_keeps_the_imported_usage() {
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let projects = config.path().join("projects");

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let native = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(native.inserted_records, 1);
    assert_eq!(count(&db), 1);

    // The pre-scan opens the active reader before the backup/clear. A denied
    // discovery must abort there; otherwise the following sync would skip the
    // tool after its ledger rows were already deleted.
    let fixture = reader_fixture(&db, "discover_denied");
    let error = rebuild_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        &[GatewayUsageTool::QoderCli],
        NOW + 60,
        Some(&fixture.manager),
    )
    .unwrap_err();

    assert!(error.contains("could not discover"), "{error}");
    assert_eq!(
        count(&db),
        1,
        "a failed reader pre-scan must not clear the imported usage"
    );
    assert!(
        worker_ops(&fixture)
            .iter()
            .any(|line| line == "discover:root-0"),
        "the rebuild must scan through the active reader"
    );
}

#[test]
fn a_rebuild_with_a_healthy_active_reader_reimports_the_usage() {
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-1"]);
    let projects = config.path().join("projects");

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let native = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(native.inserted_records, 1);
    assert_eq!(count(&db), 1);

    let fixture = reader_fixture(&db, "normal");
    let rebuilt = rebuild_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        &[GatewayUsageTool::QoderCli],
        NOW + 60,
        Some(&fixture.manager),
    )
    .unwrap();

    assert_eq!(rebuilt.failed_files, 0);
    assert_eq!(rebuilt.inserted_records, 1);
    assert_eq!(count(&db), 1, "the rebuild replaces instead of duplicating");
    assert!(worker_ops(&fixture)
        .iter()
        .any(|line| line == "read:root-0:demo/session.jsonl"));
}

#[test]
fn idle_reader_sync_discovers_once_and_skips_reads() {
    let _hold = state_cache::test_hold_cache_invalidations();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-a"]);
    let projects = config.path().join("projects");
    let fixture = reader_fixture_with_supports(&db, "normal", qoder_reader_supports());

    let first = plugin_sync(&db, &projects, NOW, &fixture);
    assert_eq!(first.failed_files, 0, "{first:?}");
    assert_eq!(first.inserted_records, 1);
    assert_eq!(count(&db), 1);

    clear_worker_ops(&fixture.package_root);
    let idle = plugin_sync(&db, &projects, NOW, &fixture);
    assert_eq!(idle.failed_files, 0, "{idle:?}");
    assert_eq!(idle.inserted_records, 0);
    assert_eq!(idle.updated_records, 0);
    assert_eq!(idle.parsed_records, 0);

    let ops = worker_ops(&fixture);
    assert_eq!(count_op(&ops, "initialize:"), 1, "{ops:?}");
    assert_eq!(
        count_op(&ops, "discover:root-0"),
        1,
        "the main loop must be the only discover caller: {ops:?}"
    );
    assert_eq!(
        count_op_prefix(&ops, "read:root-0:"),
        0,
        "an unchanged transcript must not be read again: {ops:?}"
    );
    assert_eq!(
        count_op(&ops, "read:dynamic_model_labels:dynamic-texts.json"),
        0,
        "idle cost reconciliation must not read the label catalog: {ops:?}"
    );
}

#[test]
fn independent_labels_worker_starts_only_when_a_transcript_changes() {
    let _hold = state_cache::test_hold_cache_invalidations();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-a"]);
    let projects = config.path().join("projects");

    let fixture_root = tempfile::tempdir().unwrap();
    configure_node_reader_runtime(&db);
    let transcript_package = fixture_root.path().join("transcript-package");
    write_reader_package(&transcript_package, "normal");
    install_reader_plugin(
        &db,
        &transcript_package,
        "transcript-reader",
        "transcript",
        vec![PluginReaderSupport {
            source_kind: "transcript".to_string(),
            tools: vec!["qodercli".to_string()],
        }],
        None,
    );
    let labels_package = fixture_root.path().join("labels-package");
    write_reader_package(&labels_package, "normal");
    install_reader_plugin(
        &db,
        &labels_package,
        "labels-reader",
        "labels",
        vec![PluginReaderSupport {
            source_kind: "dynamic_model_labels".to_string(),
            tools: vec!["qodercli".to_string()],
        }],
        None,
    );
    let manager = PluginManager::new(db.clone(), fixture_root.path().join("appdata"));

    let first = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(first.failed_files, 0, "{first:?}");
    assert_eq!(first.inserted_records, 1);
    let models = usage_stats::model_stats(&db, None, None, None, true).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model, "Qwen3.8-Flash");
    let labels_ops = worker_ops_at(&labels_package);
    assert_eq!(count_op(&labels_ops, "initialize:"), 1, "{labels_ops:?}");
    assert_eq!(
        count_op(&labels_ops, "read:dynamic_model_labels:dynamic-texts.json"),
        1,
        "{labels_ops:?}"
    );
    let transcript_ops = worker_ops_at(&transcript_package);
    assert!(
        count_op_prefix(&transcript_ops, "read:root-0:") >= 1,
        "{transcript_ops:?}"
    );

    clear_worker_ops(&labels_package);
    clear_worker_ops(&transcript_package);
    let idle = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(idle.failed_files, 0, "{idle:?}");
    assert_eq!(idle.inserted_records, 0);
    assert_eq!(idle.updated_records, 0);
    let labels_ops = worker_ops_at(&labels_package);
    assert!(
        labels_ops.is_empty(),
        "idle sync must not start the labels worker: {labels_ops:?}"
    );
    let transcript_ops = worker_ops_at(&transcript_package);
    assert_eq!(
        count_op(&transcript_ops, "initialize:"),
        1,
        "{transcript_ops:?}"
    );
    assert_eq!(
        count_op(&transcript_ops, "discover:root-0"),
        1,
        "{transcript_ops:?}"
    );
    assert_eq!(
        count_op_prefix(&transcript_ops, "read:root-0:"),
        0,
        "{transcript_ops:?}"
    );

    // Appending a response makes the transcript stale: the labels catalog is
    // loaded on demand through its own worker and resolves the new model.
    let mut append = fs::OpenOptions::new()
        .append(true)
        .open(projects.join("demo/session.jsonl"))
        .unwrap();
    writeln!(
        append,
        "{}",
        qoder_cli_assistant("req-b", "qfmodel", 0.5, &relative_iso_timestamp(5))
    )
    .unwrap();
    drop(append);
    let appended = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects)],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(appended.failed_files, 0, "{appended:?}");
    assert_eq!(appended.inserted_records, 1);
    assert_eq!(count(&db), 2);
    let models = usage_stats::model_stats(&db, None, None, None, true).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model, "Qwen3.8-Flash");
    let labels_ops = worker_ops_at(&labels_package);
    assert_eq!(count_op(&labels_ops, "initialize:"), 1, "{labels_ops:?}");
    assert_eq!(
        count_op(&labels_ops, "read:dynamic_model_labels:dynamic-texts.json"),
        1,
        "{labels_ops:?}"
    );
}

#[test]
fn reader_binding_switches_invalidate_the_cost_reconciliation_gate() {
    let _hold = state_cache::test_hold_cache_invalidations();
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    write_qoder_reader_fixture(config.path(), "session.jsonl", &["req-a"]);
    let projects = config.path().join("projects");

    state_cache::test_reset_cache_metrics(&db);
    let native = run_sync(&db, GatewayUsageTool::QoderCli, &projects);
    assert_eq!(native.failed_files, 0, "{native:?}");
    assert_eq!(native.inserted_records, 1);
    assert_eq!(count(&db), 1);

    let fixture_root = tempfile::tempdir().unwrap();
    configure_node_reader_runtime(&db);
    let package_a = fixture_root.path().join("reader-a-package");
    write_reader_package(&package_a, "normal");
    install_reader_plugin(
        &db,
        &package_a,
        "reader-a",
        "transcript",
        qoder_reader_supports(),
        None,
    );
    let package_b = fixture_root.path().join("reader-b-package");
    write_reader_package(&package_b, "normal");
    let manager = PluginManager::new(db.clone(), fixture_root.path().join("appdata"));

    // Enabling a reader changes the cost gate binding from native (None) to
    // plugin A, so the gate must miss and reload the tool's ledger states.
    state_cache::test_reset_cache_metrics(&db);
    let enabled = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(enabled.failed_files, 0, "{enabled:?}");
    assert_eq!(enabled.inserted_records, 0);
    assert_eq!(enabled.updated_records, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(
        metrics.load_prefix_calls, 1,
        "enabling a reader must bypass the cost gate"
    );
    assert!(worker_ops_at(&package_a)
        .iter()
        .any(|line| line == "discover:root-0"));

    clear_worker_ops(&package_a);
    clear_worker_ops(&package_b);
    state_cache::test_reset_cache_metrics(&db);
    let warm = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(warm.failed_files, 0, "{warm:?}");
    assert_eq!(warm.inserted_records, 0);
    assert_eq!(warm.updated_records, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(
        metrics.load_prefix_calls, 0,
        "an unchanged reader binding must hit the gate"
    );
    let ops_a = worker_ops_at(&package_a);
    assert_eq!(count_op(&ops_a, "initialize:"), 1, "{ops_a:?}");
    assert_eq!(count_op(&ops_a, "discover:root-0"), 1, "{ops_a:?}");
    assert_eq!(count_op_prefix(&ops_a, "read:root-0:"), 0, "{ops_a:?}");

    // Installing a higher-priority reader switches the active binding A -> B.
    install_reader_plugin(
        &db,
        &package_b,
        "reader-b",
        "transcript",
        qoder_reader_supports(),
        Some(-1),
    );
    clear_worker_ops(&package_a);
    clear_worker_ops(&package_b);
    state_cache::test_reset_cache_metrics(&db);
    let switched = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(switched.failed_files, 0, "{switched:?}");
    assert_eq!(switched.inserted_records, 0);
    assert_eq!(switched.updated_records, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(
        metrics.load_prefix_calls, 1,
        "switching the active reader must bypass the cost gate"
    );
    assert!(worker_ops_at(&package_b)
        .iter()
        .any(|line| line == "discover:root-0"));
    assert!(
        worker_ops_at(&package_a).is_empty(),
        "the replaced reader must not be opened"
    );

    // Disabling B falls back to A, another binding change.
    plugin_store::set_plugin_enabled(&db, "reader-b", false).unwrap();
    clear_worker_ops(&package_a);
    clear_worker_ops(&package_b);
    state_cache::test_reset_cache_metrics(&db);
    let fallback = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(fallback.failed_files, 0, "{fallback:?}");
    assert_eq!(fallback.inserted_records, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(
        metrics.load_prefix_calls, 1,
        "disabling a reader must bypass the cost gate"
    );
    assert!(worker_ops_at(&package_a)
        .iter()
        .any(|line| line == "discover:root-0"));
    assert!(
        worker_ops_at(&package_b).is_empty(),
        "a disabled reader must not be opened"
    );

    // Disabling A returns to the native importer.
    plugin_store::set_plugin_enabled(&db, "reader-a", false).unwrap();
    clear_worker_ops(&package_a);
    clear_worker_ops(&package_b);
    state_cache::test_reset_cache_metrics(&db);
    let back_to_native = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects.clone())],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(back_to_native.failed_files, 0, "{back_to_native:?}");
    assert_eq!(back_to_native.inserted_records, 0);
    let metrics = state_cache::test_cache_metrics(&db);
    assert_eq!(metrics.build_index_calls, 0);
    assert_eq!(
        metrics.load_prefix_calls, 1,
        "returning to native must bypass the cost gate"
    );
    assert!(worker_ops_at(&package_a).is_empty());
    assert!(worker_ops_at(&package_b).is_empty());

    state_cache::test_reset_cache_metrics(&db);
    let native_idle = sync_sources_with_plugins(
        &db,
        &[(GatewayUsageTool::QoderCli, projects)],
        NOW,
        false,
        Some(&manager),
    )
    .unwrap();
    assert_eq!(native_idle.failed_files, 0, "{native_idle:?}");
    assert_eq!(native_idle.inserted_records, 0);
    assert_eq!(
        state_cache::test_cache_metrics(&db).load_prefix_calls,
        0,
        "an unchanged native binding must hit the gate again"
    );
}

#[test]
fn a_reader_read_failure_records_failed_files_without_host_disk_fallback() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let config = tempfile::tempdir().unwrap();
    let project = config.path().join("projects/demo");
    fs::create_dir_all(&project).unwrap();
    write_jsonl(
        &project.join("bad.jsonl"),
        &[qoder_cli_assistant(
            "req-bad",
            "qfmodel",
            0.25,
            &relative_iso_timestamp(20),
        )],
    );
    let fixture = reader_fixture(&db, "fail_bad_read");

    let result = plugin_sync(&db, &config.path().join("projects"), NOW, &fixture);
    assert_eq!(result.failed_files, 1, "{result:?}");
    assert_eq!(result.inserted_records, 0);
    assert_eq!(count(&db), 0);
    assert!(
        ledger_is_empty(&db),
        "a failed reader read must not advance the ledger"
    );
    let ops = worker_ops(&fixture);
    assert!(
        ops.iter().any(|line| line == "read:root-0:demo/bad.jsonl"),
        "the host must attempt the reader instead of parsing the file: {ops:?}"
    );
}
