//! Tests for the reader backend, protocol and worker engine.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::coding::cli_resolver::resolve_local_cli_by_name;
use crate::db::SqliteDbState;
use crate::plugins::bun_runtime::BunRuntime;
use crate::plugins::paths::PluginPaths;
use crate::plugins::store;
use crate::plugins::types::{
    normalize_reader_idle_timeout_secs, normalize_reader_job_timeout_secs,
    normalize_reader_max_file_size_mb, InstalledPluginRecord, PluginKind, PluginReaderManifest,
    PluginReaderSupport, PluginSettings, ReaderProbeInput,
};

use super::native::NativeSourceReader;
use super::protocol::{decode_response, encode_request, validate_rel_path};
use super::worker::{ReaderLimits, ReaderLogSink, ReaderTimeouts, MAX_SESSION_RECONNECTS};
use super::{
    ReaderError, ReaderManager, ReaderRootMode, ReaderRootSpec, SourceReaderSession,
    DEFAULT_MAX_FILE_BYTES, MAX_CHUNK_BYTES, MAX_WIRE_LINE_BYTES, PROTOCOL_VERSION,
    UNLIMITED_WIRE_MAX_FILE_BYTES,
};

/// Serializes tests that rewrite `QODER_CONFIG_DIR` for `resolve_reader_roots`.
static PROBE_ENV_LOCK: Mutex<()> = Mutex::new(());

// ---- protocol ---------------------------------------------------------------

#[test]
fn relative_paths_are_checked_before_any_io() {
    assert_eq!(validate_rel_path("a/b/c.jsonl").unwrap(), "a/b/c.jsonl");
    assert_eq!(
        validate_rel_path("projects/session-1.jsonl").unwrap(),
        "projects/session-1.jsonl"
    );

    for bad in [
        "",
        "/etc/passwd",
        "C:/Windows/win.ini",
        "C:relative",
        "a\\b",
        "a/../b",
        "a/./b",
        "a//b",
        "a/",
        "a\0b",
        "a\u{1}b",
    ] {
        assert!(
            validate_rel_path(bad).is_err(),
            "'{bad}' must be rejected"
        );
    }
    let long = "a".repeat(1025);
    assert!(validate_rel_path(&long).is_err());
}

#[test]
fn protocol_requests_and_error_frames_roundtrip() {
    let line = encode_request(7, "discover", serde_json::json!({ "rootId": "sessions" }));
    assert!(line.ends_with('\n'));
    let value: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(value["v"], PROTOCOL_VERSION);
    assert_eq!(value["id"], 7);
    assert_eq!(value["op"], "discover");
    assert_eq!(value["params"]["rootId"], "sessions");

    let response = decode_response(
        r#"{"v":1,"id":7,"event":"discover","entries":[],"nextCursor":null,"complete":true}"#,
    )
    .unwrap();
    assert_eq!(response.id, 7);
    assert_eq!(response.event.as_deref(), Some("discover"));
    response.require_event("discover").unwrap();

    let error = decode_response(
        r#"{"v":1,"id":8,"error":{"code":"permission_denied","message":"denied"}}"#,
    )
    .unwrap();
    assert_eq!(error.id, 8);
    assert!(error.event.is_none());
    assert_eq!(error.error.as_ref().unwrap().code(), "permission_denied");

    let error = decode_response(
        r#"{"v":1,"id":9,"error":{"code":"mystery","message":"???"}}"#,
    )
    .unwrap();
    assert_eq!(error.error.unwrap().code(), "protocol_error");

    assert!(decode_response(r#"{"v":2,"id":1,"event":"initialize"}"#).is_err());
    assert!(decode_response("not json").is_err());
    assert!(decode_response(&format!(
        r#"{{"v":1,"id":1,"event":"{}"}}"#,
        "x".repeat(MAX_WIRE_LINE_BYTES)
    ))
    .is_err());
    assert_eq!(MAX_CHUNK_BYTES, 64 * 1024);
    assert_eq!(DEFAULT_MAX_FILE_BYTES, 256 * 1024 * 1024);
    // v1 workers compare `size > params.maxBytes` in JS: the sentinel must
    // stay exactly `Number.MAX_SAFE_INTEGER`.
    assert_eq!(UNLIMITED_WIRE_MAX_FILE_BYTES, 9_007_199_254_740_991);
}

// ---- native reader ----------------------------------------------------------

fn write_file(root: &Path, rel_path: &str, contents: &str) -> PathBuf {
    let path = root.join(rel_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, contents).unwrap();
    path
}

fn dir_root(root_id: &str, path: &Path) -> ReaderRootSpec {
    ReaderRootSpec {
        root_id: root_id.to_string(),
        path: path.to_path_buf(),
        mode: ReaderRootMode::Dir,
    }
}

#[test]
fn native_reader_discovers_filters_and_reads_files() {
    let root = tempfile::tempdir().unwrap();
    write_file(root.path(), "a/one.jsonl", "first");
    write_file(root.path(), "a/two.jsonl", "second");
    write_file(root.path(), "b/deep/three.jsonl", "third");
    write_file(root.path(), "ignored.txt", "nope");

    let mut reader =
        NativeSourceReader::new(vec![dir_root("sessions", root.path())]).unwrap();
    let mut files = reader.discover("sessions", &["jsonl"]).unwrap();
    files.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
    assert_eq!(
        files
            .iter()
            .map(|file| file.rel_path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/one.jsonl", "a/two.jsonl", "b/deep/three.jsonl"]
    );
    assert!(files
        .iter()
        .all(|file| file.logical_path.is_absolute() || !root.path().is_absolute()));

    let meta = reader.stat("sessions", "a/one.jsonl").unwrap();
    assert_eq!(meta.size, 5);

    let mut stream = reader.open_read("sessions", "a/one.jsonl").unwrap();
    let mut contents = String::new();
    stream.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "first");

    // Unsafe relative paths are refused before touching the file system.
    assert_eq!(
        reader.stat("sessions", "../escape").unwrap_err().code(),
        "invalid_path"
    );
}

#[test]
fn native_reader_returns_empty_for_a_missing_root_and_rejects_files() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("gone");
    let mut reader = NativeSourceReader::new(vec![dir_root("sessions", &missing)]).unwrap();
    assert!(reader.discover("sessions", &[]).unwrap().is_empty());

    let file = write_file(root.path(), "single.jsonl", "data");
    let mut file_reader = NativeSourceReader::new(vec![ReaderRootSpec {
        root_id: "one".to_string(),
        path: file.clone(),
        mode: ReaderRootMode::File,
    }])
    .unwrap();
    let discovered = file_reader.discover("one", &[]).unwrap();
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].rel_path, "single.jsonl");
    assert_eq!(file_reader.stat("one", "").unwrap().size, 4);
    assert_eq!(file_reader.stat("one", "single.jsonl").unwrap().size, 4);
    assert_eq!(
        file_reader.stat("one", "other.jsonl").unwrap_err().code(),
        "not_found"
    );
    let mut stream = file_reader.open_read("one", "").unwrap();
    let mut contents = String::new();
    stream.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "data");

    let mut missing_file = NativeSourceReader::new(vec![ReaderRootSpec {
        root_id: "missing".to_string(),
        path: root.path().join("nope.jsonl"),
        mode: ReaderRootMode::File,
    }])
    .unwrap();
    assert!(missing_file.discover("missing", &[]).unwrap().is_empty());
}

#[test]
fn native_reader_does_not_follow_symlinks() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write_file(root.path(), "real.jsonl", "real");
    let outside_file = write_file(outside.path(), "secret.jsonl", "secret");

    #[cfg(unix)]
    let link_result = std::os::unix::fs::symlink(&outside_file, root.path().join("link.jsonl"));
    #[cfg(windows)]
    let link_result =
        std::os::windows::fs::symlink_file(&outside_file, root.path().join("link.jsonl"));
    if link_result.is_err() {
        // Creating symlinks on Windows needs Developer Mode / SeCreateSymbolicLink.
        eprintln!("skipping symlink assertion: cannot create a symlink in this environment");
        return;
    }

    let mut reader =
        NativeSourceReader::new(vec![dir_root("sessions", root.path())]).unwrap();
    let files = reader.discover("sessions", &["jsonl"]).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].rel_path, "real.jsonl");
}

// ---- worker fixtures --------------------------------------------------------

const WORKER_TEMPLATE: &str = r#"#!/usr/bin/env node
'use strict';
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const readline = require('readline');

const MODE = "__MODE__";
let roots = [];

// One byte per started worker; the host-side tests use this to prove a
// session reuses its sidecar instead of spawning one per file.
fs.appendFileSync(path.join(__dirname, "worker-spawns.log"), "x");

function send(frame) { process.stdout.write(JSON.stringify(frame) + "\n"); }
function sendError(id, code, message) { send({ v: 1, id, error: { code, message } }); }
function sleepSync(ms) { const end = Date.now() + ms; while (Date.now() < end) {} }
function progressBurst(id, count, gap) {
  for (let i = 0; i < count; i += 1) {
    sleepSync(gap);
    send({ v: 1, id, event: "progress" });
  }
}

function makeEntry(root, relPath, stat) {
  const entry = {
    relPath,
    size: stat.size,
    // The legacy spelling exercises the host's fallback parser.
    modifiedNanos: Math.round(stat.mtimeMs * 1e6),
  };
  if (MODE !== "omit_root_id") entry.rootId = root.rootId;
  return entry;
}

function walk(dir, output) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isSymbolicLink()) continue;
    if (entry.isDirectory()) {
      walk(full, output);
    } else if (entry.isFile()) {
      const stat = fs.statSync(full);
      output.push(makeEntry(roots[0], path.relative(roots[0].path, full).split(path.sep).join("/"), stat));
    }
  }
}

function rootFor(rootId) { return roots.find((root) => root.rootId === rootId); }
function resolveFile(root, relPath) {
  if (root.mode === "file") return root.path;
  return path.join(root.path, relPath.split("/").join(path.sep));
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  let request;
  try { request = JSON.parse(line); } catch (error) { return; }
  const { id, op, params } = request;

  if (MODE === "crash" && op === "initialize") { process.exit(3); }
  if (MODE === "hang" && op === "initialize") { return; }

  if (op === "initialize") {
    if (MODE === "stderr_flood") {
      const noise = "api_key=super-secret-value " + "x".repeat(40) + "\n";
      for (let i = 0; i < 3000; i += 1) process.stderr.write(noise);
    }
    roots = (params && params.roots) || [];
    const capabilities = ["discover", "stat", "read"];
    if (MODE === "range_read") capabilities.push("range_read");
    send({ v: 1, id, event: "initialize", protocolVersion: 1, capabilities });
    return;
  }

  if (op === "discover") {
    if (MODE === "permission") { sendError(id, "permission_denied", "mock denied"); return; }
    if (MODE === "hang_discover") { return; }
    if (MODE === "progress") { progressBurst(id, 4, 100); }
    if (MODE === "progress_flood") {
      for (let i = 0; i < 1005; i += 1) send({ v: 1, id, event: "progress" });
    }
    if (MODE === "progress_forever") {
      for (;;) { sleepSync(50); send({ v: 1, id, event: "progress" }); }
    }
    if (MODE === "stuck_cursor") {
      send({ v: 1, id, event: "discover", entries: [], nextCursor: "same", complete: false });
      return;
    }
    const root = rootFor(params.rootId);
    if (!root) { sendError(id, "not_found", "unknown root"); return; }
    let entries = [];
    if (root.mode === "file") {
      const stat = fs.statSync(root.path);
      entries = [makeEntry(root, path.basename(root.path), stat)];
    } else {
      walk(root.path, entries);
      entries.sort((a, b) => a.relPath.localeCompare(b.relPath));
      const extensions = (params && params.extensions) || [];
      if (extensions.length) {
        entries = entries.filter((entry) => extensions.includes(path.extname(entry.relPath).slice(1).toLowerCase()));
      }
    }
    const cursor = params.cursor ? Number(params.cursor) : 0;
    const pageSize = 2;
    const page = entries.slice(cursor, cursor + pageSize);
    const next = cursor + pageSize < entries.length ? String(cursor + pageSize) : null;
    send({ v: 1, id, event: "discover", entries: page, nextCursor: next, complete: next === null });
    return;
  }

  if (op === "stat") {
    if (MODE === "stat_not_found") { sendError(id, "not_found", "mock missing"); return; }
    const root = rootFor(params.rootId);
    if (!root) { sendError(id, "not_found", "unknown root"); return; }
    const full = resolveFile(root, params.relPath);
    try {
      const stat = fs.statSync(full);
      send({ v: 1, id, event: "stat", size: stat.size, mtimeNanos: Math.round(stat.mtimeMs * 1e6) });
    } catch (error) {
      sendError(id, error.code === "ENOENT" ? "not_found" : "permission_denied", String(error.message));
    }
    return;
  }

  if (op === "read") {
    if (MODE === "read_permission") { sendError(id, "permission_denied", "mock read denied"); return; }
    if (MODE === "read_not_found") { sendError(id, "not_found", "mock read missing"); return; }
    // Proves the host sent `Number.MAX_SAFE_INTEGER` when the user disabled
    // the per-file limit; a v1 worker keeps its own maxBytes guard.
    if (MODE === "require_unlimited_max_bytes" && params.maxBytes !== 9007199254740991) {
      sendError(id, "resource_limit", "unexpected maxBytes " + params.maxBytes);
      return;
    }
    const root = rootFor(params.rootId);
    if (!root) { sendError(id, "not_found", "unknown root"); return; }
    const full = resolveFile(root, params.relPath);
    let data;
    try { data = fs.readFileSync(full); } catch (error) {
      sendError(id, error.code === "ENOENT" ? "not_found" : "permission_denied", String(error.message));
      return;
    }
    const size = data.length;
    const stat = fs.statSync(full);
    if (MODE === "fail_bad_read" && params.relPath.indexOf("bad") >= 0) {
      send({ v: 1, id, event: "read_start", size, mtimeNanos: Math.round(stat.mtimeMs * 1e6) });
      process.exit(0);
    }
    if (MODE === "progress") { progressBurst(id, 4, 100); }
    if (MODE === "range_read") {
      if (typeof params.offset !== "number" || typeof params.maxBytes !== "number") {
        sendError(id, "protocol_error", "range read requires offset and maxBytes");
        return;
      }
      const start = Math.min(params.offset, size);
      const end = Math.min(start + params.maxBytes, size);
      const segment = data.subarray(start, end);
      send({
        v: 1,
        id,
        event: "read_start",
        size: segment.length,
        totalSize: size,
        rangeStart: params.offset,
        mtimeNanos: Math.round(stat.mtimeMs * 1e6),
      });
      let rangeSeq = 0;
      for (let offset = 0; offset < segment.length; offset += 5) {
        const chunk = segment.subarray(offset, Math.min(offset + 5, segment.length));
        send({ v: 1, id, event: "read_chunk", seq: rangeSeq, offset, b64: chunk.toString("base64") });
        rangeSeq += 1;
      }
      send({
        v: 1,
        id,
        event: "read_end",
        totalBytes: segment.length,
        sha256: crypto.createHash("sha256").update(segment).digest("hex"),
      });
      return;
    }
    send({ v: 1, id, event: "read_start", size, mtimeNanos: Math.round(stat.mtimeMs * 1e6) });
    if (MODE === "read_truncate") { process.exit(0); }
    if (MODE === "invalid_base64") {
      send({ v: 1, id, event: "read_chunk", seq: 0, offset: 0, b64: "!!!not-base64!!!" });
      return;
    }
    if (MODE === "wrong_offset") {
      send({ v: 1, id, event: "read_chunk", seq: 0, offset: 1, b64: data.subarray(0, Math.min(3, size)).toString("base64") });
      return;
    }
    if (MODE === "out_of_order") {
      const first = data.subarray(0, Math.min(3, size)).toString("base64");
      const second = data.subarray(3, Math.min(6, size)).toString("base64");
      send({ v: 1, id, event: "read_chunk", seq: 1, offset: 0, b64: first });
      send({ v: 1, id, event: "read_chunk", seq: 0, offset: 3, b64: second });
      return;
    }
    let seq = 0;
    for (let offset = 0; offset < size; offset += 5) {
      const chunk = data.subarray(offset, Math.min(offset + 5, size));
      send({ v: 1, id, event: "read_chunk", seq, offset, b64: chunk.toString("base64") });
      seq += 1;
    }
    if (MODE === "missing_end") { process.exit(0); }
    const sha256 = MODE === "wrong_sha" ? "0".repeat(64) : crypto.createHash("sha256").update(data).digest("hex");
    send({ v: 1, id, event: "read_end", totalBytes: size, sha256 });
    return;
  }

  if (op === "shutdown") {
    send({ v: 1, id, event: "shutdown" });
    setTimeout(() => process.exit(0), 5);
  }
});
"#;

fn worker_script(mode: &str) -> String {
    WORKER_TEMPLATE.replace("__MODE__", mode)
}

fn node_program() -> PathBuf {
    resolve_local_cli_by_name("node")
        .map(|program| program.path)
        .expect("reader worker tests require Node.js on PATH")
}

struct Workspace {
    _root: tempfile::TempDir,
    db: SqliteDbState,
    manager: Arc<ReaderManager>,
    logs: Arc<Mutex<Vec<String>>>,
    plugin_id: String,
    package_root: PathBuf,
}

fn reader_manifest() -> PluginReaderManifest {
    PluginReaderManifest {
        id: "mock".to_string(),
        protocol_version: 1,
        runtime: "node".to_string(),
        entry: "worker.js".to_string(),
        capabilities: vec![
            "discover".to_string(),
            "stat".to_string(),
            "read".to_string(),
        ],
        supports: vec![PluginReaderSupport {
            source_kind: "transcript".to_string(),
            tools: vec!["qodercli".to_string()],
        }],
    }
}

fn test_workspace(mode: &str, timeouts: ReaderTimeouts) -> Workspace {
    build_workspace(mode, None, move |db, paths, bun, log_sink| {
        Arc::new(ReaderManager::new_with_timeouts(
            db, paths, bun, log_sink, timeouts,
        ))
    })
}

/// A workspace whose manager resolves its limits from `PluginSettings` (the
/// production path) so saved reader limits can be exercised end to end.
fn test_workspace_with_settings(mode: &str, mut settings: PluginSettings) -> Workspace {
    settings.reader_runtimes.insert(
        "node".to_string(),
        node_program().to_string_lossy().to_string(),
    );
    build_workspace(mode, Some(settings), |db, paths, bun, log_sink| {
        Arc::new(ReaderManager::new(db, paths, bun, log_sink))
    })
}

/// Pins the per-file limit directly, for byte-sized limits that the MiB-based
/// settings cannot express.
fn test_workspace_with_max_file_bytes(mode: &str, max_file_bytes: Option<u64>) -> Workspace {
    build_workspace(mode, None, move |db, paths, bun, log_sink| {
        Arc::new(ReaderManager::new_with_limits(
            db,
            paths,
            bun,
            log_sink,
            fast_timeouts(),
            max_file_bytes,
        ))
    })
}

fn build_workspace(
    mode: &str,
    settings_override: Option<PluginSettings>,
    make_manager: impl FnOnce(
        SqliteDbState,
        PluginPaths,
        Arc<BunRuntime>,
        ReaderLogSink,
    ) -> Arc<ReaderManager>,
) -> Workspace {
    let root = tempfile::tempdir().unwrap();
    let app_data = root.path().join("appdata");
    let paths = PluginPaths::new(&app_data);
    paths.ensure_dirs().unwrap();

    let package = root.path().join("package");
    fs::create_dir_all(&package).unwrap();
    fs::write(package.join("worker.js"), worker_script(mode)).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"reader-test","version":"1.0.0"}"#,
    )
    .unwrap();

    let db = SqliteDbState::in_memory_for_test().unwrap();
    let mut settings = settings_override.unwrap_or_default();
    settings.reader_runtimes.insert(
        "node".to_string(),
        node_program().to_string_lossy().to_string(),
    );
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
            local_path: package.to_string_lossy().to_string(),
            readers: vec![reader_manifest()],
            ..InstalledPluginRecord::default()
        },
    )
    .unwrap();

    let bun = Arc::new(BunRuntime::new(db.clone(), paths.clone()));
    let logs = Arc::new(Mutex::new(Vec::new()));
    let log_sink: ReaderLogSink = {
        let logs = Arc::clone(&logs);
        Arc::new(move |source: &str, level: &str, message: &str| {
            logs.lock()
                .unwrap()
                .push(format!("{source}|{level}|{message}"));
        })
    };
    let manager = make_manager(db.clone(), paths, bun, log_sink);
    Workspace {
        _root: root,
        db,
        manager,
        logs,
        plugin_id,
        package_root: package,
    }
}

async fn open(
    workspace: &Workspace,
    roots: &[ReaderRootSpec],
) -> Result<super::PluginSourceReader, ReaderError> {
    workspace
        .manager
        .open_plugin_session(&workspace.plugin_id, "mock", roots)
        .await
}

fn fast_timeouts() -> ReaderTimeouts {
    ReaderTimeouts {
        handshake: Duration::from_secs(5),
        idle: Duration::from_secs(5),
        job: Some(Duration::from_secs(20)),
        terminate: Duration::from_millis(500),
    }
}

fn wait_for_no_jobs(manager: &ReaderManager) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while manager.active_job_count() != 0 {
        assert!(
            Instant::now() < deadline,
            "reader job registry did not drain"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How many worker processes the mock package started so far.
fn spawn_count(workspace: &Workspace) -> usize {
    fs::read_to_string(workspace.package_root.join("worker-spawns.log"))
        .map(|log| log.matches('x').count())
        .unwrap_or(0)
}

// ---- worker end-to-end ------------------------------------------------------

#[tokio::test]
async fn worker_initializes_discovers_stats_reads_and_shuts_down() {
    let workspace = test_workspace("normal", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "a/one.jsonl", "first");
    write_file(source_root.path(), "a/two.jsonl", "second");
    write_file(source_root.path(), "b/three.jsonl", "third");
    write_file(source_root.path(), "b/four.jsonl", "fourth");
    write_file(source_root.path(), "b/five.jsonl", "fifth");
    write_file(source_root.path(), "ignored.txt", "nope");
    let roots = vec![dir_root("sessions", source_root.path())];

    let mut session = open(&workspace, &roots).await.unwrap();
    assert_eq!(session.protocol_version(), PROTOCOL_VERSION);
    assert_eq!(session.runtime_source(), "manual");
    assert!(session.capabilities().iter().any(|item| item == "read"));

    // The mock worker pages at 2 entries, so this also covers cursor logic.
    let mut files = session.discover("sessions", &["jsonl"]).unwrap();
    files.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
    assert_eq!(files.len(), 5);
    assert_eq!(files[0].rel_path, "a/one.jsonl");
    assert_eq!(files[4].rel_path, "b/three.jsonl");
    assert!(files[0].logical_path.starts_with(source_root.path()));

    let meta = session.stat("sessions", "a/one.jsonl").unwrap();
    assert_eq!(meta.size, 5);
    assert!(meta.modified_nanos > 0);

    let mut stream = session.open_read("sessions", "a/one.jsonl").unwrap();
    let mut contents = Vec::new();
    stream.read_to_end(&mut contents).unwrap();
    assert_eq!(contents, b"first");
    drop(stream);

    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn worker_session_reads_several_files_without_restarting_the_worker() {
    let workspace = test_workspace("normal", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "a/one.jsonl", "first");
    write_file(source_root.path(), "a/two.jsonl", "second");
    write_file(source_root.path(), "b/three.jsonl", "third");
    let roots = vec![dir_root("sessions", source_root.path())];

    let mut session = open(&workspace, &roots).await.unwrap();
    let mut files = session.discover("sessions", &["jsonl"]).unwrap();
    files.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
    assert_eq!(
        files
            .iter()
            .map(|file| file.rel_path.as_str())
            .collect::<Vec<_>>(),
        vec!["a/one.jsonl", "a/two.jsonl", "b/three.jsonl"]
    );
    // The logical path must use the platform separator: `root.join("a/one.jsonl")`
    // would keep the forward slash and change `source_identity` on Windows.
    assert_eq!(
        files[0].logical_path,
        source_root.path().join("a").join("one.jsonl")
    );

    for (file, expected) in files.iter().zip(["first", "second", "third"]) {
        let mut stream = session
            .open_read("sessions", &file.rel_path)
            .unwrap();
        let mut contents = String::new();
        stream.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, expected);
        drop(stream);
        // The stream reached a verified `read_end`, so the worker returned to
        // the session instead of being replaced.
        assert_eq!(workspace.manager.active_job_count(), 1);
    }

    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
    assert_eq!(
        spawn_count(&workspace),
        1,
        "one session must reuse a single worker across files"
    );
}

#[tokio::test]
async fn worker_discover_accepts_entries_without_a_root_id() {
    let workspace = test_workspace("omit_root_id", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "x");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();
    let files = session.discover("sessions", &["jsonl"]).unwrap();
    assert_eq!(files.len(), 1);
    // The entry omitted `rootId`; it defaults to the requested root.
    assert_eq!(files[0].root_id, "sessions");
    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn abandoning_a_stream_kills_the_worker_and_the_next_request_rebuilds_it() {
    let workspace = test_workspace("normal", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "big.jsonl", &"x".repeat(4096));
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    let mut stream = session.open_read("sessions", "big.jsonl").unwrap();
    let mut first = [0u8; 1];
    stream.read_exact(&mut first).unwrap();
    // Dropping mid-stream must not return the worker to the session: the
    // pending chunk frames would desynchronize the next request. The worker
    // is killed immediately, but the session itself survives.
    drop(stream);
    wait_for_no_jobs(&workspace.manager);
    assert_eq!(workspace.manager.active_job_count(), 0);
    assert_eq!(spawn_count(&workspace), 1);

    // The next real request rebuilds a worker on demand.
    let files = session.discover("sessions", &["jsonl"]).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(spawn_count(&workspace), 2);

    // Shutdown is final; even a broken stream afterwards must not rebuild.
    session.shutdown().unwrap();
    let error = session.discover("sessions", &[]).unwrap_err();
    assert_eq!(error.code(), "worker_crashed");
    assert!(
        error.message().contains("shut down"),
        "a closed session must report that it was shut down: {error}"
    );
    assert_eq!(spawn_count(&workspace), 2);
    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn a_broken_file_rebuilds_the_worker_for_the_next_read() {
    let workspace = test_workspace("fail_bad_read", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "a-bad.jsonl", "first");
    write_file(source_root.path(), "b-good.jsonl", "second");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    let mut bad = session.open_read("sessions", "a-bad.jsonl").unwrap();
    let mut buffer = Vec::new();
    let error = bad.read_to_end(&mut buffer).unwrap_err();
    assert!(!error.to_string().is_empty());
    drop(bad);
    wait_for_no_jobs(&workspace.manager);

    // The next file must be served by a rebuilt worker, never by native disk
    // reads: the session itself is still alive.
    let mut good = session.open_read("sessions", "b-good.jsonl").unwrap();
    let mut text = String::new();
    good.read_to_string(&mut text).unwrap();
    assert_eq!(text, "second");
    drop(good);
    assert_eq!(
        spawn_count(&workspace),
        2,
        "the broken file's worker must be replaced exactly once"
    );
    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn automatic_rebuild_stops_after_the_reconnect_budget() {
    let workspace = test_workspace("read_truncate", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    let names = ["a", "b", "c", "d", "e"];
    for name in names {
        write_file(
            source_root.path(),
            &format!("{name}.jsonl"),
            "hello reader",
        );
    }
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    // The initial worker plus each `MAX_SESSION_RECONNECTS` replacement dies
    // on its file; the next open must refuse to rebuild one more.
    for name in &names[..=MAX_SESSION_RECONNECTS] {
        let mut stream = session
            .open_read("sessions", &format!("{name}.jsonl"))
            .unwrap();
        let mut buffer = Vec::new();
        let error = stream.read_to_end(&mut buffer).unwrap_err();
        assert!(!error.to_string().is_empty(), "{name}");
        drop(stream);
    }
    let error = session
        .open_read(
            "sessions",
            &format!("{}.jsonl", names[MAX_SESSION_RECONNECTS + 1]),
        )
        .unwrap_err();
    assert_eq!(error.code(), "worker_crashed");
    assert!(
        error.message().contains("no longer active"),
        "{error}"
    );
    assert_eq!(
        spawn_count(&workspace),
        1 + MAX_SESSION_RECONNECTS,
        "a session must not spawn workers beyond its reconnect budget"
    );
    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn progress_frames_keep_an_operation_alive_within_the_idle_timeout() {
    let workspace = test_workspace(
        "progress",
        ReaderTimeouts {
            handshake: Duration::from_secs(5),
            idle: Duration::from_millis(250),
            job: Some(Duration::from_secs(5)),
            terminate: Duration::from_millis(500),
        },
    );
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "hello reader");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    // Four progress frames 100 ms apart take 400 ms, longer than `idle`; the
    // request only succeeds because each frame refreshes the idle deadline.
    let started = Instant::now();
    let files = session.discover("sessions", &["jsonl"]).unwrap();
    assert_eq!(files.len(), 1);
    assert!(started.elapsed() >= Duration::from_millis(300));

    let started = Instant::now();
    let mut stream = session.open_read("sessions", "one.jsonl").unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    assert_eq!(text, "hello reader");
    assert!(started.elapsed() >= Duration::from_millis(300));
    drop(stream);

    let files = session.discover("sessions", &["jsonl"]).unwrap();
    assert_eq!(files.len(), 1);
    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn progress_frames_do_not_extend_the_job_budget() {
    let workspace = test_workspace(
        "progress_forever",
        ReaderTimeouts {
            handshake: Duration::from_secs(5),
            idle: Duration::from_millis(250),
            job: Some(Duration::from_secs(1)),
            terminate: Duration::from_millis(300),
        },
    );
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "x");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    let started = Instant::now();
    let error = session.discover("sessions", &[]).unwrap_err();
    assert_eq!(error.code(), "timeout");
    assert!(
        error.message().contains("time budget"),
        "progress frames must not extend the job budget: {error}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn an_excess_of_progress_frames_is_a_resource_limit() {
    let workspace = test_workspace("progress_flood", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "x");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    let error = session.discover("sessions", &[]).unwrap_err();
    assert_eq!(error.code(), "resource_limit");
    assert!(error.message().contains("progress frames"), "{error}");
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn worker_passes_through_error_codes_and_rejects_unsafe_paths() {
    let workspace = test_workspace("permission", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "x");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    let error = session.discover("sessions", &[]).unwrap_err();
    assert_eq!(error.code(), "permission_denied");

    // The host validates relative paths before plugin code sees them.
    let error = session.stat("sessions", "../../etc/passwd").unwrap_err();
    assert_eq!(error.code(), "invalid_path");
    let error = session.open_read("sessions", "/absolute").unwrap_err();
    assert_eq!(error.code(), "invalid_path");
    let oversized = "a/".repeat(600) + "session.jsonl";
    assert_eq!(
        session.stat("sessions", &oversized).unwrap_err().code(),
        "invalid_path"
    );
    assert_eq!(session.stat("unknown-root", "").unwrap_err().code(), "not_found");

    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn worker_propagates_not_found_for_status_and_read() {
    for mode in ["stat_not_found", "read_not_found"] {
        let workspace = test_workspace(mode, fast_timeouts());
        let source_root = tempfile::tempdir().unwrap();
        write_file(source_root.path(), "one.jsonl", "x");
        let roots = vec![dir_root("sessions", source_root.path())];
        let mut session = open(&workspace, &roots).await.unwrap();
        let error = if mode == "stat_not_found" {
            session.stat("sessions", "one.jsonl").unwrap_err()
        } else {
            session.open_read("sessions", "one.jsonl").unwrap_err()
        };
        assert_eq!(error.code(), "not_found", "{mode}");
        session.shutdown().unwrap();
        drop(session);
        wait_for_no_jobs(&workspace.manager);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_rejects_bad_chunks_and_truncated_streams() {
    for mode in [
        "out_of_order",
        "wrong_offset",
        "invalid_base64",
        "missing_end",
        "wrong_sha",
    ] {
        let workspace = test_workspace(mode, fast_timeouts());
        let source_root = tempfile::tempdir().unwrap();
        write_file(source_root.path(), "one.jsonl", "hello reader");
        let roots = vec![dir_root("sessions", source_root.path())];
        let mut session = open(&workspace, &roots).await.unwrap();
        let mut stream = session.open_read("sessions", "one.jsonl").unwrap();
        let mut contents = Vec::new();
        let error = stream.read_to_end(&mut contents).unwrap_err();
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::Other
                    | std::io::ErrorKind::UnexpectedEof
                    // A `source_truncated` stream is a hard failure, not the
                    // "last line is still being appended" pending signal.
                    | std::io::ErrorKind::InvalidData
            ),
            "{mode}: {error}"
        );
        assert!(!error.to_string().is_empty(), "{mode}");
        drop(stream);
        drop(session);
        wait_for_no_jobs(&workspace.manager);
    }
}

#[tokio::test]
async fn worker_stderr_is_bounded_and_redacted_without_corrupting_stdout() {
    let workspace = test_workspace("stderr_flood", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "x");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();
    let files = session.discover("sessions", &["jsonl"]).unwrap();
    assert_eq!(files.len(), 1);
    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);

    let logs = workspace.logs.lock().unwrap().clone();
    assert!(!logs.is_empty(), "stderr should reach the log sink");
    let total: usize = logs.iter().map(String::len).sum();
    assert!(
        total <= 40 * 1024,
        "stderr log exceeded the 32 KiB budget: {total}"
    );
    assert!(
        logs.iter().all(|line| !line.contains("super-secret-value")),
        "credentials leaked into reader logs"
    );
    assert!(logs.iter().any(|line| line.contains("***")));
}

#[tokio::test]
async fn worker_handshake_and_idle_timeouts_terminate_the_child() {
    // No initialize response.
    let workspace = test_workspace(
        "hang",
        ReaderTimeouts {
            handshake: Duration::from_millis(250),
            idle: Duration::from_millis(250),
            job: Some(Duration::from_secs(5)),
            terminate: Duration::from_millis(300),
        },
    );
    let started = Instant::now();
    let error = open(&workspace, &[]).await.unwrap_err();
    assert_eq!(error.code(), "timeout");
    assert!(started.elapsed() < Duration::from_secs(2));
    wait_for_no_jobs(&workspace.manager);

    // Initialize succeeds, discover never answers.
    let workspace = test_workspace(
        "hang_discover",
        ReaderTimeouts {
            handshake: Duration::from_secs(2),
            idle: Duration::from_millis(250),
            job: Some(Duration::from_secs(5)),
            terminate: Duration::from_millis(300),
        },
    );
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "x");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();
    let started = Instant::now();
    let error = session.discover("sessions", &[]).unwrap_err();
    assert_eq!(error.code(), "timeout");
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_cancel_for_plugin_reclaims_a_blocked_job() {
    let workspace = test_workspace(
        "hang_discover",
        ReaderTimeouts {
            handshake: Duration::from_secs(2),
            idle: Duration::from_secs(30),
            job: Some(Duration::from_secs(60)),
            terminate: Duration::from_millis(500),
        },
    );
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "x");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    let manager = Arc::clone(&workspace.manager);
    let plugin_id = workspace.plugin_id.clone();
    let cancel = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        manager.cancel_for_plugin(&plugin_id);
    });
    let started = Instant::now();
    let error = session.discover("sessions", &[]).unwrap_err();
    cancel.join().unwrap();
    assert_eq!(error.code(), "cancelled");
    assert!(started.elapsed() < Duration::from_secs(3));
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn reloading_one_plugin_cancels_only_its_own_reader_workers() {
    let workspace = test_workspace("normal", fast_timeouts());
    let second_id = "reader-test-second";
    store::upsert_installed_plugin(
        &workspace.db,
        &InstalledPluginRecord {
            id: second_id.to_string(),
            spec: second_id.to_string(),
            package_name: second_id.to_string(),
            display_name: "Reader Test Second".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            local_path: workspace.package_root.to_string_lossy().to_string(),
            readers: vec![reader_manifest()],
            ..InstalledPluginRecord::default()
        },
    )
    .unwrap();
    let manager = crate::plugins::PluginManager::new(
        workspace.db.clone(),
        workspace._root.path().join("appdata-manager"),
    );
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "first");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut first = manager
        .readers()
        .open_plugin_session_blocking(&workspace.plugin_id, "mock", &roots)
        .unwrap();
    let mut second = manager
        .readers()
        .open_plugin_session_blocking(second_id, "mock", &roots)
        .unwrap();
    assert_eq!(manager.readers().active_job_count(), 2);

    crate::plugins::commands::reload_runtimes_for_plugin(
        &manager,
        Some(&workspace.plugin_id),
    )
    .await;

    // The changed plugin's worker was cancelled...
    let error = first.discover("sessions", &[]).unwrap_err();
    assert_eq!(error.code(), "cancelled");
    // ...while the unrelated plugin keeps serving on its existing worker.
    let files = second.discover("sessions", &["jsonl"]).unwrap();
    assert_eq!(files.len(), 1);

    first.shutdown().unwrap();
    second.shutdown().unwrap();
    drop(first);
    drop(second);
    wait_for_no_jobs(manager.readers());
}

#[tokio::test]
async fn worker_crash_is_reported_and_collected() {
    let workspace = test_workspace("crash", fast_timeouts());
    let error = open(&workspace, &[]).await.unwrap_err();
    assert_eq!(error.code(), "worker_crashed");
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn open_read_range_falls_back_to_the_whole_file_for_legacy_workers() {
    let workspace = test_workspace("normal", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "hello reader");
    let roots = vec![dir_root("sessions", source_root.path())];

    let mut session = open(&workspace, &roots).await.unwrap();
    assert!(!session
        .capabilities()
        .iter()
        .any(|capability| capability == "range_read"));
    let mut range = session
        .open_read_range("sessions", "one.jsonl", 6, Some(4))
        .unwrap();
    assert_eq!(range.stream_offset, 0, "legacy workers start at byte 0");
    assert_eq!(range.total_size, 12);
    assert_eq!(range.stream.meta().size, 12);
    let mut contents = Vec::new();
    range.stream.read_to_end(&mut contents).unwrap();
    assert_eq!(contents, b"hello reader");
    drop(range);

    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn range_capable_workers_serve_the_exact_requested_segment() {
    let workspace = test_workspace("range_read", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "hello reader");
    let roots = vec![dir_root("sessions", source_root.path())];

    let mut session = open(&workspace, &roots).await.unwrap();
    assert!(session
        .capabilities()
        .iter()
        .any(|capability| capability == "range_read"));
    let mut range = session
        .open_read_range("sessions", "one.jsonl", 6, Some(4))
        .unwrap();
    assert_eq!(range.stream_offset, 6);
    assert_eq!(range.total_size, 12);
    assert_eq!(range.stream.meta().size, 4, "read_start.size is the segment");
    let mut contents = Vec::new();
    range.stream.read_to_end(&mut contents).unwrap();
    assert_eq!(contents, b"read");
    drop(range);

    // A range beyond EOF yields an empty verified segment without killing
    // the worker.
    let mut empty = session
        .open_read_range("sessions", "one.jsonl", 99, Some(4))
        .unwrap();
    assert_eq!(empty.stream_offset, 99);
    assert_eq!(empty.total_size, 12);
    assert_eq!(empty.stream.meta().size, 0);
    let mut empty_contents = Vec::new();
    empty.stream.read_to_end(&mut empty_contents).unwrap();
    assert!(empty_contents.is_empty());
    drop(empty);

    // The worker survived both verified reads and still serves requests.
    let files = session.discover("sessions", &["jsonl"]).unwrap();
    assert_eq!(files.len(), 1);

    session.shutdown().unwrap();
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn probe_handshake_only_does_not_need_a_declared_root() {
    let workspace = test_workspace("normal", fast_timeouts());
    let result = workspace
        .manager
        .probe_reader(&ReaderProbeInput {
            plugin_id: workspace.plugin_id.clone(),
            reader_id: "mock".to_string(),
            tool_key: None,
            source_kind: None,
            limit: None,
        })
        .await;
    assert!(result.ok, "{result:?}");
    assert_eq!(result.stage, "complete");
    assert_eq!(result.protocol_version, Some(PROTOCOL_VERSION));
    assert!(result.capabilities.iter().any(|item| item == "read"));
    assert!(result.root_paths.is_empty());
    assert_eq!(result.discovered_count, 0);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn probe_reports_missing_plugins_as_a_stable_error_code() {
    let workspace = test_workspace("normal", fast_timeouts());
    let result = workspace
        .manager
        .probe_reader(&ReaderProbeInput {
            plugin_id: "missing".to_string(),
            reader_id: "mock".to_string(),
            tool_key: None,
            source_kind: None,
            limit: None,
        })
        .await;
    assert!(!result.ok);
    assert_eq!(result.error_code.as_deref(), Some("not_found"));
    assert_eq!(result.stage, "plugin");
}

#[tokio::test]
async fn probe_resolves_a_qoder_root_and_collects_a_sample() {
    let _guard = PROBE_ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let config = tempfile::tempdir().unwrap();
    let projects = config.path().join("projects");
    write_file(&projects, "session-1.jsonl", "{}");
    let previous = std::env::var_os("QODER_CONFIG_DIR");
    std::env::set_var("QODER_CONFIG_DIR", config.path());

    let workspace = test_workspace("normal", fast_timeouts());
    let result = workspace
        .manager
        .probe_reader(&ReaderProbeInput {
            plugin_id: workspace.plugin_id.clone(),
            reader_id: "mock".to_string(),
            tool_key: Some("qodercli".to_string()),
            source_kind: Some("transcript".to_string()),
            limit: Some(10),
        })
        .await;

    match previous {
        Some(value) => std::env::set_var("QODER_CONFIG_DIR", value),
        None => std::env::remove_var("QODER_CONFIG_DIR"),
    }

    assert!(result.ok, "{result:?}");
    assert_eq!(result.discovered_count, 1);
    assert_eq!(result.sample_entries.len(), 1);
    assert_eq!(result.sample_entries[0].rel_path, "session-1.jsonl");
    assert_eq!(
        result.root_paths,
        vec![projects.to_string_lossy().to_string()]
    );
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn probe_keeps_the_discover_stage_when_discovery_fails() {
    let _guard = PROBE_ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let config = tempfile::tempdir().unwrap();
    write_file(&config.path().join("projects"), "session-1.jsonl", "{}");
    let previous = std::env::var_os("QODER_CONFIG_DIR");
    std::env::set_var("QODER_CONFIG_DIR", config.path());

    let workspace = test_workspace("permission", fast_timeouts());
    let result = workspace
        .manager
        .probe_reader(&ReaderProbeInput {
            plugin_id: workspace.plugin_id.clone(),
            reader_id: "mock".to_string(),
            tool_key: Some("qodercli".to_string()),
            source_kind: Some("transcript".to_string()),
            limit: None,
        })
        .await;

    match previous {
        Some(value) => std::env::set_var("QODER_CONFIG_DIR", value),
        None => std::env::remove_var("QODER_CONFIG_DIR"),
    }

    assert!(!result.ok, "{result:?}");
    assert_eq!(
        result.stage, "discover",
        "a failed discover must not be reported as shutdown"
    );
    assert_eq!(result.error_code.as_deref(), Some("permission_denied"));
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn probe_rejects_a_target_the_reader_does_not_declare() {
    let workspace = test_workspace("normal", fast_timeouts());
    let result = workspace
        .manager
        .probe_reader(&ReaderProbeInput {
            plugin_id: workspace.plugin_id.clone(),
            reader_id: "mock".to_string(),
            // Host-supported, but the manifest only declares `qodercli`.
            tool_key: Some("gemini".to_string()),
            source_kind: Some("transcript".to_string()),
            limit: None,
        })
        .await;

    assert!(!result.ok, "{result:?}");
    assert_eq!(result.stage, "roots");
    assert_eq!(result.error_code.as_deref(), Some("unsupported"));
    assert!(result.root_paths.is_empty());
    wait_for_no_jobs(&workspace.manager);
}

#[test]
fn list_registered_readers_reports_runtime_readiness() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let workspace = test_workspace("normal", fast_timeouts());
    let readers = runtime
        .block_on(workspace.manager.list_registered_readers())
        .unwrap();
    assert_eq!(readers.len(), 1);
    let reader = &readers[0];
    assert_eq!(reader.plugin_id, workspace.plugin_id);
    assert_eq!(reader.reader_id, "mock");
    assert!(reader.plugin_enabled);
    assert!(reader.runtime_available);
    assert_eq!(reader.runtime_source.as_deref(), Some("manual"));
    assert_eq!(
        reader.runtime_path.as_deref(),
        Some(node_program().to_string_lossy().as_ref())
    );
    assert_eq!(reader.capabilities.len(), 3);
    assert_eq!(reader.supports[0].source_kind, "transcript");

    // The disabled plugin is still listed but cannot be opened.
    store::set_plugin_enabled(&workspace.db, &workspace.plugin_id, false).unwrap();
    let error = runtime
        .block_on(open(&workspace, &[]))
        .unwrap_err();
    assert_eq!(error.code(), "unsupported");
}

/// The declared `qodercli/transcript` target of one registered reader.
fn declared_target(
    reader: &crate::plugins::types::RegisteredPluginReader,
) -> Option<&crate::plugins::types::ReaderTargetStatus> {
    reader
        .active_targets
        .iter()
        .find(|target| target.tool_key == "qodercli" && target.source_kind == "transcript")
}

#[test]
fn conflicting_readers_keep_install_order_and_the_later_one_is_shadowed() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let workspace = test_workspace("normal", fast_timeouts());

    // Pin the fixture first, then install a second enabled plugin that
    // declares the same exact target.
    let mut first = store::get_installed_plugin(&workspace.db, &workspace.plugin_id)
        .unwrap()
        .unwrap();
    first.sort_order = Some(0);
    store::upsert_installed_plugin(&workspace.db, &first).unwrap();

    let second_id = "reader-test-second";
    store::upsert_installed_plugin(
        &workspace.db,
        &InstalledPluginRecord {
            id: second_id.to_string(),
            spec: second_id.to_string(),
            package_name: second_id.to_string(),
            display_name: "Reader Test Second".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            local_path: workspace.package_root.to_string_lossy().to_string(),
            sort_order: Some(1),
            readers: vec![reader_manifest()],
            ..InstalledPluginRecord::default()
        },
    )
    .unwrap();

    let readers = runtime
        .block_on(workspace.manager.list_registered_readers())
        .unwrap();
    assert_eq!(readers.len(), 2);
    let first_target = declared_target(&readers[0]).expect("first declared target");
    assert_eq!(first_target.status, "active");
    assert!(first_target.shadowed_by_plugin_id.is_none());
    let second_target = declared_target(&readers[1]).expect("second declared target");
    assert_eq!(second_target.status, "shadowed");
    assert_eq!(
        second_target.shadowed_by_plugin_id.as_deref(),
        Some(workspace.plugin_id.as_str())
    );

    // Disabling the owner hands the target to the next enabled plugin. The
    // disabled plugin keeps its declaration but reports it as disabled.
    store::set_plugin_enabled(&workspace.db, &workspace.plugin_id, false).unwrap();
    let readers = runtime
        .block_on(workspace.manager.list_registered_readers())
        .unwrap();
    assert_eq!(
        declared_target(&readers[0]).expect("first declared target").status,
        "disabled"
    );
    let second_target = declared_target(&readers[1]).expect("second declared target");
    assert_eq!(second_target.status, "active");
    assert!(second_target.shadowed_by_plugin_id.is_none());
}

#[tokio::test]
async fn runtime_path_probe_rejects_unknown_runtimes_and_missing_paths() {
    let workspace = test_workspace("normal", fast_timeouts());

    let unsupported = workspace.manager.probe_runtime_path(" Python ", "").await;
    assert!(!unsupported.ok, "{unsupported:?}");
    assert_eq!(
        unsupported.error.as_deref(),
        Some("Unsupported reader runtime 'python'")
    );
    assert!(unsupported.version.is_none());
    assert!(unsupported.resolved_path.is_none());
    assert!(unsupported.source.is_none());

    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing-node");
    let result = workspace
        .manager
        .probe_runtime_path("node", missing.to_string_lossy().as_ref())
        .await;
    assert!(!result.ok, "{result:?}");
    assert!(result
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("does not exist"));
    assert!(result.resolved_path.is_none());
}

#[tokio::test]
async fn runtime_path_probe_reports_a_real_executable_and_the_system_node() {
    let workspace = test_workspace("normal", fast_timeouts());
    let node = node_program();

    let manual = workspace
        .manager
        .probe_runtime_path(" Node ", node.to_string_lossy().as_ref())
        .await;
    assert!(manual.ok, "{manual:?}");
    assert_eq!(manual.source.as_deref(), Some("manual"));
    assert_eq!(
        manual.resolved_path.as_deref(),
        Some(node.to_string_lossy().as_ref())
    );
    assert!(manual
        .version
        .as_deref()
        .map(|version| !version.trim().is_empty())
        .unwrap_or(false));
    assert!(manual.error.is_none());

    // An empty path is the "auto-detect" case and must inspect PATH rather
    // than the persisted readerRuntimes override.
    let system = workspace.manager.probe_runtime_path("node", "   ").await;
    assert!(system.ok, "{system:?}");
    assert_eq!(system.source.as_deref(), Some("system"));
    assert!(system
        .resolved_path
        .as_deref()
        .map(|path| Path::new(path).is_file())
        .unwrap_or(false));
}

#[tokio::test]
async fn runtime_path_probe_resolves_an_empty_bun_path_through_the_manual_override() {
    let workspace = test_workspace("normal", fast_timeouts());
    let node = node_program();
    let mut settings = store::get_plugin_settings(&workspace.db).unwrap();
    settings.bun_manual_path = node.to_string_lossy().to_string();
    store::save_plugin_settings(&workspace.db, &settings).unwrap();

    // `resolve_runtime("bun")` accepts any executable that answers
    // `--version`, so Node stands in for Bun without requiring a real install.
    let result = workspace.manager.probe_runtime_path("bun", "").await;
    assert!(result.ok, "{result:?}");
    assert_eq!(result.source.as_deref(), Some("manual"));
    assert_eq!(
        result.resolved_path.as_deref(),
        Some(node.to_string_lossy().as_ref())
    );
    assert!(result.error.is_none());
}

#[tokio::test]
async fn runtime_path_probe_reports_a_failed_version_command() {
    let workspace = test_workspace("normal", fast_timeouts());
    // The harness binary is a real executable, but `--version` is not a
    // libtest option, so it exits non-zero without starting any test.
    let current_exe = std::env::current_exe().unwrap();
    let result = workspace
        .manager
        .probe_runtime_path("node", current_exe.to_string_lossy().as_ref())
        .await;

    assert!(!result.ok, "{result:?}");
    let error = result.error.unwrap_or_default();
    assert!(error.contains("--version"), "{error}");
    assert!(error.contains("exited with"), "{error}");
}

// ---- configurable limits ----------------------------------------------------

#[test]
fn reader_limit_settings_normalize_and_upgrade_old_records() {
    // Non-zero values clamp into the documented ranges; zero stays unlimited.
    assert_eq!(normalize_reader_max_file_size_mb(0), 0);
    assert_eq!(normalize_reader_max_file_size_mb(5), 16);
    assert_eq!(normalize_reader_max_file_size_mb(256), 256);
    assert_eq!(normalize_reader_max_file_size_mb(5000), 4096);
    assert_eq!(normalize_reader_job_timeout_secs(0), 0);
    assert_eq!(normalize_reader_job_timeout_secs(10), 60);
    assert_eq!(normalize_reader_job_timeout_secs(1800), 1800);
    assert_eq!(normalize_reader_job_timeout_secs(9000), 7200);
    // The idle timeout is the hang guard of last resort and never becomes 0.
    assert_eq!(normalize_reader_idle_timeout_secs(0), 10);
    assert_eq!(normalize_reader_idle_timeout_secs(60), 60);
    assert_eq!(normalize_reader_idle_timeout_secs(1000), 600);

    // A record written before these fields existed upgrades to the defaults.
    let legacy: PluginSettings = serde_json::from_value(serde_json::json!({
        "bunManualPath": "",
        "npmRegistry": "https://registry.npmjs.org",
    }))
    .unwrap();
    assert_eq!(legacy.reader_max_file_size_mb, 256);
    assert_eq!(legacy.reader_job_timeout_secs, 1800);
    assert_eq!(legacy.reader_idle_timeout_secs, 60);

    // The single writer normalizes instead of persisting a stale value.
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let mut settings = PluginSettings::default();
    settings.reader_max_file_size_mb = 5000;
    settings.reader_job_timeout_secs = 10;
    settings.reader_idle_timeout_secs = 0;
    let saved = store::save_plugin_settings(&db, &settings).unwrap();
    assert_eq!(saved.reader_max_file_size_mb, 4096);
    assert_eq!(saved.reader_job_timeout_secs, 60);
    assert_eq!(saved.reader_idle_timeout_secs, 10);
    let stored = store::get_plugin_settings(&db).unwrap();
    assert_eq!(stored.reader_max_file_size_mb, 4096);
    assert_eq!(stored.reader_job_timeout_secs, 60);
    assert_eq!(stored.reader_idle_timeout_secs, 10);
}

#[test]
fn reader_limits_map_unlimited_settings_to_none() {
    let mut settings = PluginSettings::default();
    settings.reader_max_file_size_mb = 0;
    settings.reader_job_timeout_secs = 0;
    let unlimited = ReaderLimits::from_settings(&settings);
    assert_eq!(unlimited.max_file_bytes, None);
    assert_eq!(unlimited.timeouts.job, None);
    // An unlimited job budget must not weaken the idle guard.
    assert_eq!(unlimited.timeouts.idle, Duration::from_secs(60));

    settings.reader_max_file_size_mb = 16;
    settings.reader_job_timeout_secs = 120;
    settings.reader_idle_timeout_secs = 15;
    let bounded = ReaderLimits::from_settings(&settings);
    assert_eq!(bounded.max_file_bytes, Some(16 * 1024 * 1024));
    assert_eq!(bounded.timeouts.job, Some(Duration::from_secs(120)));
    assert_eq!(bounded.timeouts.idle, Duration::from_secs(15));
}

#[tokio::test]
async fn unlimited_reader_file_size_sends_the_wire_sentinel() {
    let mut settings = PluginSettings::default();
    settings.reader_max_file_size_mb = 0;
    let workspace = test_workspace_with_settings("require_unlimited_max_bytes", settings);
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "big.jsonl", &"x".repeat(1024));
    let roots = vec![dir_root("sessions", source_root.path())];

    let mut session = open(&workspace, &roots).await.unwrap();
    // The mock worker refuses the read unless `maxBytes` is exactly
    // `Number.MAX_SAFE_INTEGER`, so a successful open proves the sentinel.
    let stream = session.open_read("sessions", "big.jsonl").unwrap();
    assert_eq!(stream.meta().size, 1024);
    drop(stream);
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn configured_reader_file_size_limit_returns_resource_limit() {
    let mut settings = PluginSettings::default();
    settings.reader_max_file_size_mb = 16;
    let workspace = test_workspace_with_settings("normal", settings);
    let source_root = tempfile::tempdir().unwrap();
    let oversized = vec![b'x'; 16 * 1024 * 1024 + 1];
    fs::write(source_root.path().join("too-big.jsonl"), oversized).unwrap();
    let roots = vec![dir_root("sessions", source_root.path())];

    let mut session = open(&workspace, &roots).await.unwrap();
    let error = session.open_read("sessions", "too-big.jsonl").unwrap_err();
    assert_eq!(error.code(), "resource_limit");
    assert!(
        error.message().contains("configured reader limit"),
        "{error}"
    );
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn pinned_byte_limit_rejects_a_file_that_already_started_streaming() {
    let workspace = test_workspace_with_max_file_bytes("normal", Some(4));
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "hello reader");
    let roots = vec![dir_root("sessions", source_root.path())];

    let mut session = open(&workspace, &roots).await.unwrap();
    let error = session.open_read("sessions", "one.jsonl").unwrap_err();
    assert_eq!(error.code(), "resource_limit");
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn job_without_a_total_budget_still_hits_the_idle_timeout() {
    let workspace = test_workspace(
        "hang_discover",
        ReaderTimeouts {
            handshake: Duration::from_secs(2),
            idle: Duration::from_millis(250),
            // No total budget: the idle guard is the only reclaim path.
            job: None,
            terminate: Duration::from_millis(300),
        },
    );
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "one.jsonl", "x");
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    let started = Instant::now();
    let error = session.discover("sessions", &[]).unwrap_err();
    assert_eq!(error.code(), "timeout");
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(session);
    wait_for_no_jobs(&workspace.manager);
}
