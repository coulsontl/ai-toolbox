//! Read-only Antigravity **App** session discovery.
//!
//! The desktop app keeps its conversation index in
//! `~/.gemini/antigravity/conversation_summaries.db`. The CLI keeps its own
//! store under `~/.gemini/antigravity-cli` and marks those rows with
//! `source = CORTEX_TRAJECTORY_SOURCE_CLI`, so every query here excludes the
//! CLI rows.
//!
//! The database declares an FTS5 virtual table `conversations_fts`, but this
//! binary's bundled rusqlite is built without the FTS5 feature, so querying
//! the virtual table fails. Its shadow table `conversations_fts_content` is an
//! ordinary table (`id`, `c0`..`c14`) and is read directly instead; the
//! `chunk_index = -1` rows carry titles, the rest carry the message bodies.
//!
//! Everything is read-only: the App may hold the database open while we scan.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use chrono::DateTime;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::utils::{text_contains_query, truncate_summary};
use super::{assign_missing_message_ids, SessionMessage, SessionMeta};

pub const PROVIDER_ID: &str = "antigravity_app";

const SOURCE_PATH_PREFIX: &str = "antigravity_app:";
const CLI_SOURCE: &str = "CORTEX_TRAJECTORY_SOURCE_CLI";
const SUMMARY_MAX_CHARS: usize = 160;

/// Lists every App conversation, newest first.
pub fn scan_sessions(db_path: &Path) -> Vec<SessionMeta> {
    let Some(conn) = open_read_only(db_path) else {
        return Vec::new();
    };

    let Some(mut sessions) = query_app_summaries(&conn) else {
        return Vec::new();
    };

    let fts_titles = load_fts_titles(&conn);
    for session in &mut sessions {
        if session.title.is_none() {
            session.title = fts_titles.get(&session.session_id).cloned();
        }
        // The summary falls back to the resolved title, including one that came
        // from the FTS shadow row.
        if session.summary.is_none() {
            session.summary = session.title.clone();
        }
    }

    sort_sessions_newest_first(&mut sessions);
    sessions
}

/// The newest `limit` App conversations.
pub fn scan_recent_sessions(db_path: &Path, limit: usize) -> Vec<SessionMeta> {
    let mut sessions = scan_sessions(db_path);
    sessions.truncate(limit);
    sessions
}

/// Rebuilds one conversation's text messages from the FTS shadow chunks.
///
/// Each chunk stores the user and agent bodies together with JSON offset
/// arrays (`[[step_index, byte_offset], ...]`); one message is cut per offset,
/// ending where the next offset starts (the last one runs to the body's end).
pub fn load_messages(db_path: &Path, source_path: &str) -> Result<Vec<SessionMessage>, String> {
    let conversation_id = conversation_id_from_source_path(source_path)?;
    let Some(conn) = open_read_only(db_path) else {
        return Ok(Vec::new());
    };

    // `c8`/`c9` are BLOB columns in the App's real database (the FTS shadow
    // table stores the offset JSON as bytes), so cast them to TEXT before
    // reading. Reading them as `String` directly fails and would silently fall
    // back to one whole-body message per chunk.
    let mut stmt = match conn.prepare(
        "SELECT c1, CAST(c8 AS TEXT), CAST(c9 AS TEXT), c13, c14 \
         FROM conversations_fts_content \
         WHERE c0 = ?1 AND c1 >= 0 ORDER BY c1",
    ) {
        Ok(stmt) => stmt,
        Err(_) => return Ok(Vec::new()),
    };
    let rows = match stmt.query_map([conversation_id], |row| {
        Ok((
            row.get::<_, Option<i64>>(0).unwrap_or(None).unwrap_or(0),
            row.get::<_, Option<String>>(1).unwrap_or(None),
            row.get::<_, Option<String>>(2).unwrap_or(None),
            row.get::<_, Option<String>>(3).unwrap_or(None),
            row.get::<_, Option<String>>(4).unwrap_or(None),
        ))
    }) {
        Ok(rows) => rows,
        Err(_) => return Ok(Vec::new()),
    };

    let mut entries: Vec<StepText> = Vec::new();
    for (chunk_index, user_offsets, agent_offsets, user_body, agent_body) in rows.flatten() {
        collect_chunk_entries(
            chunk_index,
            "user",
            0,
            user_offsets.as_deref(),
            user_body,
            &mut entries,
        );
        collect_chunk_entries(
            chunk_index,
            "assistant",
            1,
            agent_offsets.as_deref(),
            agent_body,
            &mut entries,
        );
    }

    entries.sort_by(|left, right| {
        left.step
            .cmp(&right.step)
            .then(left.order.cmp(&right.order))
            .then(left.chunk_index.cmp(&right.chunk_index))
    });

    let mut messages: Vec<SessionMessage> = entries
        .into_iter()
        .map(|entry| text_message(entry.role, entry.text))
        .collect();
    assign_missing_message_ids(&mut messages, PROVIDER_ID);
    Ok(messages)
}

/// Whether any of the conversation's chunk bodies contains `query_lower`.
///
/// A missing shadow table or a failed query simply means "no match"; the list
/// keeps working without message-content search.
pub fn scan_messages_for_query(
    db_path: &Path,
    source_path: &str,
    query_lower: &str,
) -> Result<bool, String> {
    let conversation_id = match conversation_id_from_source_path(source_path) {
        Ok(conversation_id) => conversation_id,
        Err(_) => return Ok(false),
    };
    let Some(conn) = open_read_only(db_path) else {
        return Ok(false);
    };

    let Ok(mut stmt) = conn.prepare(
        "SELECT CAST(c13 AS TEXT), CAST(c14 AS TEXT) \
         FROM conversations_fts_content WHERE c0 = ?1",
    ) else {
        return Ok(false);
    };
    let Ok(rows) = stmt.query_map([conversation_id], |row| {
        Ok((
            row.get::<_, Option<String>>(0).unwrap_or(None),
            row.get::<_, Option<String>>(1).unwrap_or(None),
        ))
    }) else {
        return Ok(false);
    };

    for (user_body, agent_body) in rows.flatten() {
        if user_body
            .as_deref()
            .is_some_and(|text| text_contains_query(text, query_lower))
            || agent_body
                .as_deref()
                .is_some_and(|text| text_contains_query(text, query_lower))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn open_read_only(db_path: &Path) -> Option<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    Some(conn)
}

fn conversation_id_from_source_path(source_path: &str) -> Result<&str, String> {
    source_path
        .strip_prefix(SOURCE_PATH_PREFIX)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("Unsupported Antigravity App session source: {source_path}"))
}

type SummaryRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn query_app_summaries(conn: &Connection) -> Option<Vec<SessionMeta>> {
    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, title, preview, last_modified_time, workspace_uris, \
             last_user_input_time FROM conversation_summaries WHERE source <> ?1",
        )
        .ok()?;

    let rows = stmt
        .query_map([CLI_SOURCE], |row| {
            Ok((
                row.get::<_, String>(0).unwrap_or_default(),
                row.get::<_, String>(1).unwrap_or_default(),
                row.get::<_, String>(2).unwrap_or_default(),
                row.get::<_, Option<String>>(3).unwrap_or(None),
                row.get::<_, Option<String>>(4).unwrap_or(None),
                row.get::<_, Option<String>>(5).unwrap_or(None),
            ))
        })
        .ok()?;

    Some(rows.flatten().filter_map(build_summary_meta).collect())
}

fn build_summary_meta(row: SummaryRow) -> Option<SessionMeta> {
    let (conversation_id, title, preview, last_modified_time, workspace_uris, last_user_input_time) =
        row;

    let conversation_id = conversation_id.trim().to_string();
    if conversation_id.is_empty() {
        return None;
    }

    let title = clean_text(title);
    let summary = clean_text(preview)
        .map(|value| truncate_summary(&value, SUMMARY_MAX_CHARS))
        .or_else(|| title.clone());
    let project_dir = workspace_uris.as_deref().and_then(parse_primary_workspace);

    let last_modified_at = parse_text_timestamp(last_modified_time.as_deref());
    let last_user_input_at = parse_text_timestamp(last_user_input_time.as_deref());

    Some(SessionMeta {
        provider_id: PROVIDER_ID.to_string(),
        session_id: conversation_id.clone(),
        title,
        summary,
        project_dir,
        created_at: last_user_input_at.or(last_modified_at),
        last_active_at: last_modified_at.or(last_user_input_at),
        source_path: format!("{SOURCE_PATH_PREFIX}{conversation_id}"),
        resume_command: None,
        runtime_source: None,
        runtime_distro: None,
    })
}

fn load_fts_titles(conn: &Connection) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT CAST(c0 AS TEXT), CAST(c10 AS TEXT) \
         FROM conversations_fts_content WHERE c1 = -1",
    ) else {
        return titles;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, Option<String>>(0).unwrap_or(None),
            row.get::<_, Option<String>>(1).unwrap_or(None),
        ))
    }) else {
        return titles;
    };

    for (conversation_id, title) in rows.flatten() {
        let Some(conversation_id) = conversation_id.and_then(clean_text) else {
            continue;
        };
        let Some(title) = title.and_then(clean_text) else {
            continue;
        };
        titles.insert(conversation_id, title);
    }
    titles
}

fn clean_text(value: String) -> Option<String> {
    let trimmed = value.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn parse_primary_workspace(raw: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let first_uri = value.as_array()?.first()?.as_str()?;
    workspace_uri_to_path(first_uri)
}

/// Turns a `file://` workspace URI into a plain path.
///
/// Windows drive URIs (`file:///d:/repo`) keep their drive prefix; POSIX URIs
/// (`file:///home/repo`) get their leading `/` back, since the `file://`
/// prefix consumed it.
fn workspace_uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.trim().strip_prefix("file://")?;
    let (had_root, body) = match rest.strip_prefix('/') {
        Some(body) => (true, body),
        None => (false, rest),
    };
    if body.is_empty() {
        return None;
    }

    let bytes = body.as_bytes();
    let is_drive_letter = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if is_drive_letter || !had_root {
        Some(body.to_string())
    } else {
        Some(format!("/{body}"))
    }
}

/// Parses the App's timestamp format:
/// `2026-12-01 04:28:22.5768766+00:00`.
fn parse_text_timestamp(raw: Option<&str>) -> Option<i64> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }

    let normalized = match raw.find(' ') {
        Some(index) => format!("{}T{}", &raw[..index], &raw[index + 1..]),
        None => raw.to_string(),
    };
    DateTime::parse_from_rfc3339(&normalized)
        .ok()
        .map(|timestamp| timestamp.timestamp_millis())
}

fn sort_sessions_newest_first(sessions: &mut [SessionMeta]) {
    sessions.sort_by(|left, right| {
        let left_ts = left.last_active_at.or(left.created_at).unwrap_or(0);
        let right_ts = right.last_active_at.or(right.created_at).unwrap_or(0);
        right_ts.cmp(&left_ts)
    });
}

struct StepText {
    step: i64,
    chunk_index: i64,
    order: u8,
    role: &'static str,
    text: String,
}

fn collect_chunk_entries(
    chunk_index: i64,
    role: &'static str,
    order: u8,
    offsets_raw: Option<&str>,
    body: Option<String>,
    out: &mut Vec<StepText>,
) {
    let Some(body) = body else {
        return;
    };
    if body.is_empty() {
        return;
    }

    match parse_step_offsets(offsets_raw) {
        Some(offsets) if !offsets.is_empty() => {
            for (index, (step, start)) in offsets.iter().enumerate() {
                let end = offsets
                    .get(index + 1)
                    .map(|(_, next_start)| *next_start)
                    .unwrap_or(body.len());
                if *start > end {
                    continue;
                }
                let Some(text) = body.get(*start..end) else {
                    continue;
                };
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    out.push(StepText {
                        step: *step,
                        chunk_index,
                        order,
                        role,
                        text: trimmed.to_string(),
                    });
                }
            }
        }
        // No usable offsets: keep the whole body as one message rather than
        // dropping it. The chunk index preserves the overall ordering.
        _ => {
            let trimmed = body.trim();
            if !trimmed.is_empty() {
                out.push(StepText {
                    step: chunk_index,
                    chunk_index,
                    order,
                    role,
                    text: trimmed.to_string(),
                });
            }
        }
    }
}

fn parse_step_offsets(raw: Option<&str>) -> Option<Vec<(i64, usize)>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }

    let value: Value = serde_json::from_str(raw).ok()?;
    let items = value.as_array()?;

    let mut offsets = Vec::with_capacity(items.len());
    for item in items {
        let pair = item.as_array()?;
        if pair.len() < 2 {
            return None;
        }
        let step = pair[0].as_i64()?;
        let offset = pair[1].as_i64()?;
        if offset < 0 {
            return None;
        }
        offsets.push((step, offset as usize));
    }
    Some(offsets)
}

fn text_message(role: &str, content: String) -> SessionMessage {
    SessionMessage {
        role: role.to_string(),
        content,
        ts: None,
        id: None,
        parent_id: None,
        message_type: None,
        blocks: Vec::new(),
        model: None,
        usage: None,
        duration_ms: None,
        cost_usd: None,
        is_sidechain: None,
        metadata: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    use rusqlite::params;
    use tempfile::tempdir;

    fn db_path(root: &Path) -> PathBuf {
        root.join("conversation_summaries.db")
    }

    fn create_test_db(root: &Path) -> Connection {
        let conn = Connection::open(db_path(root)).expect("open test db");
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT,
                step_count INTEGER,
                last_modified_time TEXT,
                workspace_uris TEXT,
                status TEXT,
                source TEXT,
                project_id TEXT,
                agent_name TEXT,
                parent_conversation_id TEXT,
                nesting_depth INTEGER,
                last_user_input_time TEXT
            );
            CREATE TABLE conversations_fts_content (
                id INTEGER PRIMARY KEY,
                c0 TEXT,
                c1 INTEGER,
                c2 INTEGER,
                c3 INTEGER,
                c4 TEXT,
                c5 INTEGER,
                c6 TEXT,
                c7 INTEGER,
                c8 TEXT,
                c9 TEXT,
                c10 TEXT,
                c11 TEXT,
                c12 TEXT,
                c13 TEXT,
                c14 TEXT
            );",
        )
        .expect("create schema");
        conn
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_summary(
        conn: &Connection,
        conversation_id: &str,
        title: Option<&str>,
        preview: Option<&str>,
        last_modified_time: Option<&str>,
        workspace_uris: Option<&str>,
        last_user_input_time: Option<&str>,
        source: &str,
    ) {
        conn.execute(
            "INSERT INTO conversation_summaries (
                conversation_id, title, preview, last_modified_time,
                workspace_uris, source, last_user_input_time
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                conversation_id,
                title,
                preview,
                last_modified_time,
                workspace_uris,
                source,
                last_user_input_time,
            ],
        )
        .expect("insert summary");
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_chunk(
        conn: &Connection,
        conversation_id: &str,
        chunk_index: i64,
        user_offsets: Option<&str>,
        agent_offsets: Option<&str>,
        title: Option<&str>,
        user_body: Option<&str>,
        agent_body: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO conversations_fts_content (c0, c1, c8, c9, c10, c13, c14) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                conversation_id,
                chunk_index,
                // The App stores both offset columns as BLOBs; bind them the
                // same way so the reader's `CAST(... AS TEXT)` path is exercised.
                user_offsets.map(|value| value.as_bytes().to_vec()),
                agent_offsets.map(|value| value.as_bytes().to_vec()),
                title,
                user_body,
                agent_body,
            ],
        )
        .expect("insert chunk");
    }

    #[test]
    fn scans_app_sessions_and_excludes_cli_rows() {
        let dir = tempdir().expect("tempdir");
        let conn = create_test_db(dir.path());
        insert_summary(
            &conn,
            "app-1",
            Some("App chat"),
            Some("  preview text  "),
            Some("2026-12-01 04:28:22.5768766+00:00"),
            Some(r#"["file:///d:/GitHub/ai-toolbox"]"#),
            Some("2026-11-30 10:00:00+00:00"),
            "",
        );
        insert_summary(
            &conn,
            "cli-1",
            Some("CLI chat"),
            None,
            Some("2026-12-01 05:00:00+00:00"),
            None,
            None,
            CLI_SOURCE,
        );
        drop(conn);

        let sessions = scan_sessions(&db_path(dir.path()));
        assert_eq!(sessions.len(), 1);
        let session = &sessions[0];
        assert_eq!(session.provider_id, "antigravity_app");
        assert_eq!(session.session_id, "app-1");
        assert_eq!(session.source_path, "antigravity_app:app-1");
        assert_eq!(session.title.as_deref(), Some("App chat"));
        assert_eq!(session.summary.as_deref(), Some("preview text"));
        assert_eq!(session.project_dir.as_deref(), Some("d:/GitHub/ai-toolbox"));
        assert_eq!(
            session.created_at,
            Some(
                DateTime::parse_from_rfc3339("2026-11-30T10:00:00+00:00")
                    .unwrap()
                    .timestamp_millis()
            )
        );
        assert_eq!(
            session.last_active_at,
            Some(
                DateTime::parse_from_rfc3339("2026-12-01T04:28:22.5768766+00:00")
                    .unwrap()
                    .timestamp_millis()
            )
        );
        assert!(session.resume_command.is_none());
    }

    #[test]
    fn falls_back_to_fts_title_and_summary_when_summary_is_blank() {
        let dir = tempdir().expect("tempdir");
        let conn = create_test_db(dir.path());
        insert_summary(
            &conn,
            "app-2",
            Some("   "),
            None,
            Some("2026-12-01 04:28:22+00:00"),
            None,
            None,
            "",
        );
        insert_chunk(
            &conn,
            "app-2",
            -1,
            None,
            None,
            Some("FTS title"),
            None,
            None,
        );
        drop(conn);

        let sessions = scan_sessions(&db_path(dir.path()));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title.as_deref(), Some("FTS title"));
        assert_eq!(sessions[0].summary.as_deref(), Some("FTS title"));
    }

    #[test]
    fn scans_without_fts_shadow_table() {
        let dir = tempdir().expect("tempdir");
        let conn = Connection::open(db_path(dir.path())).expect("open test db");
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT,
                last_modified_time TEXT,
                workspace_uris TEXT,
                source TEXT,
                last_user_input_time TEXT
            );",
        )
        .expect("create summary table");
        insert_summary(
            &conn,
            "app-3",
            Some("Only summary"),
            None,
            None,
            None,
            None,
            "",
        );
        drop(conn);

        let sessions = scan_sessions(&db_path(dir.path()));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title.as_deref(), Some("Only summary"));
    }

    #[test]
    fn sorts_sessions_by_last_active_desc() {
        let dir = tempdir().expect("tempdir");
        let conn = create_test_db(dir.path());
        insert_summary(
            &conn,
            "older",
            Some("Older"),
            None,
            Some("2026-11-01 00:00:00+00:00"),
            None,
            None,
            "",
        );
        insert_summary(
            &conn,
            "newer",
            Some("Newer"),
            None,
            Some("2026-12-01 00:00:00+00:00"),
            None,
            None,
            "",
        );
        drop(conn);

        let sessions = scan_sessions(&db_path(dir.path()));
        let ids: Vec<&str> = sessions
            .iter()
            .map(|session| session.session_id.as_str())
            .collect();
        assert_eq!(ids, vec!["newer", "older"]);
    }

    #[test]
    fn parses_workspace_uris() {
        assert_eq!(
            workspace_uri_to_path("file:///d:/GitHub/ai-toolbox").as_deref(),
            Some("d:/GitHub/ai-toolbox")
        );
        assert_eq!(
            workspace_uri_to_path("file:///home/tester/repo").as_deref(),
            Some("/home/tester/repo")
        );
        assert_eq!(workspace_uri_to_path("https://example.com"), None);
        assert_eq!(workspace_uri_to_path("file:///"), None);
    }

    #[test]
    fn parses_app_timestamps() {
        let expected = DateTime::parse_from_rfc3339("2026-12-01T04:28:22.5768766+00:00")
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            parse_text_timestamp(Some("2026-12-01 04:28:22.5768766+00:00")),
            Some(expected)
        );
        assert_eq!(parse_text_timestamp(Some("")), None);
        assert_eq!(parse_text_timestamp(Some("not a timestamp")), None);
        assert_eq!(parse_text_timestamp(None), None);
    }

    #[test]
    fn splits_chunk_bodies_by_step_offsets() {
        let dir = tempdir().expect("tempdir");
        let conn = create_test_db(dir.path());
        insert_summary(
            &conn,
            "app-1",
            Some("Chat"),
            None,
            Some("2026-12-01 04:28:22+00:00"),
            None,
            None,
            "",
        );
        insert_chunk(
            &conn,
            "app-1",
            0,
            Some(r#"[[0,0],[1,2]]"#),
            Some(r#"[[0,0],[1,2]]"#),
            None,
            Some("u0u1"),
            Some("a0a1"),
        );
        insert_chunk(
            &conn,
            "app-1",
            1,
            Some(r#"[[2,0]]"#),
            Some(r#"[[2,0]]"#),
            None,
            Some("u2"),
            Some("a2"),
        );
        drop(conn);

        let messages =
            load_messages(&db_path(dir.path()), "antigravity_app:app-1").expect("load messages");
        let summary: Vec<(&str, &str)> = messages
            .iter()
            .map(|message| (message.role.as_str(), message.content.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("user", "u0"),
                ("assistant", "a0"),
                ("user", "u1"),
                ("assistant", "a1"),
                ("user", "u2"),
                ("assistant", "a2"),
            ]
        );
        assert_eq!(
            messages[0].id.as_deref(),
            Some("antigravity_app-message-000000")
        );
    }

    #[test]
    fn keeps_whole_body_when_offsets_are_missing() {
        let dir = tempdir().expect("tempdir");
        let conn = create_test_db(dir.path());
        insert_summary(&conn, "app-1", Some("Chat"), None, None, None, None, "");
        insert_chunk(
            &conn,
            "app-1",
            0,
            None,
            Some("[]"),
            None,
            Some("  whole question  "),
            Some("whole answer"),
        );
        drop(conn);

        let messages =
            load_messages(&db_path(dir.path()), "antigravity_app:app-1").expect("load messages");
        let summary: Vec<(&str, &str)> = messages
            .iter()
            .map(|message| (message.role.as_str(), message.content.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![("user", "whole question"), ("assistant", "whole answer")]
        );
    }

    #[test]
    fn rejects_foreign_source_paths() {
        let dir = tempdir().expect("tempdir");
        let conn = create_test_db(dir.path());
        drop(conn);

        assert!(load_messages(&db_path(dir.path()), "other:app-1").is_err());
    }

    #[test]
    fn missing_database_degrades_to_empty_results() {
        let dir = tempdir().expect("tempdir");
        let missing = db_path(dir.path());

        assert!(scan_sessions(&missing).is_empty());
        assert!(load_messages(&missing, "antigravity_app:app-1")
            .expect("load")
            .is_empty());
        assert!(
            !scan_messages_for_query(&missing, "antigravity_app:app-1", "needle").expect("query")
        );
    }

    #[test]
    fn searches_chunk_bodies_for_a_query() {
        let dir = tempdir().expect("tempdir");
        let conn = create_test_db(dir.path());
        insert_summary(&conn, "app-1", Some("Chat"), None, None, None, None, "");
        insert_chunk(
            &conn,
            "app-1",
            0,
            Some(r#"[[0,0]]"#),
            Some(r#"[[0,0]]"#),
            None,
            Some("Please check the NEEDLE here"),
            Some("answer"),
        );
        drop(conn);

        assert!(
            scan_messages_for_query(&db_path(dir.path()), "antigravity_app:app-1", "needle")
                .expect("query")
        );
        assert!(
            !scan_messages_for_query(&db_path(dir.path()), "antigravity_app:app-1", "absent")
                .expect("query")
        );
    }
}
