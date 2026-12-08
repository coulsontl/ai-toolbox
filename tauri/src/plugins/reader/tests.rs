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
    InstalledPluginRecord, PluginKind, PluginReaderManifest, PluginReaderSupport, PluginSettings,
    ReaderProbeInput,
};

use super::native::NativeSourceReader;
use super::protocol::{decode_response, encode_request, validate_rel_path};
use super::worker::{ReaderLogSink, ReaderTimeouts};
use super::{
    ReaderError, ReaderManager, ReaderRootMode, ReaderRootSpec, SourceReaderSession,
    DEFAULT_MAX_FILE_BYTES, MAX_CHUNK_BYTES, MAX_WIRE_LINE_BYTES, PROTOCOL_VERSION,
};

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
    assert_eq!(DEFAULT_MAX_FILE_BYTES, 64 * 1024 * 1024);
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
    send({ v: 1, id, event: "initialize", protocolVersion: 1, capabilities: ["discover", "stat", "read"] });
    return;
  }

  if (op === "discover") {
    if (MODE === "permission") { sendError(id, "permission_denied", "mock denied"); return; }
    if (MODE === "hang_discover") { return; }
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
    send({ v: 1, id, event: "read_start", size, mtimeNanos: Math.round(stat.mtimeMs * 1e6) });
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
    let mut settings = PluginSettings::default();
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
            kind: PluginKind::Reader,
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
    let manager = Arc::new(ReaderManager::new_with_timeouts(
        db.clone(),
        paths,
        bun,
        log_sink,
        timeouts,
    ));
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
        job: Duration::from_secs(20),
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
async fn abandoning_a_stream_kills_the_worker_and_ends_the_session() {
    let workspace = test_workspace("normal", fast_timeouts());
    let source_root = tempfile::tempdir().unwrap();
    write_file(source_root.path(), "big.jsonl", &"x".repeat(4096));
    let roots = vec![dir_root("sessions", source_root.path())];
    let mut session = open(&workspace, &roots).await.unwrap();

    let mut stream = session.open_read("sessions", "big.jsonl").unwrap();
    let mut first = [0u8; 1];
    stream.read_exact(&mut first).unwrap();
    // Dropping mid-stream must not return the worker to the session: the
    // pending chunk frames would desynchronize the next request.
    drop(stream);
    wait_for_no_jobs(&workspace.manager);
    assert_eq!(workspace.manager.active_job_count(), 0);
    let error = session.discover("sessions", &[]).unwrap_err();
    assert_eq!(error.code(), "worker_crashed");
    assert_eq!(spawn_count(&workspace), 1);
    session.shutdown().unwrap();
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
            job: Duration::from_secs(5),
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
            job: Duration::from_secs(5),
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
            job: Duration::from_secs(60),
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
async fn worker_crash_is_reported_and_collected() {
    let workspace = test_workspace("crash", fast_timeouts());
    let error = open(&workspace, &[]).await.unwrap_err();
    assert_eq!(error.code(), "worker_crashed");
    wait_for_no_jobs(&workspace.manager);
}

#[tokio::test]
async fn probe_handshake_only_does_not_need_a_bound_root() {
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
    static ENV_LOCK: Mutex<()> = Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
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
