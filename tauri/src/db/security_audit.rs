use rusqlite::types::Value;
use rusqlite::{params, params_from_iter};
use serde::{Deserialize, Serialize};

use super::SqliteDbState;

const MAX_USER_AGENT_CHARS: usize = 256;
/// Rolling retention cap for `security_audit_logs`. Every write trims rows
/// beyond this newest-N window, so the table cannot grow without bound.
pub const MAX_SECURITY_AUDIT_ROWS: usize = 5000;
const DEFAULT_AUDIT_QUERY_LIMIT: usize = 200;
const MAX_AUDIT_QUERY_LIMIT: usize = 500;

/// A security-audit event written to `security_audit_logs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecurityAuditEvent {
    pub event_type: String,
    pub actor: Option<String>,
    pub client_ip: Option<String>,
    pub user_agent: Option<String>,
    pub target: Option<String>,
    pub outcome: String,
    pub detail_json: Option<serde_json::Value>,
}

/// A row read back from `security_audit_logs`.
///
/// Serialized in camelCase to match the frontend `SecurityAuditRecord` shape;
/// `detailJson` is emitted as the stored JSON text (the frontend parses the
/// string itself), while the Rust field stays a decoded JSON value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityAuditRecord {
    pub id: i64,
    pub created_at: i64,
    pub event_type: String,
    pub actor: Option<String>,
    pub client_ip: Option<String>,
    pub user_agent: Option<String>,
    pub target: Option<String>,
    pub outcome: String,
    #[serde(
        default,
        serialize_with = "serialize_detail_json_as_text",
        deserialize_with = "deserialize_detail_json"
    )]
    pub detail_json: Option<serde_json::Value>,
}

fn serialize_detail_json_as_text<S>(
    value: &Option<serde_json::Value>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match value {
        Some(value) => serializer.serialize_some(&value.to_string()),
        None => serializer.serialize_none(),
    }
}

fn deserialize_detail_json<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| match value {
        serde_json::Value::String(text) => serde_json::from_str(&text).ok(),
        other => Some(other),
    }))
}

/// Normalize a `User-Agent` header for storage: fold line breaks/tabs to a
/// single space, drop other control characters, trim, truncate to 256 chars,
/// and treat an empty result as absent.
pub fn sanitize_user_agent(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let mut sanitized = String::new();
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_control() {
            if matches!(ch, '\r' | '\n' | '\t') {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if !sanitized.is_empty() && !sanitized.ends_with(' ') && ch != ' ' {
                sanitized.push(' ');
            }
            pending_space = false;
        }
        sanitized.push(ch);
    }
    let trimmed = sanitized.trim();
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(MAX_USER_AGENT_CHARS).collect();
    let truncated = truncated.trim_end();
    if truncated.is_empty() {
        None
    } else {
        Some(truncated.to_string())
    }
}

/// Best-effort append of a security-audit event. Failures are logged and never
/// propagate to the caller's business flow.
pub fn record_security_audit_event(db: &SqliteDbState, event: SecurityAuditEvent) {
    let created_at = chrono::Utc::now().timestamp();
    let sanitized_user_agent = sanitize_user_agent(event.user_agent.as_deref());
    let detail_json = event.detail_json.map(|value| value.to_string());
    let result = db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO security_audit_logs (
                created_at, event_type, actor, client_ip, user_agent, target, outcome, detail_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                created_at,
                event.event_type,
                event.actor,
                event.client_ip,
                sanitized_user_agent,
                event.target,
                event.outcome,
                detail_json,
            ],
        )
        .map_err(|error| format!("Failed to insert security audit event: {error}"))?;
        // Keep only the newest `MAX_SECURITY_AUDIT_ROWS` rows. The subquery
        // returns the id of the first row beyond the window (NULL when the
        // table is still small, in which case nothing is deleted).
        conn.execute(
            "DELETE FROM security_audit_logs
             WHERE id <= (
                 SELECT id FROM security_audit_logs
                 ORDER BY id DESC
                 LIMIT 1 OFFSET ?1
             )",
            [MAX_SECURITY_AUDIT_ROWS as i64],
        )
        .map(|_| ())
        .map_err(|error| format!("Failed to trim security audit events: {error}"))
    });
    if let Err(error) = result {
        log::warn!("[SecurityAudit] {error}");
    }
}

fn read_security_audit_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<SecurityAuditRecord> {
    let detail_json: Option<String> = row.get(8)?;
    Ok(SecurityAuditRecord {
        id: row.get(0)?,
        created_at: row.get(1)?,
        event_type: row.get(2)?,
        actor: row.get(3)?,
        client_ip: row.get(4)?,
        user_agent: row.get(5)?,
        target: row.get(6)?,
        outcome: row.get(7)?,
        detail_json: detail_json.and_then(|text| serde_json::from_str(&text).ok()),
    })
}

const SELECT_SECURITY_AUDIT_COLUMNS: &str =
    "SELECT id, created_at, event_type, actor, client_ip, user_agent,
            target, outcome, detail_json
     FROM security_audit_logs";

/// Read the most recent security-audit rows, newest first.
pub fn list_recent_security_audit_events(
    db: &SqliteDbState,
    limit: usize,
) -> Result<Vec<SecurityAuditRecord>, String> {
    let limit = limit.min(1000) as i64;
    db.with_conn(|conn| {
        let mut statement = conn
            .prepare(&format!(
                "{SELECT_SECURITY_AUDIT_COLUMNS}
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?1"
            ))
            .map_err(|error| format!("Failed to prepare security audit query: {error}"))?;
        let rows = statement
            .query_map([limit], read_security_audit_record)
            .map_err(|error| format!("Failed to query security audit events: {error}"))?;
        let mut records = Vec::new();
        for row in rows {
            records.push(
                row.map_err(|error| format!("Failed to read security audit event: {error}"))?,
            );
        }
        Ok(records)
    })
}

/// Category filter clause for [`query_security_audit_events`].
fn audit_category_clause(category: Option<&str>) -> Option<&'static str> {
    match category {
        Some("panel") => Some("event_type LIKE 'panel.%'"),
        Some("access") => Some("event_type LIKE 'security.%'"),
        Some("keys_gateway") => {
            Some("(event_type LIKE 'api_key.%' OR event_type LIKE 'gateway.%')")
        }
        Some("system") => Some(
            "(event_type LIKE 'backup.%' OR event_type LIKE 'plugin.%' OR event_type LIKE 'control_api.%')",
        ),
        _ => None,
    }
}

/// Read-only filtered query over `security_audit_logs`, newest first.
///
/// `limit` is clamped to `1..=500` (`0` falls back to the default 200).
/// `category` accepts `None` / `""` / `"all"` (everything), `"panel"`
/// (`panel.*`), `"access"` (`security.*`), `"keys_gateway"` (`api_key.*` or
/// `gateway.*`) and `"system"` (`backup.*`, `plugin.*` or `control_api.*`).
/// A non-empty `search` matches case-insensitively as a plain substring over
/// the event type, actor, client IP, target, outcome and detail JSON (`INSTR`
/// keeps `%` and `_` literal, so user input cannot inject LIKE wildcards).
pub fn query_security_audit_events(
    db: &SqliteDbState,
    limit: usize,
    category: Option<&str>,
    search: Option<&str>,
) -> Result<Vec<SecurityAuditRecord>, String> {
    let limit = if limit == 0 {
        DEFAULT_AUDIT_QUERY_LIMIT
    } else {
        limit.clamp(1, MAX_AUDIT_QUERY_LIMIT)
    } as i64;
    let normalized_category = category
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty() && value != "all");
    let search = search.map(str::trim).filter(|value| !value.is_empty());

    let mut sql = String::from(SELECT_SECURITY_AUDIT_COLUMNS);
    let mut clauses: Vec<&str> = Vec::new();
    if let Some(clause) = audit_category_clause(normalized_category.as_deref()) {
        clauses.push(clause);
    }
    if search.is_some() {
        clauses.push(
            "(INSTR(LOWER(COALESCE(event_type, '')), LOWER(?1)) > 0
              OR INSTR(LOWER(COALESCE(actor, '')), LOWER(?1)) > 0
              OR INSTR(LOWER(COALESCE(client_ip, '')), LOWER(?1)) > 0
              OR INSTR(LOWER(COALESCE(target, '')), LOWER(?1)) > 0
              OR INSTR(LOWER(COALESCE(outcome, '')), LOWER(?1)) > 0
              OR INSTR(LOWER(COALESCE(detail_json, '')), LOWER(?1)) > 0)",
        );
    }
    if !clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
    }
    let limit_placeholder = if search.is_some() { "?2" } else { "?1" };
    sql.push_str(&format!(" ORDER BY id DESC LIMIT {limit_placeholder}"));

    let mut values: Vec<Value> = Vec::with_capacity(2);
    if let Some(search) = search {
        values.push(Value::Text(search.to_string()));
    }
    values.push(Value::Integer(limit));

    db.with_conn(|conn| {
        let mut statement = conn
            .prepare(&sql)
            .map_err(|error| format!("Failed to prepare security audit query: {error}"))?;
        let rows = statement
            .query_map(params_from_iter(values), read_security_audit_record)
            .map_err(|error| format!("Failed to query security audit events: {error}"))?;
        let mut records = Vec::new();
        for row in rows {
            records.push(
                row.map_err(|error| format!("Failed to read security audit event: {error}"))?,
            );
        }
        Ok(records)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_user_agent_folds_controls_and_truncates() {
        assert_eq!(sanitize_user_agent(None), None);
        assert_eq!(sanitize_user_agent(Some("   \r\n\t ")), None);
        assert_eq!(
            sanitize_user_agent(Some("  curl/8.0\r\nX-Test\tvalue\u{0007} ")),
            Some("curl/8.0 X-Test value".to_string())
        );
        let long = "a".repeat(400);
        let sanitized = sanitize_user_agent(Some(&long)).expect("non-empty");
        assert_eq!(sanitized.chars().count(), 256);
        let multi_byte = "用".repeat(300);
        let sanitized = sanitize_user_agent(Some(&multi_byte)).expect("non-empty");
        assert_eq!(sanitized.chars().count(), 256);
    }

    #[test]
    fn record_and_list_security_audit_events() {
        let db = SqliteDbState::in_memory_for_test().expect("open test db");
        record_security_audit_event(
            &db,
            SecurityAuditEvent {
                event_type: "api_key.create".to_string(),
                actor: Some("tester".to_string()),
                client_ip: Some("127.0.0.1".to_string()),
                user_agent: Some("agent\r\nv1".to_string()),
                target: Some("key-1".to_string()),
                outcome: "success".to_string(),
                detail_json: Some(serde_json::json!({ "name": "demo" })),
            },
        );
        record_security_audit_event(
            &db,
            SecurityAuditEvent {
                event_type: "api_key.delete".to_string(),
                actor: None,
                client_ip: None,
                user_agent: None,
                target: Some("key-2".to_string()),
                outcome: "success".to_string(),
                detail_json: None,
            },
        );

        let records = list_recent_security_audit_events(&db, 10).expect("list events");
        assert_eq!(records.len(), 2);
        let create = records
            .iter()
            .find(|record| record.event_type == "api_key.create")
            .expect("create event");
        assert_eq!(create.user_agent.as_deref(), Some("agent v1"));
        assert_eq!(create.target.as_deref(), Some("key-1"));
        assert_eq!(
            create.detail_json,
            Some(serde_json::json!({ "name": "demo" }))
        );
        assert!(create.created_at > 0);
        let limited = list_recent_security_audit_events(&db, 1).expect("limited events");
        assert_eq!(limited.len(), 1);
    }

    #[test]
    fn record_security_audit_event_is_best_effort_when_table_missing() {
        let db = SqliteDbState::in_memory_for_test().expect("open test db");
        db.with_conn(|conn| {
            conn.execute_batch("DROP TABLE security_audit_logs;")
                .map_err(|error| error.to_string())
        })
        .expect("drop audit table");
        record_security_audit_event(
            &db,
            SecurityAuditEvent {
                event_type: "api_key.create".to_string(),
                actor: None,
                client_ip: None,
                user_agent: None,
                target: None,
                outcome: "success".to_string(),
                detail_json: None,
            },
        );
        assert!(list_recent_security_audit_events(&db, 10).is_err());
    }

    fn test_event(event_type: &str, target: Option<&str>, detail: Option<serde_json::Value>) -> SecurityAuditEvent {
        SecurityAuditEvent {
            event_type: event_type.to_string(),
            actor: None,
            client_ip: None,
            user_agent: None,
            target: target.map(str::to_string),
            outcome: "success".to_string(),
            detail_json: detail,
        }
    }

    fn seed_query_fixture(db: &SqliteDbState) {
        let mut first = test_event(
            "panel.login",
            Some("panel"),
            Some(serde_json::json!({ "note": "alpha_beta" })),
        );
        first.actor = Some("Alice".to_string());
        first.client_ip = Some("10.0.0.5".to_string());
        record_security_audit_event(db, first);

        let mut second = test_event("security.rate_limited", Some("gateway"), None);
        second.client_ip = Some("192.168.1.9".to_string());
        second.outcome = "denied".to_string();
        record_security_audit_event(db, second);

        let mut third = test_event(
            "api_key.create",
            Some("key-1"),
            Some(serde_json::json!({ "name": "Demo_Key" })),
        );
        third.actor = Some("ops".to_string());
        record_security_audit_event(db, third);

        let mut fourth = test_event(
            "gateway.route_denied",
            Some("model-router"),
            Some(serde_json::json!({ "reason": "no_route" })),
        );
        fourth.outcome = "denied".to_string();
        record_security_audit_event(db, fourth);

        let mut fifth = test_event(
            "backup.restore",
            Some("webdav"),
            Some(serde_json::json!({ "error": "boom" })),
        );
        fifth.outcome = "failure".to_string();
        record_security_audit_event(db, fifth);

        record_security_audit_event(
            db,
            test_event(
                "plugin.install",
                Some("demo-plugin"),
                Some(serde_json::json!({ "packageName": "demo" })),
            ),
        );
        record_security_audit_event(
            db,
            test_event(
                "control_api.approval",
                Some("plugins_update"),
                Some(serde_json::json!({ "riskLevel": "l1" })),
            ),
        );
    }

    #[test]
    fn query_security_audit_events_filters_by_category_and_search() {
        let db = SqliteDbState::in_memory_for_test().expect("open test db");
        seed_query_fixture(&db);

        let all = query_security_audit_events(&db, 200, None, None).expect("all events");
        assert_eq!(all.len(), 7);
        let ids: Vec<i64> = all.iter().map(|record| record.id).collect();
        let mut sorted = ids.clone();
        sorted.sort_by(|left, right| right.cmp(left));
        assert_eq!(ids, sorted, "records are returned newest (id DESC) first");
        assert_eq!(all[0].event_type, "control_api.approval");

        assert_eq!(
            query_security_audit_events(&db, 200, Some(""), None)
                .expect("empty category")
                .len(),
            7
        );
        assert_eq!(
            query_security_audit_events(&db, 200, Some("all"), None)
                .expect("all category")
                .len(),
            7
        );

        let category = |value: &str| {
            query_security_audit_events(&db, 200, Some(value), None)
                .expect("category query")
                .into_iter()
                .map(|record| record.event_type)
                .collect::<Vec<_>>()
        };
        assert_eq!(category("panel"), vec!["panel.login"]);
        assert_eq!(category("access"), vec!["security.rate_limited"]);
        assert_eq!(
            category("keys_gateway"),
            vec!["gateway.route_denied", "api_key.create"]
        );
        assert_eq!(
            category("system"),
            vec![
                "control_api.approval",
                "plugin.install",
                "backup.restore"
            ]
        );

        let search_hits = |term: &str| {
            query_security_audit_events(&db, 200, None, Some(term))
                .expect("search query")
                .into_iter()
                .map(|record| record.event_type)
                .collect::<Vec<_>>()
        };
        assert_eq!(search_hits("ALICE"), vec!["panel.login"]);
        assert_eq!(search_hits("demo_key"), vec!["api_key.create"]);
        assert_eq!(search_hits("192.168.1.9"), vec!["security.rate_limited"]);
        assert_eq!(search_hits("webdav"), vec!["backup.restore"]);
        // Search is a literal substring match: LIKE wildcards are not injected.
        assert!(search_hits("%").is_empty());
        // An unescaped LIKE pattern `%a_k%` would match "backup" ("ack").
        assert!(search_hits("a_k").is_empty());
        // Only rows that literally contain `_` match (not every row, as a
        // wildcard `_` would).
        let underscore_hits = search_hits("_");
        assert_eq!(underscore_hits.len(), 5);
        assert!(!underscore_hits.iter().any(|event_type| event_type == "backup.restore"));
        assert!(!underscore_hits.iter().any(|event_type| event_type == "plugin.install"));

        // Category and search combine with AND.
        let combined = query_security_audit_events(&db, 200, Some("keys_gateway"), Some("denied"))
            .expect("combined query");
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].event_type, "gateway.route_denied");

        // Limit clamping: requested limit is honoured, 0 falls back to the
        // default 200 and very large limits stay capped instead of erroring.
        let limited = query_security_audit_events(&db, 2, None, None).expect("limited query");
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].event_type, "control_api.approval");
        assert_eq!(
            query_security_audit_events(&db, 0, None, None)
                .expect("zero limit")
                .len(),
            7
        );
        assert_eq!(
            query_security_audit_events(&db, 10_000, None, None)
                .expect("huge limit")
                .len(),
            7
        );
    }

    #[test]
    fn query_security_audit_events_serializes_records_in_camel_case() {
        let db = SqliteDbState::in_memory_for_test().expect("open test db");
        let mut event = test_event(
            "api_key.reveal",
            Some("key-1"),
            Some(serde_json::json!({ "name": "demo" })),
        );
        event.actor = Some("tester".to_string());
        event.client_ip = Some("127.0.0.1".to_string());
        event.user_agent = Some("curl/8.0".to_string());
        record_security_audit_event(&db, event);

        let records = query_security_audit_events(&db, 10, None, None).expect("query");
        let value = serde_json::to_value(&records[0]).expect("serialize record");
        for key in [
            "id",
            "createdAt",
            "eventType",
            "actor",
            "clientIp",
            "userAgent",
            "target",
            "outcome",
            "detailJson",
        ] {
            assert!(value.get(key).is_some(), "missing camelCase key `{key}`: {value}");
        }
        assert!(value.get("event_type").is_none());
        assert_eq!(value["eventType"], "api_key.reveal");
        // The frontend expects the JSON detail as text and parses it itself.
        assert_eq!(
            value["detailJson"],
            serde_json::json!(r#"{"name":"demo"}"#)
        );
    }

    #[test]
    fn record_security_audit_event_trims_oldest_rows_beyond_retention_cap() {
        let db = SqliteDbState::in_memory_for_test().expect("open test db");
        db.with_conn(|conn| {
            conn.execute_batch(&format!(
                "WITH RECURSIVE seq(x) AS (
                     SELECT 1 UNION ALL SELECT x + 1 FROM seq WHERE x < {MAX_SECURITY_AUDIT_ROWS}
                 )
                 INSERT INTO security_audit_logs (created_at, event_type, outcome)
                 SELECT x, 'panel.seed', 'success' FROM seq;"
            ))
            .map_err(|error| error.to_string())
        })
        .expect("seed retention rows");

        let row_stats = |db: &SqliteDbState| -> (i64, i64, String) {
            db.with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*), MIN(id),
                            COALESCE((SELECT event_type FROM security_audit_logs ORDER BY id DESC LIMIT 1), '')
                     FROM security_audit_logs",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(|error| error.to_string())
            })
            .expect("row stats")
        };

        record_security_audit_event(&db, test_event("api_key.update", Some("key-1"), None));
        let (count, min_id, newest_event) = row_stats(&db);
        assert_eq!(count as usize, MAX_SECURITY_AUDIT_ROWS);
        assert_eq!(min_id, 2, "the oldest row was trimmed");
        assert_eq!(newest_event, "api_key.update");

        // Every further write keeps the cap by dropping exactly the oldest row.
        record_security_audit_event(&db, test_event("api_key.delete", Some("key-2"), None));
        let (count, min_id, newest_event) = row_stats(&db);
        assert_eq!(count as usize, MAX_SECURITY_AUDIT_ROWS);
        assert_eq!(min_id, 3);
        assert_eq!(newest_event, "api_key.delete");
    }
}
