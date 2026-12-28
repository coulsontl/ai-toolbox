use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;

use super::message_blocks::{
    message_from_blocks, redacted_thinking_block, text_block, thinking_block, tool_call_block,
    tool_result_block,
};
use super::utils::{
    collect_recent_files_by_modified, extract_text, join_safe_relative, parse_timestamp_to_ms,
    path_basename, read_head_tail_lines, strip_path_prefix, text_contains_query, truncate_summary,
};
use super::{
    assign_missing_message_ids, SessionMessage, SessionMessageBlock, SessionMessageUsage,
    SessionMeta,
};

const PROVIDER_ID: &str = "openclaw";
const SQLITE_SOURCE_PREFIX: &str = "openclaw-sqlite:";
const STORE_FILE: &str = "openclaw-agent.sqlite";
/// How many leading records are read for the title, summary and working directory.
const HEAD_RECORDS: usize = 10;
const TITLE_MAX_CHARS: usize = 80;
/// Upper bound for one decompressed `transcript_events` payload.
const MAX_EVENT_TEXT_BYTES: u64 = 32 * 1024 * 1024;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(500);
const SQLITE_DELETE_UNSUPPORTED: &str = "This OpenClaw session is stored in OpenClaw's SQLite database and cannot be deleted from AI Toolbox. Delete it in OpenClaw so its database and archives stay consistent.";
const SQLITE_EXPORT_UNSUPPORTED: &str = "This OpenClaw session is stored in OpenClaw's SQLite database and cannot be exported from AI Toolbox. Open it in OpenClaw to view or manage the session.";
const ARCHIVED_TRANSCRIPT_TITLE: &str = "Archived transcript";
const ARCHIVED_TRANSCRIPT_NOTICE: &str = "This OpenClaw transcript has been archived to cold storage. Open the session in OpenClaw to view its archived content.";

pub fn scan_sessions(agents_root: &Path) -> Vec<SessionMeta> {
    if !agents_root.exists() {
        return Vec::new();
    }

    let mut sessions = Vec::new();
    let Ok(agent_entries) = std::fs::read_dir(agents_root) else {
        return sessions;
    };

    for agent_entry in agent_entries.flatten() {
        let agent_path = agent_entry.path();
        if !agent_path.is_dir() {
            continue;
        }

        // Current OpenClaw keeps live sessions in one SQLite store per agent;
        // JSONL transcripts only remain on older installs.
        let db_path = agent_store_path(&agent_path);
        let mut store_ids = HashSet::new();
        if db_path.is_file() {
            if let Ok(conn) = open_store(&db_path) {
                if let Ok(stored) = scan_sqlite(&conn, &db_path) {
                    store_ids.extend(stored.iter().map(|meta| meta.session_id.clone()));
                    sessions.extend(stored);
                }
            }
        }

        let sessions_dir = agent_path.join("sessions");
        if !sessions_dir.is_dir() {
            continue;
        }
        let display_names = load_display_names(&sessions_dir);
        let Ok(session_entries) = std::fs::read_dir(&sessions_dir) else {
            continue;
        };
        for entry in session_entries.flatten() {
            let path = entry.path();
            if !is_session_file(&path) {
                continue;
            }
            if let Some(meta) = parse_session(&path, Some(&display_names)) {
                // The store is the live copy of a session present in both.
                if !store_ids.contains(&meta.session_id) {
                    sessions.push(meta);
                }
            }
        }
    }

    sessions
}

pub fn scan_recent_sessions(agents_root: &Path, limit: usize) -> Vec<SessionMeta> {
    if limit == 0 || !agents_root.exists() {
        return Vec::new();
    }

    let mut sessions = Vec::new();
    let mut store_ids_by_agent: HashMap<String, HashSet<String>> = HashMap::new();

    if let Ok(agent_entries) = std::fs::read_dir(agents_root) {
        for agent_entry in agent_entries.flatten() {
            let agent_path = agent_entry.path();
            if !agent_path.is_dir() {
                continue;
            }
            let db_path = agent_store_path(&agent_path);
            if !db_path.is_file() {
                continue;
            }
            let Ok(conn) = open_store(&db_path) else {
                continue;
            };
            let Ok(stored) = scan_sqlite(&conn, &db_path) else {
                continue;
            };
            if let Some(agent_id) = agent_path.file_name().and_then(|name| name.to_str()) {
                store_ids_by_agent.insert(
                    agent_id.to_string(),
                    stored
                        .iter()
                        .map(|meta| meta.session_id.clone())
                        .collect(),
                );
            }
            sessions.extend(stored);
        }
    }

    let files =
        collect_recent_files_by_modified(agents_root, limit.saturating_mul(3).max(limit), |path| {
            is_session_file_under_agents_root(path, agents_root)
        });
    for path in files {
        let agent_id = path
            .parent()
            .and_then(Path::parent)
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str());
        let display_names = path
            .parent()
            .map(load_display_names)
            .unwrap_or_default();
        let Some(meta) = parse_session(&path, Some(&display_names)) else {
            continue;
        };
        let overridden_by_store = agent_id
            .and_then(|id| store_ids_by_agent.get(id))
            .is_some_and(|ids| ids.contains(&meta.session_id));
        if !overridden_by_store {
            sessions.push(meta);
        }
    }

    sessions.sort_by(|left, right| {
        let left_ts = left.last_active_at.or(left.created_at).unwrap_or(0);
        let right_ts = right.last_active_at.or(right.created_at).unwrap_or(0);
        right_ts.cmp(&left_ts)
    });
    sessions.truncate(limit);
    sessions
}

pub fn load_messages(source: &str) -> Result<Vec<SessionMessage>, String> {
    if let Some((db_path, session_id)) = parse_sqlite_source(source) {
        let conn = open_store(&db_path).map_err(|error| {
            format!(
                "Failed to open OpenClaw SQLite store {}: {error}",
                db_path.display()
            )
        })?;
        let mut messages = transcript_from_store(&conn, &session_id).map_err(|error| {
            format!("Failed to read OpenClaw transcript events for {session_id}: {error}")
        })?;
        assign_missing_message_ids(&mut messages, PROVIDER_ID);
        return Ok(messages);
    }
    if is_sqlite_source(source) {
        return Err(format!("Invalid OpenClaw SQLite session source: {source}"));
    }

    load_jsonl_messages(Path::new(source))
}

fn load_jsonl_messages(path: &Path) -> Result<Vec<SessionMessage>, String> {
    let file = File::open(path).map_err(|error| format!("Failed to open session file: {error}"))?;
    let reader = BufReader::new(file);
    let mut messages = Vec::new();

    for line in reader.lines() {
        let line = match line {
            Ok(value) => value,
            Err(_) => continue,
        };
        let value: Value = match serde_json::from_str(&line) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        if let Some(message) = event_to_message(&value) {
            messages.push(message);
        }
    }

    assign_missing_message_ids(&mut messages, PROVIDER_ID);
    Ok(messages)
}

pub fn scan_messages_for_query(source: &str, query_lower: &str) -> Result<bool, String> {
    if let Some((db_path, session_id)) = parse_sqlite_source(source) {
        let conn = open_store(&db_path).map_err(|error| {
            format!(
                "Failed to open OpenClaw SQLite store {}: {error}",
                db_path.display()
            )
        })?;
        let messages = transcript_from_store(&conn, &session_id).map_err(|error| {
            format!("Failed to read OpenClaw transcript events for {session_id}: {error}")
        })?;
        return Ok(messages
            .iter()
            .any(|message| text_contains_query(&message.content, query_lower)));
    }
    if is_sqlite_source(source) {
        return Err(format!("Invalid OpenClaw SQLite session source: {source}"));
    }

    let file = File::open(Path::new(source))
        .map_err(|error| format!("Failed to open session file: {error}"))?;
    let reader = BufReader::new(file);

    for line in reader.lines() {
        let line = match line {
            Ok(value) => value,
            Err(_) => continue,
        };
        let value: Value = match serde_json::from_str(&line) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        if let Some(message) = event_to_message(&value) {
            if text_contains_query(&message.content, query_lower) {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

pub fn delete_session(source: &str) -> Result<(), String> {
    if is_sqlite_source(source) {
        return Err(SQLITE_DELETE_UNSUPPORTED.to_string());
    }
    let path = Path::new(source);

    let session_id = parse_session(path, None)
        .map(|session| session.session_id)
        .or_else(|| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(|value| value.to_string())
        })
        .ok_or_else(|| {
            format!(
                "Failed to determine OpenClaw session id from {}",
                path.display()
            )
        })?;
    let sessions_dir = path.parent().ok_or_else(|| {
        format!(
            "Failed to determine OpenClaw sessions directory for {}",
            path.display()
        )
    })?;

    std::fs::remove_file(path)
        .map_err(|error| format!("Failed to delete session file {}: {error}", path.display()))?;
    remove_session_store_entry(sessions_dir, &session_id, path)
}

pub fn export_native_snapshot(agents_root: &Path, source_path: &str) -> Result<Value, String> {
    if is_sqlite_source(source_path) {
        return Err(SQLITE_EXPORT_UNSUPPORTED.to_string());
    }
    let session_path = Path::new(source_path);
    let relative_session_path = strip_path_prefix(agents_root, session_path).ok_or_else(|| {
        format!(
            "Session path {} is outside OpenClaw agents root {}",
            session_path.display(),
            agents_root.display()
        )
    })?;
    let session_file_content = std::fs::read_to_string(session_path).map_err(|error| {
        format!(
            "Failed to read OpenClaw session file {}: {error}",
            session_path.display()
        )
    })?;
    let agent_id = session_path
        .parent()
        .and_then(Path::parent)
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            format!(
                "Failed to determine OpenClaw agent id from {}",
                session_path.display()
            )
        })?;
    let session_id = parse_session(session_path, None)
        .map(|session| session.session_id)
        .or_else(|| {
            session_path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(|value| value.to_string())
        })
        .ok_or_else(|| {
            format!(
                "Failed to determine OpenClaw session id from {}",
                session_path.display()
            )
        })?;
    let (session_key, session_store_entry) =
        read_session_store_entry(agents_root, agent_id, &session_id, session_path)?;

    Ok(serde_json::json!({
        "agentId": agent_id,
        "relativeSessionPath": relative_session_path,
        "sessionFileContent": session_file_content,
        "sessionKey": session_key,
        "sessionStoreEntry": session_store_entry,
    }))
}

pub fn import_native_snapshot(
    agents_root: &Path,
    session_id: &str,
    snapshot: &Value,
) -> Result<PathBuf, String> {
    let relative_session_path = snapshot
        .get("relativeSessionPath")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "OpenClaw snapshot missing relativeSessionPath".to_string())?;
    let session_file_content = snapshot
        .get("sessionFileContent")
        .and_then(Value::as_str)
        .ok_or_else(|| "OpenClaw snapshot missing sessionFileContent".to_string())?;
    let agent_id = snapshot
        .get("agentId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "OpenClaw snapshot missing agentId".to_string())?;
    let session_key = snapshot
        .get("sessionKey")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "OpenClaw snapshot missing sessionKey".to_string())?;

    let target_path = join_safe_relative(agents_root, relative_session_path)?;
    if target_path.exists() {
        return Err(format!(
            "OpenClaw session file already exists: {}",
            target_path.display()
        ));
    }

    let parent_dir = target_path.parent().ok_or_else(|| {
        format!(
            "Failed to determine OpenClaw session parent directory for {}",
            target_path.display()
        )
    })?;
    std::fs::create_dir_all(parent_dir).map_err(|error| {
        format!(
            "Failed to create OpenClaw session directory {}: {error}",
            parent_dir.display()
        )
    })?;
    std::fs::write(&target_path, session_file_content).map_err(|error| {
        format!(
            "Failed to write OpenClaw session file {}: {error}",
            target_path.display()
        )
    })?;

    upsert_session_store_entry(
        agents_root,
        agent_id,
        session_key,
        session_id,
        &target_path,
        snapshot.get("sessionStoreEntry"),
    )?;

    Ok(target_path)
}

fn agent_store_path(agent_path: &Path) -> PathBuf {
    agent_path.join("agent").join(STORE_FILE)
}

fn open_store(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = connection.busy_timeout(SQLITE_BUSY_TIMEOUT);
    Ok(connection)
}

fn scan_sqlite(conn: &Connection, db_path: &Path) -> rusqlite::Result<Vec<SessionMeta>> {
    // A session key keeps its earlier windows after a reset. The node's names and
    // activity describe the current window only, so earlier ones use their own.
    let mut query = conn.prepare(
        "SELECT w.session_id,
                CASE WHEN n.current_session_id = w.session_id
                     THEN COALESCE(NULLIF(TRIM(n.label), ''), NULLIF(TRIM(n.display_name), ''))
                END,
                NULLIF(TRIM(w.display_name), ''),
                CASE WHEN n.current_session_id = w.session_id THEN n.last_activity_at END,
                w.created_at, w.updated_at
         FROM session_windows w
         LEFT JOIN session_nodes n ON n.session_key = w.session_key
         WHERE EXISTS (SELECT 1 FROM transcript_events e WHERE e.session_id = w.session_id)",
    )?;
    let mut head_query = conn.prepare(
        "SELECT event_json, event_zstd FROM transcript_events
         WHERE session_id = ?1 ORDER BY seq LIMIT ?2",
    )?;

    let mut sessions = Vec::new();
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let session_id: String = row.get(0)?;
        let node_name: Option<String> = row.get(1)?;
        let window_name: Option<String> = row.get(2)?;
        let last_activity_at: Option<i64> = row.get(3)?;
        let window_created_at: Option<i64> = row.get(4)?;
        let window_updated_at: Option<i64> = row.get(5)?;

        let mut head = SessionHead::default();
        let mut events = head_query.query(rusqlite::params![session_id, HEAD_RECORDS as i64])?;
        while let Some(event) = events.next()? {
            if let StoredEvent::Record(value) = StoredEvent::decode(event.get(0)?, event.get(1)?) {
                head.push(&value);
            }
        }

        let name = node_name.or(window_name);
        let source_path = format!("{SQLITE_SOURCE_PREFIX}{}:{session_id}", db_path.display());
        sessions.push(SessionMeta {
            provider_id: PROVIDER_ID.to_string(),
            session_id,
            title: head.title(name.as_deref()),
            summary: head.summary(),
            project_dir: head.cwd,
            created_at: head.created_at.or(window_created_at),
            last_active_at: last_activity_at.or(window_updated_at).or(window_created_at),
            source_path,
            resume_command: None,
            runtime_source: None,
            runtime_distro: None,
        });
    }
    Ok(sessions)
}

fn is_sqlite_source(source: &str) -> bool {
    source.starts_with(SQLITE_SOURCE_PREFIX)
}

/// Parse a SQLite source reference in the format `openclaw-sqlite:<db_path>:<session_id>`.
///
/// Splits on the last `:` because the database path may contain colons (e.g. Windows drive letters).
fn parse_sqlite_source(source: &str) -> Option<(PathBuf, String)> {
    let (db_path, session_id) = source.strip_prefix(SQLITE_SOURCE_PREFIX)?.rsplit_once(':')?;
    if db_path.is_empty() || session_id.is_empty() {
        return None;
    }
    Some((PathBuf::from(db_path), session_id.to_string()))
}

/// One `transcript_events` row.
enum StoredEvent {
    Record(Value),
    /// Cold storage moved the payload to an archive file and left an index row behind.
    Archived,
    Unreadable,
}

impl StoredEvent {
    fn decode(json: Option<String>, zstd: Option<Vec<u8>>) -> Self {
        if json.is_none() && zstd.is_none() {
            return Self::Archived;
        }
        event_text(json, zstd)
            .and_then(|text| serde_json::from_str(&text).ok())
            .map_or(Self::Unreadable, Self::Record)
    }
}

/// OpenClaw stores an event either as plain JSON or zstd-compressed.
fn event_text(json: Option<String>, zstd: Option<Vec<u8>>) -> Option<String> {
    if json.is_some() {
        return json;
    }
    let mut text = String::new();
    zstd::stream::read::Decoder::new(zstd?.as_slice())
        .ok()?
        .take(MAX_EVENT_TEXT_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn transcript_from_store(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Vec<SessionMessage>> {
    // The active index leaves out rewound branches. Stores without one keep every event.
    let sql = if has_active_index(conn, session_id)? {
        "SELECT e.event_json, e.event_zstd
         FROM session_transcript_active_events a
         JOIN transcript_events e ON e.session_id = a.session_id AND e.seq = a.event_seq
         WHERE a.session_id = ?1
         ORDER BY a.active_position"
    } else {
        "SELECT event_json, event_zstd
         FROM transcript_events
         WHERE session_id = ?1
         ORDER BY seq"
    };
    let mut query = conn.prepare(sql)?;
    let mut rows = query.query([session_id])?;

    let mut messages = Vec::new();
    let mut archived = false;
    while let Some(row) = rows.next()? {
        match StoredEvent::decode(row.get(0)?, row.get(1)?) {
            StoredEvent::Record(value) => {
                if let Some(message) = event_to_message(&value) {
                    messages.push(message);
                }
            }
            StoredEvent::Archived if !archived => {
                archived = true;
                messages.push(archived_transcript_message());
            }
            StoredEvent::Archived | StoredEvent::Unreadable => {}
        }
    }
    Ok(messages)
}

fn has_active_index(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    let table = conn
        .query_row(
            "SELECT 1 FROM sqlite_master
             WHERE type = 'table' AND name = 'session_transcript_active_events'",
            [],
            |_| Ok(()),
        )
        .optional()?;
    if table.is_none() {
        return Ok(false);
    }
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM session_transcript_active_events WHERE session_id = ?1)",
        [session_id],
        |row| row.get(0),
    )
}

fn archived_transcript_message() -> SessionMessage {
    message_from_blocks(
        "system",
        None,
        vec![system_block(
            ARCHIVED_TRANSCRIPT_TITLE,
            ARCHIVED_TRANSCRIPT_NOTICE,
        )],
    )
}

/// Strip trailing `\n[message_id: ...]` metadata injected by OpenClaw gateway.
fn strip_message_id_suffix(text: &str) -> &str {
    if let Some(pos) = text.rfind("\n[message_id:") {
        text[..pos].trim_end()
    } else {
        text
    }
}

/// Generated names flatten the same metadata onto one line and may cut it short.
fn strip_message_id_from_name(name: &str) -> &str {
    name.rfind(" [message_id:")
        .map_or(name, |pos| name[..pos].trim_end())
}

/// Metadata taken from the first records of a transcript, whichever store they come from.
#[derive(Default)]
struct SessionHead {
    session_id: Option<String>,
    cwd: Option<String>,
    created_at: Option<i64>,
    first_message: Option<String>,
    first_user_message: Option<String>,
}

impl SessionHead {
    fn push(&mut self, value: &Value) {
        if self.created_at.is_none() {
            self.created_at = value.get("timestamp").and_then(parse_timestamp_to_ms);
        }

        match value.get("type").and_then(Value::as_str) {
            Some("session") => {
                let text = |key| value.get(key).and_then(Value::as_str).map(str::to_string);
                if self.session_id.is_none() {
                    self.session_id = text("id");
                }
                if self.cwd.is_none() {
                    self.cwd = text("cwd");
                }
            }
            Some("message") => {
                let Some(message) = value.get("message") else {
                    return;
                };
                let text = message.get("content").map(extract_text).unwrap_or_default();
                let cleaned = strip_message_id_suffix(&text).trim();
                if cleaned.is_empty() {
                    return;
                }
                if self.first_user_message.is_none()
                    && message.get("role").and_then(Value::as_str) == Some("user")
                {
                    self.first_user_message = Some(cleaned.to_string());
                }
                if self.first_message.is_none() {
                    self.first_message = Some(cleaned.to_string());
                }
            }
            _ => {}
        }
    }

    /// Name given by OpenClaw > first user message > directory name
    fn title(&self, name: Option<&str>) -> Option<String> {
        name.map(strip_message_id_from_name)
            .filter(|name| !name.is_empty())
            .or(self.first_user_message.as_deref())
            .map(|text| truncate_summary(text, TITLE_MAX_CHARS))
            .or_else(|| self.cwd.as_deref().and_then(path_basename))
    }

    fn summary(&self) -> Option<String> {
        self.first_message
            .as_deref()
            .map(|text| truncate_summary(text, 160))
    }
}

fn parse_session(
    path: &Path,
    display_names: Option<&HashMap<String, String>>,
) -> Option<SessionMeta> {
    let (head_lines, tail) = read_head_tail_lines(path, HEAD_RECORDS, 30).ok()?;

    let mut head = SessionHead::default();
    for line in &head_lines {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            head.push(&value);
        }
    }

    // Extract last_active_at from tail lines (reverse order)
    let mut last_active_at: Option<i64> = None;
    for line in tail.iter().rev() {
        let value: Value = match serde_json::from_str(line) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        if let Some(timestamp) = value.get("timestamp").and_then(parse_timestamp_to_ms) {
            last_active_at = Some(timestamp);
            break;
        }
    }

    let session_id = head.session_id.clone().or_else(|| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .map(|value| value.to_string())
    })?;
    let display_name = display_names
        .and_then(|names| names.get(&session_id))
        .map(String::as_str);

    Some(SessionMeta {
        provider_id: PROVIDER_ID.to_string(),
        session_id,
        title: head.title(display_name),
        summary: head.summary(),
        project_dir: head.cwd,
        created_at: head.created_at,
        last_active_at,
        source_path: path.to_string_lossy().to_string(),
        resume_command: None,
        runtime_source: None,
        runtime_distro: None,
    })
}

/// Read `sessions.json` index and build a sessionId → displayName lookup map.
fn load_display_names(sessions_dir: &Path) -> HashMap<String, String> {
    let Ok(content) = std::fs::read_to_string(sessions_dir.join("sessions.json")) else {
        return HashMap::new();
    };
    let Ok(Value::Object(index)) = serde_json::from_str::<Value>(&content) else {
        return HashMap::new();
    };

    let mut names = HashMap::new();
    for entry in index.values() {
        if let (Some(id), Some(name)) = (
            entry.get("sessionId").and_then(Value::as_str),
            entry.get("displayName").and_then(Value::as_str),
        ) {
            if !name.is_empty() {
                names.insert(id.to_string(), name.to_string());
            }
        }
    }
    names
}

fn event_to_message(value: &Value) -> Option<SessionMessage> {
    let entry_type = value.get("type").and_then(Value::as_str).unwrap_or("");
    let entry_ts = value.get("timestamp").and_then(parse_timestamp_to_ms);
    let mut message = match entry_type {
        "message" => message_from_agent_message(value, entry_ts)?,
        "model_change" => {
            let model = value.get("modelId").and_then(Value::as_str).unwrap_or("");
            let text = match value.get("provider").and_then(Value::as_str) {
                Some(provider) if !provider.is_empty() && !model.is_empty() => {
                    format!("{provider}/{model}")
                }
                _ => model.to_string(),
            };
            if text.trim().is_empty() {
                return None;
            }
            message_from_blocks(
                "system",
                entry_ts,
                vec![system_block("Model changed", text)],
            )
        }
        "thinking_level_change" => {
            let level = value
                .get("thinkingLevel")
                .and_then(Value::as_str)
                .unwrap_or("");
            if level.trim().is_empty() {
                return None;
            }
            message_from_blocks(
                "system",
                entry_ts,
                vec![system_block("Thinking level changed", level)],
            )
        }
        "compaction" | "branch_summary" => {
            let summary = value.get("summary").and_then(Value::as_str)?;
            if summary.trim().is_empty() {
                return None;
            }
            let title = if entry_type == "compaction" {
                "Compaction summary"
            } else {
                "Branch summary"
            };
            message_from_blocks("system", entry_ts, vec![summary_block(title, summary)])
        }
        "custom_message" if value.get("display").and_then(Value::as_bool) != Some(false) => {
            let text = value.get("content").map(extract_text).unwrap_or_default();
            if text.trim().is_empty() {
                return None;
            }
            message_from_blocks("system", entry_ts, vec![text_block(text)])
        }
        _ => return None,
    };
    if message.blocks.is_empty() {
        return None;
    }
    message.id = value.get("id").and_then(Value::as_str).map(str::to_string);
    message.parent_id = value
        .get("parentId")
        .and_then(Value::as_str)
        .map(str::to_string);
    message.message_type = Some(entry_type.to_string());
    Some(message)
}

fn message_from_agent_message(value: &Value, entry_ts: Option<i64>) -> Option<SessionMessage> {
    let message = value.get("message")?;
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let ts = message
        .get("timestamp")
        .and_then(parse_timestamp_to_ms)
        .or(entry_ts);

    let mut result = match role {
        "assistant" => assistant_message(message, ts),
        "toolResult" => tool_result_message(message, ts),
        "bashExecution" => bash_execution_message(message, ts),
        "branchSummary" | "compactionSummary" => summary_message(role, message, ts),
        "user" => message_from_blocks("user", ts, content_blocks(message.get("content"))),
        other => {
            let text = message.get("content").map(extract_text).unwrap_or_default();
            if text.trim().is_empty() {
                return None;
            }
            message_from_blocks(other, ts, vec![text_block(text)])
        }
    };
    if result.blocks.is_empty() {
        return None;
    }

    result.model = message
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .map(str::to_string);
    result.usage = message.get("usage").and_then(open_claw_usage_from_value);
    result.cost_usd = message
        .get("usage")
        .and_then(|usage| usage.pointer("/cost/total"))
        .and_then(Value::as_f64)
        .filter(|cost| *cost > 0.0);
    Some(result)
}

fn content_blocks(content: Option<&Value>) -> Vec<SessionMessageBlock> {
    match content {
        Some(Value::String(text)) if !text.trim().is_empty() => vec![text_block(text.clone())],
        Some(Value::Array(items)) => items.iter().filter_map(content_item_block).collect(),
        Some(Value::Object(map)) => map
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(|text| vec![text_block(text.to_string())])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn content_item_block(item: &Value) -> Option<SessionMessageBlock> {
    match item.get("type").and_then(Value::as_str).unwrap_or("") {
        "text" => item
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(|text| text_block(text.to_string())),
        "thinking" => {
            if let Some(text) = item
                .get("thinking")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
            {
                return Some(thinking_block(text.to_string()));
            }
            item.get("thinkingSignature")
                .is_some()
                .then(|| redacted_thinking_block("Reasoning content is hidden."))
        }
        "image" => {
            let media_type = item
                .get("mimeType")
                .or_else(|| item.get("mediaType"))
                .and_then(Value::as_str)
                .unwrap_or("image");
            Some(text_block(format!("[Image: {media_type}]")))
        }
        "toolCall" => {
            let tool_id = item.get("id").and_then(Value::as_str).map(str::to_string);
            let tool_name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let input = item
                .get("arguments")
                .filter(|arguments| !arguments.is_null())
                .cloned();
            Some(tool_call_block(tool_id, tool_name, input))
        }
        _ => {
            let text = extract_text(item);
            (!text.trim().is_empty()).then(|| text_block(text))
        }
    }
}

fn assistant_message(message: &Value, ts: Option<i64>) -> SessionMessage {
    let mut blocks = content_blocks(message.get("content"));
    match message.get("stopReason").and_then(Value::as_str) {
        Some("aborted") => {
            blocks.push(system_block("Aborted", "The response was aborted."));
        }
        Some("length") => {
            blocks.push(system_block(
                "Truncated",
                "The response reached the output length limit.",
            ));
        }
        Some("error") => {
            let detail = message
                .get("errorMessage")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .unwrap_or("The model returned an error.");
            blocks.push(system_block("Error", detail));
        }
        _ => {}
    }
    message_from_blocks("assistant", ts, blocks)
}

fn tool_result_message(message: &Value, ts: Option<i64>) -> SessionMessage {
    let tool_id = message
        .get("toolCallId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let tool_name = message
        .get("toolName")
        .and_then(Value::as_str)
        .map(str::to_string);
    let content = message.get("content");
    let output = match content {
        Some(Value::String(text)) if text.is_empty() => None,
        Some(Value::Array(items)) if items.is_empty() => None,
        Some(value) => {
            let text = content_display_text(Some(value));
            if text.trim().is_empty() {
                Some(value.clone())
            } else {
                Some(Value::String(text))
            }
        }
        None => None,
    };
    let is_error = message.get("isError").and_then(Value::as_bool);
    message_from_blocks(
        "tool",
        ts,
        vec![tool_result_block(tool_id, tool_name, output, is_error)],
    )
}

fn bash_execution_message(message: &Value, ts: Option<i64>) -> SessionMessage {
    let command = message
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let output = message
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let exit_code = message.get("exitCode").and_then(Value::as_i64);
    let cancelled = message.get("cancelled").and_then(Value::as_bool) == Some(true);
    let is_error = cancelled || exit_code.is_some_and(|code| code != 0);

    let mut payload = serde_json::Map::new();
    payload.insert("command".to_string(), Value::String(command.to_string()));
    payload.insert("output".to_string(), Value::String(output.to_string()));
    if let Some(code) = exit_code {
        payload.insert("exitCode".to_string(), Value::from(code));
    }
    if cancelled {
        payload.insert("cancelled".to_string(), Value::Bool(true));
    }

    message_from_blocks(
        "user",
        ts,
        vec![tool_result_block(
            None,
            Some("bash".to_string()),
            Some(Value::Object(payload)),
            Some(is_error),
        )],
    )
}

fn summary_message(role: &str, message: &Value, ts: Option<i64>) -> SessionMessage {
    let text = message
        .get("summary")
        .and_then(Value::as_str)
        .or_else(|| message.get("content").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let title = if role == "compactionSummary" {
        "Compaction summary"
    } else {
        "Branch summary"
    };
    message_from_blocks("system", ts, vec![summary_block(title, text)])
}

fn content_display_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => item.get("text").and_then(Value::as_str).map(str::to_string),
                "thinking" => item
                    .get("thinking")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                "toolCall" => item
                    .get("name")
                    .and_then(Value::as_str)
                    .map(|name| format!("[Tool: {name}]")),
                "image" => {
                    let media_type = item
                        .get("mimeType")
                        .or_else(|| item.get("mediaType"))
                        .and_then(Value::as_str)
                        .unwrap_or("image");
                    Some(format!("[Image: {media_type}]"))
                }
                _ => {
                    let text = extract_text(item);
                    (!text.trim().is_empty()).then_some(text)
                }
            })
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Object(map)) => map
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn open_claw_usage_from_value(value: &Value) -> Option<SessionMessageUsage> {
    let number = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            let field = value.get(*key)?;
            field
                .as_i64()
                .or_else(|| field.as_u64().and_then(|number| i64::try_from(number).ok()))
        })
    };
    let usage = SessionMessageUsage {
        input_tokens: number(&["input", "inputTokens", "input_tokens"]),
        output_tokens: number(&["output", "outputTokens", "output_tokens"]),
        cache_creation_input_tokens: number(&[
            "cacheWrite",
            "cacheCreationInputTokens",
            "cache_creation_input_tokens",
        ]),
        cache_read_input_tokens: number(&[
            "cacheRead",
            "cacheReadInputTokens",
            "cache_read_input_tokens",
        ]),
    };
    if usage.input_tokens.is_none()
        && usage.output_tokens.is_none()
        && usage.cache_creation_input_tokens.is_none()
        && usage.cache_read_input_tokens.is_none()
    {
        None
    } else {
        Some(usage)
    }
}

fn system_block(title: &str, text: impl Into<String>) -> SessionMessageBlock {
    SessionMessageBlock {
        kind: "system".to_string(),
        text: Some(text.into()),
        title: Some(title.to_string()),
        variant: None,
        language: None,
        tool_id: None,
        tool_name: None,
        normalized_tool_name: None,
        status: None,
        is_error: None,
        input: None,
        output: None,
        metadata: None,
    }
}

fn summary_block(title: &str, text: impl Into<String>) -> SessionMessageBlock {
    SessionMessageBlock {
        kind: "summary".to_string(),
        text: Some(text.into()),
        title: Some(title.to_string()),
        variant: None,
        language: None,
        tool_id: None,
        tool_name: None,
        normalized_tool_name: None,
        status: None,
        is_error: None,
        input: None,
        output: None,
        metadata: None,
    }
}

fn is_session_file(path: &Path) -> bool {
    if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        return false;
    }

    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name != "sessions.json" && !name.contains(".jsonl.deleted."))
        .unwrap_or(false)
}

fn is_session_file_under_agents_root(path: &Path, agents_root: &Path) -> bool {
    if !is_session_file(path) {
        return false;
    }

    path.parent()
        .filter(|sessions_dir| {
            sessions_dir.file_name().and_then(|name| name.to_str()) == Some("sessions")
        })
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(|root| root == agents_root)
        .unwrap_or(false)
}

fn read_session_store_entry(
    agents_root: &Path,
    agent_id: &str,
    session_id: &str,
    session_path: &Path,
) -> Result<(String, Value), String> {
    let store_path = agents_root
        .join(agent_id)
        .join("sessions")
        .join("sessions.json");
    if !store_path.exists() {
        return Ok((
            format!("agent:{agent_id}:{session_id}"),
            serde_json::json!({
                "sessionId": session_id,
                "updatedAt": chrono::Utc::now().timestamp_millis(),
                "sessionFile": session_path.to_string_lossy().to_string(),
            }),
        ));
    }

    let data = std::fs::read_to_string(&store_path).map_err(|error| {
        format!(
            "Failed to read OpenClaw session store {}: {error}",
            store_path.display()
        )
    })?;
    let store_value: Value = serde_json::from_str(&data).map_err(|error| {
        format!(
            "Failed to parse OpenClaw session store {}: {error}",
            store_path.display()
        )
    })?;
    let store_map = store_value.as_object().ok_or_else(|| {
        format!(
            "Invalid OpenClaw session store structure: {}",
            store_path.display()
        )
    })?;

    let session_path_display = session_path.to_string_lossy().to_string();
    if let Some((key, entry)) = store_map.iter().find(|(_, entry)| {
        entry
            .get("sessionId")
            .and_then(Value::as_str)
            .map(|value| value == session_id)
            .unwrap_or(false)
            || entry
                .get("sessionFile")
                .and_then(Value::as_str)
                .map(|value| value == session_path_display)
                .unwrap_or(false)
    }) {
        return Ok((key.clone(), entry.clone()));
    }

    Ok((
        format!("agent:{agent_id}:{session_id}"),
        serde_json::json!({
            "sessionId": session_id,
            "updatedAt": chrono::Utc::now().timestamp_millis(),
            "sessionFile": session_path_display,
        }),
    ))
}

fn upsert_session_store_entry(
    agents_root: &Path,
    agent_id: &str,
    session_key: &str,
    session_id: &str,
    target_path: &Path,
    existing_entry: Option<&Value>,
) -> Result<(), String> {
    let sessions_dir = agents_root.join(agent_id).join("sessions");
    std::fs::create_dir_all(&sessions_dir).map_err(|error| {
        format!(
            "Failed to create OpenClaw sessions directory {}: {error}",
            sessions_dir.display()
        )
    })?;
    let store_path = sessions_dir.join("sessions.json");
    let mut store_value = if store_path.exists() {
        let data = std::fs::read_to_string(&store_path).map_err(|error| {
            format!(
                "Failed to read OpenClaw session store {}: {error}",
                store_path.display()
            )
        })?;
        serde_json::from_str::<Value>(&data).unwrap_or_else(|_| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };

    if !store_value.is_object() {
        store_value = serde_json::json!({});
    }

    let store_map = store_value.as_object_mut().ok_or_else(|| {
        format!(
            "Invalid OpenClaw session store structure: {}",
            store_path.display()
        )
    })?;
    if let Some(existing_key_entry) = store_map.get(session_key) {
        let existing_session_id = existing_key_entry
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !existing_session_id.is_empty() && existing_session_id != session_id {
            return Err(format!(
                "OpenClaw session key {} is already bound to session {}",
                session_key, existing_session_id
            ));
        }
    }

    let mut next_entry = existing_entry
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if !next_entry.is_object() {
        next_entry = serde_json::json!({});
    }
    let entry_map = next_entry
        .as_object_mut()
        .ok_or_else(|| "Invalid OpenClaw session store entry".to_string())?;
    entry_map.insert(
        "sessionId".to_string(),
        Value::String(session_id.to_string()),
    );
    entry_map.insert(
        "updatedAt".to_string(),
        Value::Number(serde_json::Number::from(
            chrono::Utc::now().timestamp_millis(),
        )),
    );
    entry_map.insert(
        "sessionFile".to_string(),
        Value::String(target_path.to_string_lossy().to_string()),
    );

    store_map.insert(session_key.to_string(), next_entry);

    let serialized = serde_json::to_string_pretty(&store_value).map_err(|error| {
        format!(
            "Failed to serialize OpenClaw session store {}: {error}",
            store_path.display()
        )
    })?;
    std::fs::write(&store_path, serialized).map_err(|error| {
        format!(
            "Failed to write OpenClaw session store {}: {error}",
            store_path.display()
        )
    })?;

    Ok(())
}

fn remove_session_store_entry(
    sessions_dir: &Path,
    session_id: &str,
    session_path: &Path,
) -> Result<(), String> {
    let store_path = sessions_dir.join("sessions.json");
    if !store_path.exists() {
        return Ok(());
    }

    let data = std::fs::read_to_string(&store_path).map_err(|error| {
        format!(
            "Failed to read OpenClaw session store {}: {error}",
            store_path.display()
        )
    })?;
    let mut store_value =
        serde_json::from_str::<Value>(&data).unwrap_or_else(|_| serde_json::json!({}));
    let Some(store_map) = store_value.as_object_mut() else {
        return Ok(());
    };

    let session_path_display = session_path.to_string_lossy().to_string();
    store_map.retain(|_, entry| {
        let same_session_id = entry
            .get("sessionId")
            .and_then(Value::as_str)
            .map(|value| value == session_id)
            .unwrap_or(false);
        let same_session_file = entry
            .get("sessionFile")
            .and_then(Value::as_str)
            .map(|value| value == session_path_display)
            .unwrap_or(false);
        !(same_session_id || same_session_file)
    });

    let serialized = serde_json::to_string_pretty(&store_value).map_err(|error| {
        format!(
            "Failed to serialize OpenClaw session store {}: {error}",
            store_path.display()
        )
    })?;
    std::fs::write(&store_path, serialized).map_err(|error| {
        format!(
            "Failed to write OpenClaw session store {}: {error}",
            store_path.display()
        )
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use std::fs;
    use std::path::{Path, PathBuf};

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ai-toolbox-openclaw-session-{label}-{}",
                uuid::Uuid::new_v4().simple()
            ));
            fs::create_dir_all(&path).expect("failed to create test directory");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    const OPENCLAW_TEST_SCHEMA: &str = "
        CREATE TABLE session_nodes (
            session_key TEXT NOT NULL PRIMARY KEY,
            current_session_id TEXT NOT NULL,
            label TEXT,
            display_name TEXT,
            created_at INTEGER,
            last_activity_at INTEGER
        );
        CREATE TABLE session_windows (
            session_id TEXT NOT NULL PRIMARY KEY,
            session_key TEXT NOT NULL,
            display_name TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE transcript_events (
            session_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            event_json TEXT,
            event_zstd BLOB,
            navigation_json TEXT,
            PRIMARY KEY (session_id, seq),
            CHECK (event_json IS NULL OR event_zstd IS NULL),
            CHECK (event_json IS NOT NULL OR navigation_json IS NOT NULL)
        );
        CREATE TABLE session_transcript_active_events (
            session_id TEXT NOT NULL,
            active_position INTEGER NOT NULL,
            event_seq INTEGER NOT NULL,
            PRIMARY KEY (session_id, active_position)
        );
    ";

    fn create_agent_store(agents_root: &Path, agent: &str) -> (PathBuf, Connection) {
        let dir = agents_root.join(agent).join("agent");
        fs::create_dir_all(&dir).expect("failed to create agent dir");
        let path = dir.join(STORE_FILE);
        let conn = Connection::open(&path).expect("failed to open store");
        conn.execute_batch(OPENCLAW_TEST_SCHEMA)
            .expect("failed to create schema");
        (path, conn)
    }

    fn insert_window(
        conn: &Connection,
        id: &str,
        key: &str,
        name: Option<&str>,
        created_at: i64,
        updated_at: i64,
    ) {
        conn.execute(
            "INSERT INTO session_windows VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, key, name, created_at, updated_at],
        )
        .expect("failed to insert window");
    }

    fn message_event(role: &str, text: &str) -> Value {
        json!({
            "type": "message",
            "message": { "role": role, "content": [{ "type": "text", "text": text }] },
        })
    }

    fn insert_event(conn: &Connection, session_id: &str, seq: i64, event: &Value) {
        conn.execute(
            "INSERT INTO transcript_events VALUES (?1, ?2, ?3, NULL, NULL)",
            rusqlite::params![session_id, seq, event.to_string()],
        )
        .expect("failed to insert event");
    }

    fn insert_compressed_event(conn: &Connection, session_id: &str, seq: i64, event: &Value) {
        let bytes = zstd::stream::encode_all(event.to_string().as_bytes(), 3)
            .expect("failed to encode event");
        conn.execute(
            "INSERT INTO transcript_events VALUES (?1, ?2, NULL, ?3, '{}')",
            rusqlite::params![session_id, seq, bytes],
        )
        .expect("failed to insert compressed event");
    }

    fn insert_archived_event(conn: &Connection, session_id: &str, seq: i64) {
        conn.execute(
            "INSERT INTO transcript_events VALUES (?1, ?2, NULL, NULL, '{}')",
            rusqlite::params![session_id, seq],
        )
        .expect("failed to insert archived event");
    }

    fn texts(messages: &[SessionMessage]) -> Vec<&str> {
        messages.iter().map(|message| message.content.as_str()).collect()
    }

    #[test]
    fn sqlite_sessions_are_listed_without_a_sessions_directory() {
        let test_dir = TestDir::new("sqlite-scan");
        let agents_root = test_dir.path().join("agents");
        let (db_path, conn) = create_agent_store(&agents_root, "main");
        conn.execute_batch(
            "INSERT INTO session_nodes VALUES
                ('named', 'current', 'My label', 'Derived name', 400, 9000),
                ('unnamed', 'unnamed', NULL, NULL, 400, 8000);",
        )
        .expect("failed to insert nodes");
        insert_window(&conn, "current", "named", Some("Derived name"), 500, 7000);
        insert_window(&conn, "earlier", "named", None, 500, 3000);
        insert_window(&conn, "unnamed", "unnamed", None, 500, 6000);
        insert_window(&conn, "no-transcript", "named", None, 500, 9999);
        insert_event(&conn, "current", 0, &message_event("user", "hello"));
        insert_event(&conn, "earlier", 0, &message_event("user", "an older question"));
        insert_event(
            &conn,
            "unnamed",
            0,
            &json!({
                "type": "session", "id": "unnamed", "cwd": "/tmp/work",
                "timestamp": "2026-03-06T10:00:00Z",
            }),
        );
        insert_compressed_event(
            &conn,
            "unnamed",
            1,
            &message_event("user", "fix my build\n[message_id: 42]"),
        );
        drop(conn);

        let sessions = scan_sessions(&agents_root);
        let find = |id: &str| sessions.iter().find(|session| session.session_id == id);
        assert_eq!(sessions.len(), 3, "a window without a transcript is not listed");

        let current = find("current").expect("current session");
        assert_eq!(current.title.as_deref(), Some("My label"));
        assert_eq!(current.last_active_at, Some(9000));
        assert_eq!(
            parse_sqlite_source(&current.source_path),
            Some((db_path, "current".to_string()))
        );

        // The label and the activity belong to the current window.
        let earlier = find("earlier").expect("earlier session");
        assert_eq!(earlier.title.as_deref(), Some("an older question"));
        assert_eq!(earlier.last_active_at, Some(3000));

        let unnamed = find("unnamed").expect("unnamed session");
        assert_eq!(unnamed.title.as_deref(), Some("fix my build"));
        assert_eq!(unnamed.summary.as_deref(), Some("fix my build"));
        assert_eq!(unnamed.project_dir.as_deref(), Some("/tmp/work"));
        assert_eq!(
            unnamed.created_at,
            parse_timestamp_to_ms(&json!("2026-03-06T10:00:00Z"))
        );
    }

    #[test]
    fn store_wins_over_jsonl_of_the_same_agent_only() {
        let test_dir = TestDir::new("store-jsonl-coexist");
        let agents_root = test_dir.path().join("agents");
        let (_, conn) = create_agent_store(&agents_root, "main");
        insert_window(&conn, "same-id", "key", Some("From store"), 500, 3000);
        insert_event(&conn, "same-id", 0, &message_event("user", "hi"));
        drop(conn);

        for agent in ["main", "other"] {
            let sessions_dir = agents_root.join(agent).join("sessions");
            fs::create_dir_all(&sessions_dir).expect("failed to create sessions dir");
            fs::write(
                sessions_dir.join("same-id.jsonl"),
                format!("{}\n", message_event("user", "From JSONL")),
            )
            .expect("failed to write jsonl");
        }

        let sessions = scan_sessions(&agents_root);
        let mut titles: Vec<_> = sessions
            .iter()
            .filter_map(|session| session.title.clone())
            .collect();
        titles.sort();
        assert_eq!(titles, ["From JSONL", "From store"]);

        let recent = scan_recent_sessions(&agents_root, 10);
        assert_eq!(recent.len(), 2, "recent scan must dedupe the same way");
    }

    #[test]
    fn unreadable_store_does_not_hide_jsonl_sessions() {
        let test_dir = TestDir::new("unreadable-store");
        let agents_root = test_dir.path().join("agents");
        let agent_dir = agents_root.join("main");
        let store_dir = agent_dir.join("agent");
        fs::create_dir_all(&store_dir).expect("failed to create agent dir");
        fs::write(store_dir.join(STORE_FILE), "not a database").expect("failed to write store");

        let sessions_dir = agent_dir.join("sessions");
        fs::create_dir_all(&sessions_dir).expect("failed to create sessions dir");
        fs::write(
            sessions_dir.join("session-a.jsonl"),
            format!("{}\n", message_event("user", "still listed")),
        )
        .expect("failed to write jsonl");

        let sessions = scan_sessions(&agents_root);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title.as_deref(), Some("still listed"));
    }

    #[test]
    fn jsonl_deleted_artifacts_are_skipped() {
        let test_dir = TestDir::new("deleted-artifacts");
        let agents_root = test_dir.path().join("agents");
        let sessions_dir = agents_root.join("main").join("sessions");
        fs::create_dir_all(&sessions_dir).expect("failed to create sessions dir");

        let content = concat!(
            "{\"type\":\"session\",\"id\":\"session-deleted\",\"cwd\":\"/tmp/p\",\"timestamp\":\"2026-03-06T10:00:00Z\"}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"should be skipped\"},\"timestamp\":\"2026-03-06T10:01:00Z\"}\n"
        );
        fs::write(
            sessions_dir.join("session-x.jsonl.deleted.20261220T000000Z.abc.zst"),
            content,
        )
        .expect("failed to write deleted zst");
        fs::write(
            sessions_dir.join("session-y.jsonl.deleted.20261220T000000Z.abc.jsonl"),
            content,
        )
        .expect("failed to write deleted jsonl");

        assert!(scan_sessions(&agents_root).is_empty());
    }

    #[test]
    fn sqlite_source_keeps_colons_in_the_database_path() {
        assert_eq!(
            parse_sqlite_source(r"openclaw-sqlite:C:\Users\u\openclaw-agent.sqlite:sid"),
            Some((
                PathBuf::from(r"C:\Users\u\openclaw-agent.sqlite"),
                "sid".to_string()
            ))
        );
        assert_eq!(parse_sqlite_source("openclaw-sqlite::sid"), None);
        assert_eq!(parse_sqlite_source("openclaw-sqlite:/x.sqlite:"), None);
    }

    #[test]
    fn transcript_follows_the_active_index_and_falls_back_without_one() {
        let conn = Connection::open_in_memory().expect("failed to open in-memory db");
        conn.execute_batch(OPENCLAW_TEST_SCHEMA)
            .expect("failed to create schema");
        insert_event(&conn, "s", 0, &message_event("user", "A"));
        insert_event(&conn, "s", 1, &message_event("assistant", "rewound"));
        insert_compressed_event(&conn, "s", 2, &message_event("assistant", "Z"));
        conn.execute(
            "INSERT INTO transcript_events VALUES ('s', 3, '{not-json', NULL, NULL)",
            [],
        )
        .expect("failed to insert malformed event");

        let load = || transcript_from_store(&conn, "s").expect("failed to load transcript");
        assert_eq!(texts(&load()), ["A", "rewound", "Z"], "index has no rows yet");

        // Positions deliberately differ from seq order.
        conn.execute_batch(
            "INSERT INTO session_transcript_active_events VALUES
                ('s', 0, 2), ('s', 1, 0), ('s', 2, 3);",
        )
        .expect("failed to insert active events");
        assert_eq!(texts(&load()), ["Z", "A"]);

        conn.execute_batch("DROP TABLE session_transcript_active_events")
            .expect("failed to drop index table");
        assert_eq!(texts(&load()), ["A", "rewound", "Z"]);
    }

    #[test]
    fn archived_events_are_reported_once_with_a_clear_notice() {
        let conn = Connection::open_in_memory().expect("failed to open in-memory db");
        conn.execute_batch(OPENCLAW_TEST_SCHEMA)
            .expect("failed to create schema");
        insert_archived_event(&conn, "s", 0);
        insert_archived_event(&conn, "s", 1);
        insert_event(&conn, "s", 2, &message_event("user", "still here"));

        let messages = transcript_from_store(&conn, "s").expect("failed to load transcript");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "system");
        assert_eq!(messages[0].blocks.len(), 1);
        assert_eq!(messages[0].blocks[0].kind, "system");
        assert_eq!(
            messages[0].blocks[0].title.as_deref(),
            Some(ARCHIVED_TRANSCRIPT_TITLE)
        );
        let notice = messages[0].blocks[0].text.as_deref().unwrap_or_default();
        assert!(notice.contains("archived"), "notice: {notice}");
        assert!(notice.contains("OpenClaw"), "notice: {notice}");
        assert_eq!(messages[1].content, "still here");
    }

    #[test]
    fn sqlite_load_messages_maps_blocks_and_assigns_ids() {
        let test_dir = TestDir::new("sqlite-load");
        let agents_root = test_dir.path().join("agents");
        let (db_path, conn) = create_agent_store(&agents_root, "main");
        insert_window(&conn, "sid", "key", None, 500, 3000);

        let mut user_event = json!({
            "type": "message",
            "id": "entry-user",
            "message": {
                "role": "user",
                "content": [
                    { "type": "text", "text": "look at this" },
                    { "type": "image", "data": "aGVsbG8=", "mimeType": "image/png" }
                ],
                "timestamp": "2026-03-06T10:01:00Z",
            },
        });
        user_event["timestamp"] = json!("2026-03-06T10:01:00Z");
        insert_event(&conn, "sid", 0, &user_event);
        insert_compressed_event(
            &conn,
            "sid",
            1,
            &json!({
                "type": "message",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-5",
                    "stopReason": "toolUse",
                    "usage": { "input": 10, "output": 5, "cacheRead": 2, "cost": { "total": 0.01 } },
                    "content": [
                        { "type": "thinking", "thinking": "let me check" },
                        { "type": "toolCall", "id": "call-1", "name": "read", "arguments": { "path": "/tmp/a" } }
                    ],
                },
            }),
        );
        insert_event(
            &conn,
            "sid",
            2,
            &json!({
                "type": "message",
                "message": {
                    "role": "toolResult",
                    "toolCallId": "call-1",
                    "toolName": "read",
                    "isError": false,
                    "content": [
                        { "type": "text", "text": "file body" },
                        { "type": "image", "data": "aGVsbG8=", "mimeType": "image/png" }
                    ],
                },
            }),
        );
        drop(conn);

        let source = format!("{SQLITE_SOURCE_PREFIX}{}:sid", db_path.display());
        let messages = load_messages(&source).expect("load sqlite messages");
        assert_eq!(messages.len(), 3);

        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].id.as_deref(), Some("entry-user"));
        assert_eq!(messages[0].content, "look at this\n[Image: image/png]");
        assert!(messages[0].ts.is_some());

        let assistant = &messages[1];
        assert_eq!(assistant.role, "assistant");
        assert_eq!(assistant.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(assistant.cost_usd, Some(0.01));
        let usage = assistant.usage.as_ref().expect("usage");
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(5));
        assert_eq!(usage.cache_read_input_tokens, Some(2));
        assert_eq!(assistant.blocks[0].kind, "thinking");
        assert_eq!(assistant.blocks[1].kind, "tool_call");
        assert_eq!(assistant.blocks[1].tool_id.as_deref(), Some("call-1"));
        assert_eq!(assistant.blocks[1].tool_name.as_deref(), Some("read"));

        let tool = &messages[2];
        assert_eq!(tool.role, "tool");
        assert_eq!(tool.blocks[0].kind, "tool_result");
        assert_eq!(tool.blocks[0].tool_id.as_deref(), Some("call-1"));
        assert_eq!(tool.blocks[0].tool_name.as_deref(), Some("read"));
        assert_eq!(tool.blocks[0].status.as_deref(), Some("success"));
        assert_eq!(
            tool.blocks[0].output.as_ref().and_then(Value::as_str),
            Some("file body\n[Image: image/png]")
        );

        assert_eq!(messages[1].id.as_deref(), Some("openclaw-message-000001"));
        assert_eq!(messages[2].id.as_deref(), Some("openclaw-message-000002"));
    }

    #[test]
    fn sqlite_search_matches_live_and_compressed_events() {
        let test_dir = TestDir::new("sqlite-search");
        let agents_root = test_dir.path().join("agents");
        let (db_path, conn) = create_agent_store(&agents_root, "main");
        insert_window(&conn, "sid", "key", None, 500, 3000);
        insert_event(&conn, "sid", 0, &message_event("user", "Needle in transcript"));
        insert_compressed_event(&conn, "sid", 1, &message_event("assistant", "compressed answer"));
        drop(conn);

        let source = format!("{SQLITE_SOURCE_PREFIX}{}:sid", db_path.display());
        assert!(scan_messages_for_query(&source, "needle").expect("search"));
        assert!(scan_messages_for_query(&source, "compressed").expect("search"));
        assert!(!scan_messages_for_query(&source, "missing").expect("search"));
    }

    #[test]
    fn sqlite_sessions_cannot_be_deleted_or_exported() {
        let test_dir = TestDir::new("sqlite-readonly");
        let agents_root = test_dir.path().join("agents");
        let (db_path, conn) = create_agent_store(&agents_root, "main");
        insert_window(&conn, "sid", "key", Some("Live"), 500, 3000);
        insert_event(&conn, "sid", 0, &message_event("user", "hello"));
        drop(conn);

        let source = format!("{SQLITE_SOURCE_PREFIX}{}:sid", db_path.display());
        let delete_error = delete_session(&source).expect_err("sqlite delete must be rejected");
        assert!(delete_error.contains("OpenClaw"), "{delete_error}");
        assert!(delete_error.contains("Delete it in OpenClaw"), "{delete_error}");
        assert!(db_path.exists(), "store must stay untouched");

        let export_error = export_native_snapshot(&agents_root, &source)
            .expect_err("sqlite export must be rejected");
        assert!(export_error.contains("OpenClaw"), "{export_error}");
        assert!(export_error.contains("cannot be exported"), "{export_error}");
    }

    #[test]
    fn jsonl_titles_use_display_name_and_strip_message_id_noise() {
        let test_dir = TestDir::new("jsonl-title");
        let sessions_dir = test_dir.path().join("main").join("sessions");
        fs::create_dir_all(&sessions_dir).expect("failed to create sessions dir");

        let path = sessions_dir.join("session-abc.jsonl");
        fs::write(
            &path,
            concat!(
                "{\"type\":\"session\",\"id\":\"session-abc\",\"cwd\":\"/tmp/project\",\"timestamp\":\"2026-03-06T10:00:00Z\"}\n",
                "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"fix my build\\n[message_id: 42]\"},\"timestamp\":\"2026-03-06T10:01:00Z\"}\n"
            ),
        )
        .expect("failed to write session");
        fs::write(
            sessions_dir.join("sessions.json"),
            r#"{"agent:main:main":{"sessionId":"session-abc","displayName":"Refactor login"}}"#,
        )
        .expect("failed to write sessions.json");

        let sessions = scan_sessions(test_dir.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title.as_deref(), Some("Refactor login"));
        assert_eq!(sessions[0].summary.as_deref(), Some("fix my build"));

        fs::remove_file(sessions_dir.join("sessions.json")).expect("failed to remove sessions.json");
        let sessions = scan_sessions(test_dir.path());
        assert_eq!(sessions[0].title.as_deref(), Some("fix my build"));

        let head = SessionHead {
            first_user_message: Some("fallback".to_string()),
            ..Default::default()
        };
        for (name, title) in [
            ("在吗 [message_id: 90e8166c-c029-4f61-8cb8-1d266c610332]", "在吗"),
            ("晚上好啊 April [message_id:…", "晚上好啊 April"),
            ("explain message_id: in logs", "explain message_id: in logs"),
        ] {
            assert_eq!(head.title(Some(name)).as_deref(), Some(title));
        }
    }

    #[test]
    fn jsonl_title_falls_back_to_dir_basename_and_truncates() {
        let test_dir = TestDir::new("jsonl-title-fallback");
        let sessions_dir = test_dir.path().join("main").join("sessions");
        fs::create_dir_all(&sessions_dir).expect("failed to create sessions dir");

        let path = sessions_dir.join("session-def.jsonl");
        fs::write(
            &path,
            concat!(
                "{\"type\":\"session\",\"id\":\"session-def\",\"cwd\":\"/tmp/my-project\",\"timestamp\":\"2026-03-06T10:00:00Z\"}\n",
                "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"timestamp\":\"2026-03-06T10:01:00Z\"}\n"
            ),
        )
        .expect("failed to write session");
        let sessions = scan_sessions(test_dir.path());
        assert_eq!(sessions[0].title.as_deref(), Some("my-project"));

        let long_message = "a".repeat(200);
        fs::write(
            &path,
            format!(
                "{{\"type\":\"session\",\"id\":\"session-def\",\"cwd\":\"/tmp/p\",\"timestamp\":\"2026-03-06T10:00:00Z\"}}\n\
                 {{\"type\":\"message\",\"message\":{{\"role\":\"user\",\"content\":\"{long_message}\"}},\"timestamp\":\"2026-03-06T10:01:00Z\"}}\n",
            ),
        )
        .expect("failed to write long session");
        let sessions = scan_sessions(test_dir.path());
        let title = sessions[0].title.as_deref().expect("title");
        assert!(title.chars().count() <= TITLE_MAX_CHARS + 3);
        assert!(title.ends_with("..."));
    }

    #[test]
    fn jsonl_load_messages_maps_blocks_and_assigns_ids() {
        let test_dir = TestDir::new("jsonl-load");
        let path = test_dir.path().join("session.jsonl");
        fs::write(
            &path,
            concat!(
                "{\"type\":\"session\",\"id\":\"s1\",\"cwd\":\"/tmp/project\",\"timestamp\":\"2026-03-06T10:00:00Z\"}\n",
                "{\"type\":\"message\",\"id\":\"e1\",\"message\":{\"role\":\"user\",\"content\":\"hello\"},\"timestamp\":\"2026-03-06T10:01:00Z\"}\n",
                "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"stopReason\":\"aborted\",\"content\":[{\"type\":\"text\",\"text\":\"partial\"}]},\"timestamp\":\"2026-03-06T10:02:00Z\"}\n",
                "{\"type\":\"message\",\"message\":{\"role\":\"bashExecution\",\"command\":\"pnpm test\",\"output\":\"ok\",\"exitCode\":0},\"timestamp\":\"2026-03-06T10:03:00Z\"}\n",
                "{\"type\":\"compaction\",\"summary\":\"Fixed contrast.\",\"timestamp\":\"2026-03-06T10:04:00Z\"}\n"
            ),
        )
        .expect("failed to write session");

        let messages = load_messages(&path.to_string_lossy()).expect("load jsonl");
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].id.as_deref(), Some("e1"));
        assert_eq!(messages[1].blocks[1].kind, "system");
        assert_eq!(messages[1].blocks[1].title.as_deref(), Some("Aborted"));
        assert_eq!(messages[2].role, "user");
        assert_eq!(messages[2].blocks[0].kind, "tool_result");
        assert_eq!(messages[2].blocks[0].tool_name.as_deref(), Some("bash"));
        assert_eq!(messages[3].blocks[0].kind, "summary");
        assert_eq!(messages[3].content, "Fixed contrast.");
        assert_eq!(messages[0].id.as_deref(), Some("e1"));
        assert_eq!(messages[1].id.as_deref(), Some("openclaw-message-000001"));
    }

    #[test]
    fn jsonl_search_still_matches_message_content() {
        let test_dir = TestDir::new("jsonl-search");
        let path = test_dir.path().join("session.jsonl");
        fs::write(
            &path,
            concat!(
                "{\"type\":\"session\",\"id\":\"s1\",\"cwd\":\"/tmp/project\",\"timestamp\":\"2026-03-06T10:00:00Z\"}\n",
                "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"Needle here\"},\"timestamp\":\"2026-03-06T10:01:00Z\"}\n"
            ),
        )
        .expect("failed to write session");

        assert!(scan_messages_for_query(&path.to_string_lossy(), "needle").expect("search"));
        assert!(!scan_messages_for_query(&path.to_string_lossy(), "missing").expect("search"));
    }

    #[test]
    fn delete_session_removes_sessions_json_entry() {
        let test_dir = TestDir::new("delete-store-entry");
        let sessions_dir = test_dir.path().join("agent-a").join("sessions");
        fs::create_dir_all(&sessions_dir).expect("failed to create sessions dir");

        let session_path = sessions_dir.join("session-a.jsonl");
        fs::write(
            &session_path,
            "{\"type\":\"session\",\"id\":\"session-a\",\"cwd\":\"/tmp/project\",\"timestamp\":\"2026-03-31T10:00:00Z\"}\n",
        )
        .expect("failed to write session file");

        let store_path = sessions_dir.join("sessions.json");
        fs::write(
            &store_path,
            format!(
                "{{\"agent:agent-a:session-a\":{{\"sessionId\":\"session-a\",\"sessionFile\":\"{}\"}}}}",
                session_path.to_string_lossy()
            ),
        )
        .expect("failed to write sessions store");

        delete_session(&session_path.to_string_lossy()).expect("delete_session should succeed");

        let store_content =
            fs::read_to_string(&store_path).expect("failed to read sessions store after delete");
        assert!(
            !store_content.contains("\"session-a\""),
            "sessions.json should remove deleted session entry"
        );
    }
}
