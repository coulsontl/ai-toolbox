//! Lightweight persistence for asynchronous video generation tasks.
//!
//! Each task is a `plugin_entity` row with kind `video_task`, so no physical
//! schema migration is needed. Rows are only kept for routing and ownership
//! checks: the task status itself always lives at the upstream provider.

use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use serde_json::{json, Value};

use crate::db::helpers::{db_delete, db_get, db_list, db_put};
use crate::db::schema::{DbTable, PluginEntityKind};
use crate::db::SqliteDbState;
use crate::plugins::custom_channels::ChannelEndpointFormat;

/// Old task rows are pruned lazily whenever a new task is recorded.
const VIDEO_TASK_RETENTION_DAYS: i64 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VideoTaskRecord {
    /// Client-visible task id; also the row primary key.
    pub task_id: String,
    pub channel_id: String,
    pub endpoint_format: ChannelEndpointFormat,
    pub upstream_task_id: String,
    pub requested_model: String,
    pub upstream_model: String,
    pub api_key_id: Option<String>,
    /// The plugin provider account that created the task, when it went
    /// through a plugin channel.
    pub account_key: Option<String>,
    /// RFC3339 timestamp.
    pub created_at: String,
}

fn video_task_table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::VideoTask)
}

pub(super) fn put_video_task(
    db: &SqliteDbState,
    record: &VideoTaskRecord,
) -> Result<(), String> {
    let payload = json!({
        "task_id": record.task_id,
        "channel_id": record.channel_id,
        "endpoint_format": record.endpoint_format.protocol(),
        "upstream_task_id": record.upstream_task_id,
        "requested_model": record.requested_model,
        "upstream_model": record.upstream_model,
        "api_key_id": record.api_key_id,
        "account_key": record.account_key,
        "created_at": record.created_at,
    });
    db.with_conn(|conn| {
        let table = video_task_table();
        db_put(conn, table.clone(), &record.task_id, &payload)?;
        prune_expired_video_tasks(conn, &table, Utc::now())?;
        Ok(())
    })
}

pub(super) fn get_video_task(
    db: &SqliteDbState,
    task_id: &str,
) -> Result<Option<VideoTaskRecord>, String> {
    let row = db.with_conn(|conn| db_get(conn, video_task_table(), task_id))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let endpoint_format = row
        .get("endpoint_format")
        .and_then(Value::as_str)
        .and_then(ChannelEndpointFormat::from_protocol)
        .ok_or_else(|| format!("Stored video task '{task_id}' has an unsupported endpoint format"))?;
    let required = |field: &str| {
        row.get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("Stored video task '{task_id}' is missing '{field}'"))
    };
    Ok(Some(VideoTaskRecord {
        task_id: row
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| task_id.to_string()),
        channel_id: required("channel_id")?,
        endpoint_format,
        upstream_task_id: required("upstream_task_id")?,
        requested_model: required("requested_model")?,
        upstream_model: required("upstream_model")?,
        api_key_id: row
            .get("api_key_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        // Older rows predate account binding: a missing or blank value is a
        // plain `None`, never an error.
        account_key: row
            .get("account_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        created_at: required("created_at")?,
    }))
}

pub(super) fn delete_video_task(db: &SqliteDbState, task_id: &str) -> Result<bool, String> {
    db.with_conn(|conn| db_delete(conn, video_task_table(), task_id))
}

fn prune_expired_video_tasks(
    conn: &Connection,
    table: &DbTable,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let cutoff = now - Duration::days(VIDEO_TASK_RETENTION_DAYS);
    let rows = db_list(conn, table.clone(), None)?;
    for row in rows {
        let Some(created_at) = row.get("created_at").and_then(Value::as_str) else {
            continue;
        };
        let Ok(created_at) = DateTime::parse_from_rfc3339(created_at) else {
            continue;
        };
        if created_at.with_timezone(&Utc) >= cutoff {
            continue;
        }
        let row_id = row
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| row.get("task_id").and_then(Value::as_str));
        if let Some(row_id) = row_id {
            db_delete(conn, table.clone(), row_id)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(task_id: &str) -> VideoTaskRecord {
        VideoTaskRecord {
            task_id: task_id.to_string(),
            channel_id: "channel-1".to_string(),
            endpoint_format: ChannelEndpointFormat::OpenAiVideo,
            upstream_task_id: "upstream-1".to_string(),
            requested_model: "public-video".to_string(),
            upstream_model: "vendor-video".to_string(),
            api_key_id: Some("key-1".to_string()),
            account_key: Some("account-a".to_string()),
            created_at: Utc::now().to_rfc3339(),
        }
    }

    #[test]
    fn video_task_account_key_round_trips() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let record = sample_record("task-account");
        put_video_task(&db, &record).unwrap();
        let stored = get_video_task(&db, "task-account")
            .unwrap()
            .expect("stored task");
        assert_eq!(stored, record);
        assert_eq!(stored.account_key.as_deref(), Some("account-a"));

        let without_account = VideoTaskRecord {
            account_key: None,
            ..sample_record("task-no-account")
        };
        put_video_task(&db, &without_account).unwrap();
        let stored = get_video_task(&db, "task-no-account")
            .unwrap()
            .expect("stored task");
        assert_eq!(stored.account_key, None);
    }

    #[test]
    fn legacy_video_task_without_account_key_reads_as_none() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        db.with_conn(|conn| {
            db_put(
                conn,
                video_task_table(),
                "legacy-task",
                &json!({
                    "task_id": "legacy-task",
                    "channel_id": "channel-1",
                    "endpoint_format": ChannelEndpointFormat::OpenAiVideo.protocol(),
                    "upstream_task_id": "upstream-legacy",
                    "requested_model": "public-video",
                    "upstream_model": "vendor-video",
                    "api_key_id": null,
                    "created_at": Utc::now().to_rfc3339(),
                }),
            )
        })
        .unwrap();
        let stored = get_video_task(&db, "legacy-task")
            .unwrap()
            .expect("legacy task");
        assert_eq!(stored.account_key, None);
        assert_eq!(stored.api_key_id, None);
        assert_eq!(stored.upstream_task_id, "upstream-legacy");
    }

    #[test]
    fn blank_account_key_reads_as_none() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        db.with_conn(|conn| {
            db_put(
                conn,
                video_task_table(),
                "blank-account-task",
                &json!({
                    "task_id": "blank-account-task",
                    "channel_id": "channel-1",
                    "endpoint_format": ChannelEndpointFormat::OpenAiVideo.protocol(),
                    "upstream_task_id": "upstream-blank",
                    "requested_model": "public-video",
                    "upstream_model": "vendor-video",
                    "api_key_id": "key-1",
                    "account_key": "  ",
                    "created_at": Utc::now().to_rfc3339(),
                }),
            )
        })
        .unwrap();
        let stored = get_video_task(&db, "blank-account-task")
            .unwrap()
            .expect("stored task");
        assert_eq!(stored.account_key, None);
        assert_eq!(stored.api_key_id.as_deref(), Some("key-1"));
    }
}
