//! Plugin-agent session access through controlled read-only host primitives.
//!
//! A `magpie.agent` package may declare `sessions.roots` and export
//! `listSessions` / `loadSessionMessages` / `searchSessions`. The host exposes
//! those roots through three read-only functions (`host.sqliteQuery`,
//! `host.listFiles`, `host.readFileText`) and maps the plugin's result onto the
//! shared [`SessionMeta`] / [`SessionMessage`] shapes, so the existing session
//! manager page works without any plugin-specific frontend IPC.
//!
//! Nothing here is writable: SQL is restricted to single SELECT statements on
//! read-only connections, directory reads reject `..` and symlink escapes, and
//! the shared commands reject delete / export / import / rename for plugin
//! agents.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::coding::session_manager::{
    assign_missing_message_ids, SessionMessage, SessionMessageBlock, SessionMessageUsage,
    SessionMeta,
};
use crate::plugins::agent_rt::sandbox::{self, SessionHostRoot};
use crate::plugins::agent_rt::AgentManifest;

const MAX_SESSIONS_PER_CALL: usize = 2000;
const MAX_SEARCH_RESULTS: usize = 200;
/// Hard cap for one `loadSessionMessages` reply. A long conversation with a
/// broken plugin must not be allowed to materialize unbounded JSON.
const MAX_SESSION_MESSAGES: usize = 5000;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AgentSessionMetaRecord {
    session_id: String,
    title: Option<String>,
    summary: Option<String>,
    project_dir: Option<String>,
    created_at: Option<i64>,
    last_active_at: Option<i64>,
    source_path: String,
    resume_command: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AgentSessionMessageRecord {
    role: String,
    content: String,
    ts: Option<i64>,
    id: Option<String>,
    parent_id: Option<String>,
    message_type: Option<String>,
    blocks: Vec<SessionMessageBlock>,
    model: Option<String>,
    usage: Option<SessionMessageUsage>,
    duration_ms: Option<i64>,
    cost_usd: Option<f64>,
    is_sidechain: Option<bool>,
    metadata: Option<Value>,
}

impl AgentSessionMessageRecord {
    fn into_message(self) -> SessionMessage {
        SessionMessage {
            role: self.role,
            content: self.content,
            ts: self.ts,
            id: self.id,
            parent_id: self.parent_id,
            message_type: self.message_type,
            blocks: self.blocks,
            model: self.model,
            usage: self.usage,
            duration_ms: self.duration_ms,
            cost_usd: self.cost_usd,
            is_sidechain: self.is_sidechain,
            metadata: self.metadata,
        }
    }
}

fn host_roots(agent: &AgentManifest) -> Vec<SessionHostRoot> {
    agent
        .session_roots()
        .into_iter()
        .map(|root| SessionHostRoot {
            id: root.id,
            kind: root.kind,
            path: root.path,
            extensions: root.extensions,
        })
        .collect()
}

fn provider_id(agent: &AgentManifest) -> String {
    format!("agent:{}", agent.id)
}

fn require_sessions(agent: &AgentManifest) -> Result<(), String> {
    if agent.sessions.is_none() {
        return Err(format!(
            "Agent CLI '{}' does not declare session roots",
            agent.id
        ));
    }
    Ok(())
}

fn map_meta_records(
    agent: &AgentManifest,
    records: Vec<AgentSessionMetaRecord>,
    query: Option<&str>,
) -> Vec<SessionMeta> {
    let provider = provider_id(agent);
    let query = query
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_ascii_lowercase);
    let mut sessions: Vec<SessionMeta> = records
        .into_iter()
        .filter(|record| !record.source_path.trim().is_empty())
        .map(|record| SessionMeta {
            provider_id: provider.clone(),
            session_id: record.session_id.trim().to_string(),
            title: record.title.filter(|value| !value.trim().is_empty()),
            summary: record.summary.filter(|value| !value.trim().is_empty()),
            project_dir: record.project_dir.filter(|value| !value.trim().is_empty()),
            created_at: record.created_at,
            last_active_at: record.last_active_at,
            source_path: record.source_path,
            resume_command: record
                .resume_command
                .filter(|value| !value.trim().is_empty()),
            runtime_source: Some("local".to_string()),
            runtime_distro: None,
        })
        .collect();

    if let Some(query) = query {
        sessions.retain(|session| {
            [
                Some(session.session_id.as_str()),
                session.title.as_deref(),
                session.summary.as_deref(),
                session.project_dir.as_deref(),
                Some(session.source_path.as_str()),
            ]
            .into_iter()
            .flatten()
            .any(|value| value.to_ascii_lowercase().contains(&query))
        });
    }

    sessions.sort_by(|left, right| {
        right
            .last_active_at
            .unwrap_or(0)
            .cmp(&left.last_active_at.unwrap_or(0))
            .then_with(|| {
                right
                    .created_at
                    .unwrap_or(0)
                    .cmp(&left.created_at.unwrap_or(0))
            })
            .then_with(|| left.source_path.cmp(&right.source_path))
    });
    sessions.truncate(MAX_SESSIONS_PER_CALL);
    sessions
}

/// Call the plugin's `listSessions({ limit, query })` and normalize the rows.
pub fn scan_agent_sessions(
    agent: &AgentManifest,
    limit: usize,
    query: Option<&str>,
) -> Result<Vec<SessionMeta>, String> {
    require_sessions(agent)?;
    let roots = host_roots(agent);
    let input = json!({
        "limit": limit.clamp(1, MAX_SESSIONS_PER_CALL),
        "query": query.unwrap_or("").trim(),
    });
    let Some(value) = sandbox::call_session_function(&agent.entry, &roots, "listSessions", &input)?
    else {
        return Err(format!(
            "Agent CLI '{}' declares sessions but does not export listSessions",
            agent.id
        ));
    };
    let records: Vec<AgentSessionMetaRecord> = serde_json::from_value(value)
        .map_err(|error| format!("Agent CLI listSessions returned invalid JSON: {error}"))?;
    Ok(map_meta_records(agent, records, query))
}

/// Call `searchSessions({ query })` when exported, otherwise fall back to
/// `listSessions` plus a host-side metadata match.
pub fn search_agent_session_matches(
    agent: &AgentManifest,
    query: &str,
) -> Result<Vec<SessionMeta>, String> {
    require_sessions(agent)?;
    let roots = host_roots(agent);
    let input = json!({ "query": query.trim() });
    if let Some(value) =
        sandbox::call_session_function(&agent.entry, &roots, "searchSessions", &input)?
    {
        let records: Vec<AgentSessionMetaRecord> = serde_json::from_value(value)
            .map_err(|error| format!("Agent CLI searchSessions returned invalid JSON: {error}"))?;
        let mut sessions = map_meta_records(agent, records, None);
        sessions.truncate(MAX_SEARCH_RESULTS);
        return Ok(sessions);
    }
    let mut sessions = scan_agent_sessions(agent, MAX_SEARCH_RESULTS, Some(query))?;
    sessions.truncate(MAX_SEARCH_RESULTS);
    Ok(sessions)
}

/// Call the plugin's `loadSessionMessages({ sourcePath })`.
pub fn load_agent_session_messages(
    agent: &AgentManifest,
    source_path: &str,
) -> Result<Vec<SessionMessage>, String> {
    require_sessions(agent)?;
    let roots = host_roots(agent);
    let input = json!({ "sourcePath": source_path });
    let Some(value) =
        sandbox::call_session_function(&agent.entry, &roots, "loadSessionMessages", &input)?
    else {
        return Err(format!(
            "Agent CLI '{}' declares sessions but does not export loadSessionMessages",
            agent.id
        ));
    };
    let records: Vec<AgentSessionMessageRecord> = serde_json::from_value(value)
        .map_err(|error| format!("Agent CLI loadSessionMessages returned invalid JSON: {error}"))?;
    let mut messages: Vec<SessionMessage> = records
        .into_iter()
        .map(AgentSessionMessageRecord::into_message)
        .collect();
    messages.truncate(MAX_SESSION_MESSAGES);
    assign_missing_message_ids(&mut messages, &provider_id(agent));
    Ok(messages)
}

/// Find the list row that owns `source_path`, or synthesize a minimal one when
/// the plugin's list no longer contains it (the detail page must still open).
pub fn agent_session_meta_for_source(
    agent: &AgentManifest,
    source_path: &str,
) -> Result<SessionMeta, String> {
    let sessions = scan_agent_sessions(agent, MAX_SESSIONS_PER_CALL, None)?;
    if let Some(session) = sessions
        .into_iter()
        .find(|session| session.source_path == source_path)
    {
        return Ok(session);
    }
    Ok(SessionMeta {
        provider_id: provider_id(agent),
        session_id: source_path.to_string(),
        title: None,
        summary: None,
        project_dir: None,
        created_at: None,
        last_active_at: None,
        source_path: source_path.to_string(),
        resume_command: None,
        runtime_source: Some("local".to_string()),
        runtime_distro: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::agent_rt::{self, AgentSource};
    use std::path::{Path, PathBuf};

    const SESSION_PLUGIN_JS: &str = r#"
        export function listSessions({ limit }) {
          const rows = host.sqliteQuery(
            "db",
            "SELECT id, title, payload FROM sessions ORDER BY id",
            [],
          );
          const sqlite = rows.map((row) => ({
            sessionId: row.id,
            title: row.title,
            summary: row.payload,
            sourcePath: "sqlite:" + row.id,
            lastActiveAt: 1700000000000,
            createdAt: 1690000000000,
          }));
          const files = host.listFiles("logs", "", 20);
          const jsonl = files.map((file) => ({
            sessionId: file.relPath.replace(/\.jsonl$/, ""),
            title: "JSONL " + file.relPath,
            sourcePath: "jsonl:" + file.relPath,
            lastActiveAt: file.modifiedMs,
          }));
          return sqlite.concat(jsonl).slice(0, limit);
        }

        export function loadSessionMessages({ sourcePath }) {
          const path = String(sourcePath);
          if (path.startsWith("jsonl:")) {
            const text = host.readFileText("logs", path.slice("jsonl:".length), 1048576);
            return String(text)
              .split("\n")
              .filter((line) => line.trim())
              .map((line) => JSON.parse(line));
          }
          const id = path.slice("sqlite:".length);
          const rows = host.sqliteQuery(
            "db",
            "SELECT id, title, payload FROM sessions WHERE id = ?",
            [id],
          );
          return rows.map((row) => ({
            role: "user",
            content: row.title + " / " + row.payload,
          }));
        }

        export function blobRows() {
          return host.sqliteQuery(
            "db",
            "SELECT id, payload AS body FROM sessions ORDER BY id",
            [],
          );
        }
        export function deleteRows() {
          return host.sqliteQuery("db", "DELETE FROM sessions", []);
        }
        export function insertRow() {
          return host.sqliteQuery(
            "db",
            "INSERT INTO sessions VALUES ('x', 'x', 'x')",
            [],
          );
        }
        export function semicolon() {
          return host.sqliteQuery(
            "db",
            "SELECT id FROM sessions; SELECT id FROM sessions",
            [],
          );
        }
        export function escapeList() {
          return host.listFiles("logs", "../", 10);
        }
        export function escapeRead() {
          return host.readFileText("logs", "../secret.txt", 100);
        }
        export function missingFile() {
          return { text: host.readFileText("logs", "missing.jsonl", 100) };
        }
    "#;

    fn fixture_agent(home: &Path, entry_source: &str) -> AgentManifest {
        let package = home.join("package");
        std::fs::create_dir_all(&package).unwrap();
        let entry = package.join("agent.js");
        std::fs::write(&entry, entry_source).unwrap();
        let value = serde_json::json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
            "sessions": {
                "readOnly": true,
                "roots": [
                    { "id": "db", "kind": "sqlite", "path": "~/.demo/sessions.db" },
                    {
                        "id": "logs",
                        "kind": "dir",
                        "path": "~/.demo/logs",
                        "extensions": ["jsonl"]
                    }
                ]
            }
        });
        agent_rt::manifest_from_agent_value(
            &package,
            &entry,
            &value,
            home,
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .expect("agent manifest")
    }

    fn fixture_home(home: &Path) -> PathBuf {
        let root = home.join(".demo");
        std::fs::create_dir_all(root.join("logs")).unwrap();
        {
            let connection = rusqlite::Connection::open(root.join("sessions.db")).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, payload BLOB);",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO sessions (id, title, payload) VALUES (?1, ?2, ?3)",
                    rusqlite::params!["s1", "Hello", b"blob-text".as_slice()],
                )
                .unwrap();
        }
        std::fs::write(
            root.join("logs/a.jsonl"),
            "{\"role\":\"user\",\"content\":\"first\"}\n{\"role\":\"assistant\",\"content\":\"reply\"}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("logs/second.jsonl"),
            "{\"role\":\"user\",\"content\":\"the second session\"}\n",
        )
        .unwrap();
        std::fs::write(root.join("secret.txt"), "do not read").unwrap();
        root
    }

    #[test]
    fn sqlite_host_is_read_only_and_decodes_blobs() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fixture_home(home);
        let agent = fixture_agent(home, SESSION_PLUGIN_JS);
        let roots = host_roots(&agent);

        let blob_rows = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "blobRows",
            &serde_json::json!({}),
        )
        .expect("host call")
        .expect("value");
        assert_eq!(blob_rows[0]["body"], "blob-text");

        let delete_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "deleteRows",
            &serde_json::json!({}),
        )
        .expect_err("DELETE must be rejected");
        assert!(
            delete_error.contains("SELECT") || delete_error.contains("DELETE"),
            "{delete_error}"
        );

        let insert_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "insertRow",
            &serde_json::json!({}),
        )
        .expect_err("INSERT must be rejected");
        assert!(
            insert_error.contains("SELECT") || insert_error.contains("INSERT"),
            "{insert_error}"
        );

        let semicolon_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "semicolon",
            &serde_json::json!({}),
        )
        .expect_err("semicolons must be rejected");
        assert!(semicolon_error.contains("semicolon"), "{semicolon_error}");
    }

    #[test]
    fn directory_host_rejects_escapes_and_missing_files_are_null() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fixture_home(home);
        let agent = fixture_agent(home, SESSION_PLUGIN_JS);
        let roots = host_roots(&agent);

        let list_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "escapeList",
            &serde_json::json!({}),
        )
        .expect_err("listFiles must reject '..'");
        assert!(
            list_error.contains("must not contain") || list_error.contains("escapes"),
            "{list_error}"
        );

        let read_error = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "escapeRead",
            &serde_json::json!({}),
        )
        .expect_err("readFileText must reject '..'");
        assert!(
            read_error.contains("must not contain") || read_error.contains("escapes"),
            "{read_error}"
        );

        let missing = sandbox::call_session_function(
            &agent.entry,
            &roots,
            "missingFile",
            &serde_json::json!({}),
        )
        .expect("missing file")
        .expect("value");
        assert_eq!(missing["text"], Value::Null);
    }

    #[test]
    fn the_builtin_antigravity_app_parses_multibyte_sessions() {
        use crate::plugins::agent_rt::ensure_and_discover_builtin_agents;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let db_dir = home.join(".gemini").join("antigravity");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join("conversation_summaries.db");
        {
            let connection = rusqlite::Connection::open(&db_path).unwrap();
            connection
                .execute_batch(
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
                .unwrap();
            connection
                .execute(
                    "INSERT INTO conversation_summaries (
                        conversation_id, title, preview, last_modified_time,
                        workspace_uris, source, last_user_input_time
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![
                        "中文-会话",
                        "中文会话",
                        "预览：请检查这个错误",
                        "2026-12-01 04:28:22.5768766+00:00",
                        r#"["file:///d:/GitHub/ai-toolbox"]"#,
                        "",
                        "2026-11-30 10:00:00+00:00",
                    ],
                )
                .unwrap();
            // UTF-8 byte offsets: "你好，世界。" is 18 bytes, "收到。" is 9.
            let user_body = "你好，世界。第二句";
            let agent_body = "收到。马上处理";
            assert_eq!("你好，世界。".as_bytes().len(), 18);
            assert_eq!("收到。".as_bytes().len(), 9);
            connection
                .execute(
                    "INSERT INTO conversations_fts_content (c0, c1, c8, c9, c13, c14) \
                     VALUES (?1, 0, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        "中文-会话",
                        // The App stores offsets as BLOBs; bind bytes so the
                        // host's `CAST(... AS TEXT)` path is exercised.
                        r#"[[0,0],[2,18]]"#.as_bytes().to_vec(),
                        r#"[[1,0],[3,9]]"#.as_bytes().to_vec(),
                        user_body,
                        agent_body,
                    ],
                )
                .unwrap();
        }

        let paths =
            crate::plugins::paths::PluginPaths::new(temp.path().join("app-data"));
        let discovery = ensure_and_discover_builtin_agents(&paths, &home);
        assert!(discovery.errors.is_empty());
        let agent = discovery
            .agents
            .iter()
            .find(|agent| agent.id == "antigravity_app")
            .expect("builtin App agent");

        let sessions = scan_agent_sessions(agent, 50, None).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "中文-会话");
        assert_eq!(sessions[0].title.as_deref(), Some("中文会话"));
        assert_eq!(
            sessions[0].project_dir.as_deref(),
            Some("d:/GitHub/ai-toolbox")
        );
        assert_eq!(sessions[0].last_active_at, Some(1796099302576));

        let messages =
            load_agent_session_messages(agent, "antigravity_app:中文-会话").unwrap();
        let summary: Vec<(&str, &str)> = messages
            .iter()
            .map(|message| (message.role.as_str(), message.content.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("user", "你好，世界。"),
                ("assistant", "收到。"),
                ("user", "第二句"),
                ("assistant", "马上处理"),
            ]
        );

        // Full-text search reaches the Chinese body, not just metadata.
        let matches = search_agent_session_matches(agent, "马上").unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].session_id, "中文-会话");
    }

    #[test]
    fn list_and_load_end_to_end_produce_shared_shapes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fixture_home(home);
        let agent = fixture_agent(home, SESSION_PLUGIN_JS);

        let sessions = scan_agent_sessions(&agent, 50, None).unwrap();
        // One SQLite row plus two JSONL files.
        assert_eq!(sessions.len(), 3);
        assert!(sessions
            .iter()
            .all(|session| session.provider_id == "agent:demo"));
        let sqlite = sessions
            .iter()
            .find(|session| session.source_path == "sqlite:s1")
            .expect("sqlite session");
        assert_eq!(sqlite.session_id, "s1");
        assert_eq!(sqlite.title.as_deref(), Some("Hello"));
        // The BLOB column is transparently decoded, never rendered as bytes.
        assert_eq!(sqlite.summary.as_deref(), Some("blob-text"));
        assert_eq!(sqlite.last_active_at, Some(1700000000000));

        let messages = load_agent_session_messages(&agent, "sqlite:s1").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content, "Hello / blob-text");
        assert_eq!(messages[0].id.as_deref(), Some("agent:demo-message-000000"));

        let jsonl_messages = load_agent_session_messages(&agent, "jsonl:a.jsonl").unwrap();
        assert_eq!(jsonl_messages.len(), 2);
        assert_eq!(jsonl_messages[0].content, "first");
        assert_eq!(jsonl_messages[1].role, "assistant");

        let matches = search_agent_session_matches(&agent, "second").unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].source_path, "jsonl:second.jsonl");

        let meta = agent_session_meta_for_source(&agent, "jsonl:a.jsonl").unwrap();
        assert_eq!(meta.session_id, "a");
    }
}
