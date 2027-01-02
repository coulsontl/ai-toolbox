//! Per-key usage statistics.
//!
//! Gateway usage lives in two places: recent detail rows in
//! `proxy_request_logs` and archived daily buckets in `usage_daily_rollups`
//! (written once detail rows age out). A key's totals must therefore merge both
//! sources. Costs are summed as `Decimal` strings instead of SQLite `SUM`,
//! which would convert the text columns to floats and lose precision.
//!
//! MCP tool calls are counted separately in `plugin_entity` /
//! `tool_usage_daily` (one row per key and local day, zero schema migration)
//! and merged into display summaries only; quota enforcement reads
//! [`api_key_model_usage_summary`] so tool calls never consume model quotas.

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;

use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone};
use rusqlite::Connection;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::db::helpers::{db_get, db_put};
use crate::db::schema::{DbTable, PluginEntityKind};
use crate::db::SqliteDbState;

use super::store;
use super::types::{
    PluginApiKeyToolUsageRow, PluginApiKeyUsageBreakdownRow, PluginApiKeyUsageDetail,
    PluginApiKeyUsageSummary,
};

/// One selectable usage window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiKeyUsageRange {
    Today,
    Last7Days,
    Last30Days,
    All,
}

impl ApiKeyUsageRange {
    /// Unknown values fall back to `all`, so a stale UI cannot produce an
    /// unbounded accidental empty state.
    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim).unwrap_or_default() {
            "today" => Self::Today,
            "last_7_days" => Self::Last7Days,
            "last_30_days" => Self::Last30Days,
            _ => Self::All,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Last7Days => "last_7_days",
            Self::Last30Days => "last_30_days",
            Self::All => "all",
        }
    }
}

/// Unix-second and local-date bounds for one range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RangeBounds {
    detail_start: Option<i64>,
    detail_end: Option<i64>,
    rollup_start: Option<String>,
    rollup_end: Option<String>,
}

impl RangeBounds {
    fn resolve(range: ApiKeyUsageRange, now: DateTime<Local>) -> Self {
        let today = now.date_naive();
        let start_date = match range {
            ApiKeyUsageRange::Today => Some(today),
            ApiKeyUsageRange::Last7Days => Some(today - Duration::days(6)),
            ApiKeyUsageRange::Last30Days => Some(today - Duration::days(29)),
            ApiKeyUsageRange::All => None,
        };
        let Some(start_date) = start_date else {
            return Self::default();
        };
        let format = "%Y-%m-%d";
        Self {
            detail_start: Some(local_midnight_seconds(start_date)),
            detail_end: Some(now.timestamp()),
            rollup_start: Some(start_date.format(format).to_string()),
            rollup_end: Some(today.format(format).to_string()),
        }
    }
}

#[derive(Default)]
struct Accumulator {
    request_count: u64,
    success_count: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    total_cost: Decimal,
}

impl Accumulator {
    fn add(
        &mut self,
        request_count: u64,
        success_count: u64,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_creation_tokens: u64,
        cost_values: &str,
    ) {
        self.request_count = self.request_count.saturating_add(request_count);
        self.success_count = self.success_count.saturating_add(success_count);
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(cache_creation_tokens);
        for value in cost_values.split('|') {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            if let Ok(cost) = Decimal::from_str(value) {
                self.total_cost += cost;
            }
        }
    }

    fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_creation_tokens)
    }

    fn summary(&self, last_used_at: Option<String>) -> PluginApiKeyUsageSummary {
        PluginApiKeyUsageSummary {
            request_count: self.request_count,
            success_count: self.success_count,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_creation_tokens: self.cache_creation_tokens,
            total_tokens: self.total_tokens(),
            total_cost_usd: format_cost(self.total_cost),
            last_used_at,
        }
    }
}

pub(crate) fn format_cost(value: Decimal) -> String {
    format!("{:.6}", value.round_dp(6))
}

/// Summary for a key with no usage rows: zero counters and the same formatted
/// zero cost [`api_key_usage_summary`] returns.
pub fn empty_api_key_usage_summary() -> PluginApiKeyUsageSummary {
    Accumulator::default().summary(None)
}

fn local_midnight_seconds(date: NaiveDate) -> i64 {
    let mut naive = date
        .and_hms_opt(0, 0, 0)
        .unwrap_or_else(|| date.and_hms_opt(12, 0, 0).expect("valid time"));
    for _ in 0..4 {
        if let Some(midnight) = Local.from_local_datetime(&naive).earliest() {
            return midnight.timestamp();
        }
        naive += Duration::hours(1);
    }
    date.and_hms_opt(0, 0, 0)
        .map(|naive| naive.and_utc().timestamp())
        .unwrap_or_default()
}

fn timestamp_to_rfc3339(timestamp: i64) -> Option<String> {
    Local
        .timestamp_opt(timestamp, 0)
        .earliest()
        .map(|value| value.to_rfc3339())
}

fn date_to_local_midnight_seconds(date: &str) -> Option<i64> {
    let date = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d").ok()?;
    Some(local_midnight_seconds(date))
}

#[cfg(test)]
fn date_to_rfc3339(date: &str) -> Option<String> {
    date_to_local_midnight_seconds(date).and_then(timestamp_to_rfc3339)
}

/// Stored per-key daily MCP tool call counters (`plugin_entity` /
/// `tool_usage_daily`, id `{api_key_id}|{YYYY-MM-DD}`). Reusing `plugin_entity`
/// keeps this feature zero-migration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolUsageDailyRecord {
    api_key_id: String,
    date: String,
    /// Unix seconds.
    last_used_at: i64,
    #[serde(default)]
    tools: BTreeMap<String, ToolUsageDailyBucket>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolUsageDailyBucket {
    request_count: u64,
    success_count: u64,
    /// Unix seconds.
    last_used_at: i64,
}

fn tool_usage_table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::ToolUsageDaily)
}

/// Record one MCP `tools/call` for an API key in its local-day bucket.
pub fn record_api_key_tool_call(
    db: &SqliteDbState,
    api_key_id: &str,
    tool_name: &str,
    success: bool,
) -> Result<(), String> {
    record_api_key_tool_call_at(db, api_key_id, tool_name, success, Local::now())
}

pub(crate) fn record_api_key_tool_call_at(
    db: &SqliteDbState,
    api_key_id: &str,
    tool_name: &str,
    success: bool,
    now: DateTime<Local>,
) -> Result<(), String> {
    let api_key_id = api_key_id.trim();
    let tool_name = tool_name.trim();
    if api_key_id.is_empty() || tool_name.is_empty() {
        return Ok(());
    }
    let date = now.format("%Y-%m-%d").to_string();
    let now_ts = now.timestamp();
    let id = format!("{api_key_id}|{date}");
    db.with_conn(|conn| {
        let mut record = match db_get(conn, tool_usage_table(), &id)? {
            Some(value) => serde_json::from_value::<ToolUsageDailyRecord>(value).map_err(|error| {
                format!("Failed to decode tool usage record '{id}': {error}")
            })?,
            None => ToolUsageDailyRecord {
                api_key_id: api_key_id.to_string(),
                date: date.clone(),
                last_used_at: now_ts,
                tools: BTreeMap::new(),
            },
        };
        record.api_key_id = api_key_id.to_string();
        record.date = date.clone();
        record.last_used_at = record.last_used_at.max(now_ts);
        let bucket = record.tools.entry(tool_name.to_string()).or_default();
        bucket.request_count = bucket.request_count.saturating_add(1);
        if success {
            bucket.success_count = bucket.success_count.saturating_add(1);
        }
        bucket.last_used_at = bucket.last_used_at.max(now_ts);
        let value = serde_json::to_value(&record)
            .map_err(|error| format!("Failed to encode tool usage record '{id}': {error}"))?;
        db_put(conn, tool_usage_table(), &id, &value)
    })
}

/// Delete every daily tool-usage row belonging to one API key.
pub fn delete_api_key_tool_usage(conn: &Connection, api_key_id: &str) -> Result<(), String> {
    let api_key_id = api_key_id.trim();
    if api_key_id.is_empty() {
        return Ok(());
    }
    let lower = format!("{api_key_id}|");
    let upper = format!("{api_key_id}|~");
    conn.execute(
        "DELETE FROM plugin_entity WHERE kind = ?1 AND id >= ?2 AND id <= ?3",
        rusqlite::params![PluginEntityKind::ToolUsageDaily.as_str(), lower, upper],
    )
    .map(|_| ())
    .map_err(|error| format!("Failed to delete tool usage for API key '{api_key_id}': {error}"))
}

fn tool_usage_id_bounds(api_key_id: &str, bounds: &RangeBounds) -> (String, String) {
    let lower = match bounds.rollup_start.as_deref() {
        Some(start) => format!("{api_key_id}|{start}"),
        None => format!("{api_key_id}|"),
    };
    let upper = match bounds.rollup_end.as_deref() {
        Some(end) => format!("{api_key_id}|{end}"),
        None => format!("{api_key_id}|~"),
    };
    (lower, upper)
}

fn load_tool_usage_records(
    conn: &Connection,
    api_key_id: &str,
    bounds: &RangeBounds,
) -> Result<Vec<ToolUsageDailyRecord>, String> {
    let (lower, upper) = tool_usage_id_bounds(api_key_id, bounds);
    let mut stmt = conn
        .prepare(
            "SELECT json(data) FROM plugin_entity
             WHERE kind = ?1 AND id >= ?2 AND id <= ?3
             ORDER BY id ASC",
        )
        .map_err(|error| format!("Failed to prepare API key tool usage query: {error}"))?;
    let rows = stmt
        .query_map(
            rusqlite::params![PluginEntityKind::ToolUsageDaily.as_str(), lower, upper],
            |row| row.get::<_, String>(0),
        )
        .map_err(|error| format!("Failed to query API key tool usage: {error}"))?;
    let mut records = Vec::new();
    for row in rows {
        let data =
            row.map_err(|error| format!("Failed to read API key tool usage row: {error}"))?;
        let record: ToolUsageDailyRecord = serde_json::from_str(&data)
            .map_err(|error| format!("Failed to decode API key tool usage record: {error}"))?;
        if record.api_key_id.trim().is_empty() || record.api_key_id != api_key_id {
            continue;
        }
        records.push(record);
    }
    Ok(records)
}

#[derive(Default)]
struct ToolUsageTotals {
    request_count: u64,
    success_count: u64,
    last_used_at: Option<i64>,
}

fn max_timestamp(current: Option<i64>, candidate: i64) -> Option<i64> {
    Some(current.map_or(candidate, |value| value.max(candidate)))
}

fn tool_usage_totals(records: &[ToolUsageDailyRecord]) -> ToolUsageTotals {
    let mut totals = ToolUsageTotals::default();
    for record in records {
        totals.last_used_at = max_timestamp(totals.last_used_at, record.last_used_at);
        for bucket in record.tools.values() {
            totals.request_count = totals.request_count.saturating_add(bucket.request_count);
            totals.success_count = totals.success_count.saturating_add(bucket.success_count);
            totals.last_used_at = max_timestamp(totals.last_used_at, bucket.last_used_at);
        }
    }
    totals
}

#[derive(Default)]
struct ToolUsageAccumulator {
    request_count: u64,
    success_count: u64,
    last_used_at: i64,
}

fn tool_usage_rows(records: &[ToolUsageDailyRecord]) -> Vec<PluginApiKeyToolUsageRow> {
    let mut by_tool: HashMap<String, ToolUsageAccumulator> = HashMap::new();
    for record in records {
        for (tool_name, bucket) in &record.tools {
            let accumulator = by_tool.entry(tool_name.clone()).or_default();
            accumulator.request_count =
                accumulator.request_count.saturating_add(bucket.request_count);
            accumulator.success_count =
                accumulator.success_count.saturating_add(bucket.success_count);
            accumulator.last_used_at = accumulator.last_used_at.max(bucket.last_used_at);
        }
    }
    let mut rows = by_tool
        .into_iter()
        .map(|(tool_name, accumulator)| PluginApiKeyToolUsageRow {
            tool_name,
            request_count: accumulator.request_count,
            success_count: accumulator.success_count,
            last_used_at: (accumulator.last_used_at > 0)
                .then(|| timestamp_to_rfc3339(accumulator.last_used_at))
                .flatten(),
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        right
            .request_count
            .cmp(&left.request_count)
            .then_with(|| left.tool_name.cmp(&right.tool_name))
    });
    rows
}

/// Pick the later of the model-usage and tool-usage timestamps (Unix seconds).
fn merge_last_used_at(model_seconds: Option<i64>, tool_seconds: Option<i64>) -> Option<String> {
    let seconds = match (model_seconds, tool_seconds) {
        (Some(model), Some(tool)) => Some(model.max(tool)),
        (Some(model), None) => Some(model),
        (None, Some(tool)) => Some(tool),
        (None, None) => None,
    };
    seconds.and_then(timestamp_to_rfc3339)
}

/// Grouped detail rows. `bucket_expression` always selects a string id; `''`
/// collapses everything into one bucket.
fn query_detail_buckets(
    conn: &Connection,
    api_key_id: &str,
    bounds: &RangeBounds,
    bucket_expression: &str,
) -> Result<Vec<(String, Accumulator)>, String> {
    let sql = format!(
        "SELECT {bucket_expression} AS bucket,
                COALESCE(SUM(COALESCE(l.usage_request_count, 0)), 0),
                COALESCE(SUM(CASE WHEN (l.stream_outcome = 'completed'
                                      OR (l.stream_outcome IS NULL
                                          AND l.status_code >= 200 AND l.status_code < 400))
                                  THEN l.usage_request_count ELSE 0 END), 0),
                COALESCE(SUM(l.input_tokens), 0),
                COALESCE(SUM(l.output_tokens), 0),
                COALESCE(SUM(l.cache_read_tokens), 0),
                COALESCE(SUM(l.cache_creation_tokens), 0),
                COALESCE(GROUP_CONCAT(COALESCE(l.total_cost_usd, '0'), '|'), '')
         FROM proxy_request_logs l
         WHERE l.api_key_id IS NOT NULL
           AND l.api_key_id != ''
           AND l.api_key_id = ?1
           AND (?2 IS NULL OR l.created_at >= ?2)
           AND (?3 IS NULL OR l.created_at <= ?3)
         GROUP BY bucket"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|error| format!("Failed to prepare API key usage query: {error}"))?;
    let rows = stmt
        .query_map(
            rusqlite::params![api_key_id, bounds.detail_start, bounds.detail_end],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                ))
            },
        )
        .map_err(|error| format!("Failed to query API key usage: {error}"))?;
    rows.map(|row| {
        let (bucket, requests, successes, input, output, cache_read, cache_creation, costs) =
            row.map_err(|error| format!("Failed to read API key usage row: {error}"))?;
        let mut accumulator = Accumulator::default();
        accumulator.add(
            requests.max(0) as u64,
            successes.max(0) as u64,
            input.max(0) as u64,
            output.max(0) as u64,
            cache_read.max(0) as u64,
            cache_creation.max(0) as u64,
            &costs,
        );
        Ok((bucket, accumulator))
    })
    .collect()
}

fn query_rollup_buckets(
    conn: &Connection,
    api_key_id: &str,
    bounds: &RangeBounds,
    bucket_expression: &str,
) -> Result<Vec<(String, Accumulator)>, String> {
    let sql = format!(
        "SELECT {bucket_expression} AS bucket,
                COALESCE(SUM(r.request_count), 0),
                COALESCE(SUM(r.success_count), 0),
                COALESCE(SUM(r.input_tokens), 0),
                COALESCE(SUM(r.output_tokens), 0),
                COALESCE(SUM(r.cache_read_tokens), 0),
                COALESCE(SUM(r.cache_creation_tokens), 0),
                COALESCE(GROUP_CONCAT(COALESCE(r.total_cost_usd, '0'), '|'), '')
         FROM usage_daily_rollups r
         WHERE r.api_key_id != ''
           AND r.api_key_id = ?1
           AND (?2 IS NULL OR r.date >= ?2)
           AND (?3 IS NULL OR r.date <= ?3)
         GROUP BY bucket"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|error| format!("Failed to prepare API key rollup query: {error}"))?;
    let rows = stmt
        .query_map(
            rusqlite::params![api_key_id, bounds.rollup_start, bounds.rollup_end],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                ))
            },
        )
        .map_err(|error| format!("Failed to query API key rollups: {error}"))?;
    rows.map(|row| {
        let (bucket, requests, successes, input, output, cache_read, cache_creation, costs) =
            row.map_err(|error| format!("Failed to read API key rollup row: {error}"))?;
        let mut accumulator = Accumulator::default();
        accumulator.add(
            requests.max(0) as u64,
            successes.max(0) as u64,
            input.max(0) as u64,
            output.max(0) as u64,
            cache_read.max(0) as u64,
            cache_creation.max(0) as u64,
            &costs,
        );
        Ok((bucket, accumulator))
    })
    .collect()
}

fn merge_buckets(
    detail: Vec<(String, Accumulator)>,
    rollup: Vec<(String, Accumulator)>,
) -> HashMap<String, Accumulator> {
    let mut merged: HashMap<String, Accumulator> = HashMap::new();
    for (bucket, accumulator) in detail.into_iter().chain(rollup) {
        let target = merged.entry(bucket).or_default();
        target.add(
            accumulator.request_count,
            accumulator.success_count,
            accumulator.input_tokens,
            accumulator.output_tokens,
            accumulator.cache_read_tokens,
            accumulator.cache_creation_tokens,
            "",
        );
        target.total_cost += accumulator.total_cost;
    }
    merged
}

fn model_last_used_at_seconds(
    conn: &Connection,
    api_key_id: &str,
    bounds: &RangeBounds,
) -> Result<Option<i64>, String> {
    let detail: Option<i64> = conn
        .query_row(
            "SELECT MAX(l.created_at) FROM proxy_request_logs l
             WHERE l.api_key_id IS NOT NULL AND l.api_key_id != '' AND l.api_key_id = ?1
               AND (?2 IS NULL OR l.created_at >= ?2)
               AND (?3 IS NULL OR l.created_at <= ?3)",
            rusqlite::params![api_key_id, bounds.detail_start, bounds.detail_end],
            |row| row.get(0),
        )
        .map_err(|error| format!("Failed to read the API key last-used detail time: {error}"))?;
    if detail.is_some() {
        return Ok(detail);
    }
    let rollup: Option<String> = conn
        .query_row(
            "SELECT MAX(r.date) FROM usage_daily_rollups r
             WHERE r.api_key_id != '' AND r.api_key_id = ?1
               AND (?2 IS NULL OR r.date >= ?2)
               AND (?3 IS NULL OR r.date <= ?3)",
            rusqlite::params![api_key_id, bounds.rollup_start, bounds.rollup_end],
            |row| row.get(0),
        )
        .map_err(|error| format!("Failed to read the API key last-used rollup date: {error}"))?;
    Ok(rollup.as_deref().and_then(date_to_local_midnight_seconds))
}

/// Provider id -> display name, read from the same database only.
///
/// Plugin provider rows and custom channel records both live in SQLite; no Bun
/// host is started for a usage view.
fn load_channel_labels(conn: &Connection) -> Result<HashMap<String, String>, String> {
    let mut labels = HashMap::new();
    let mut provider_stmt = conn
        .prepare("SELECT id, json_extract(data, '$.name') FROM cli_provider")
        .map_err(|error| format!("Failed to prepare provider label query: {error}"))?;
    let rows = provider_stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .map_err(|error| format!("Failed to query provider labels: {error}"))?;
    for row in rows {
        let (provider_id, name) =
            row.map_err(|error| format!("Failed to read provider label row: {error}"))?;
        insert_label(&mut labels, &provider_id, name);
    }

    let mut channel_stmt = conn
        .prepare("SELECT id, json_extract(data, '$.name') FROM plugin_entity WHERE kind = ?1")
        .map_err(|error| format!("Failed to prepare custom channel label query: {error}"))?;
    let rows = channel_stmt
        .query_map(
            [crate::db::schema::PluginEntityKind::CustomChannel.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .map_err(|error| format!("Failed to query custom channel labels: {error}"))?;
    for row in rows {
        let (channel_id, name) =
            row.map_err(|error| format!("Failed to read custom channel label row: {error}"))?;
        insert_label(&mut labels, &channel_id, name);
    }
    Ok(labels)
}

fn insert_label(labels: &mut HashMap<String, String>, id: &str, name: Option<String>) {
    let id = id.trim();
    let Some(name) = name
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    if !id.is_empty() {
        labels.entry(id.to_string()).or_insert(name);
    }
}

fn breakdown_rows(
    buckets: HashMap<String, Accumulator>,
    labels: Option<&HashMap<String, String>>,
) -> Vec<PluginApiKeyUsageBreakdownRow> {
    let mut rows = buckets
        .into_iter()
        .map(|(id, accumulator)| PluginApiKeyUsageBreakdownRow {
            label: labels
                .and_then(|labels| labels.get(&id).cloned())
                .unwrap_or_else(|| id.clone()),
            id,
            request_count: accumulator.request_count,
            success_count: accumulator.success_count,
            input_tokens: accumulator.input_tokens,
            output_tokens: accumulator.output_tokens,
            cache_read_tokens: accumulator.cache_read_tokens,
            cache_creation_tokens: accumulator.cache_creation_tokens,
            total_tokens: accumulator.total_tokens(),
            total_cost_usd: format_cost(accumulator.total_cost),
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        right
            .total_tokens
            .cmp(&left.total_tokens)
            .then_with(|| right.request_count.cmp(&left.request_count))
            .then_with(|| left.id.cmp(&right.id))
    });
    rows
}

/// All-time model-usage summary (proxy detail rows + daily rollups only).
///
/// Quota enforcement and limit-status reporting use this so MCP tool calls
/// never count against `maxTotalRequests` or change the quota baseline.
pub fn api_key_model_usage_summary(
    db: &SqliteDbState,
    api_key_id: &str,
) -> Result<PluginApiKeyUsageSummary, String> {
    let bounds = RangeBounds::default();
    db.with_conn(|conn| {
        let mut merged = merge_buckets(
            query_detail_buckets(conn, api_key_id, &bounds, "''")?,
            query_rollup_buckets(conn, api_key_id, &bounds, "''")?,
        );
        let accumulator = merged.remove("").unwrap_or_default();
        let last_used_at =
            model_last_used_at_seconds(conn, api_key_id, &bounds)?.and_then(timestamp_to_rfc3339);
        Ok(accumulator.summary(last_used_at))
    })
}

/// All-time summary used by list rows: model usage merged with MCP tool calls.
pub fn api_key_usage_summary(
    db: &SqliteDbState,
    api_key_id: &str,
) -> Result<PluginApiKeyUsageSummary, String> {
    let bounds = RangeBounds::default();
    db.with_conn(|conn| {
        let mut merged = merge_buckets(
            query_detail_buckets(conn, api_key_id, &bounds, "''")?,
            query_rollup_buckets(conn, api_key_id, &bounds, "''")?,
        );
        let mut accumulator = merged.remove("").unwrap_or_default();
        let tool_totals = tool_usage_totals(&load_tool_usage_records(conn, api_key_id, &bounds)?);
        accumulator.request_count = accumulator
            .request_count
            .saturating_add(tool_totals.request_count);
        accumulator.success_count = accumulator
            .success_count
            .saturating_add(tool_totals.success_count);
        let model_seconds = model_last_used_at_seconds(conn, api_key_id, &bounds)?;
        let last_used_at = merge_last_used_at(model_seconds, tool_totals.last_used_at);
        Ok(accumulator.summary(last_used_at))
    })
}

#[derive(Default)]
struct BatchUsageEntry {
    total: Accumulator,
    detail_last_used_at: Option<i64>,
    rollup_last_used_at: Option<String>,
    tool_last_used_at: Option<i64>,
}

/// All-time summaries for every key that has usage rows, grouped in two
/// queries (one for `proxy_request_logs`, one for `usage_daily_rollups`).
///
/// The list view uses this instead of calling [`api_key_usage_summary`] once
/// per key. Counts, `Decimal` cost sums and the `last_used_at` precedence
/// (detail timestamp first, rollup date otherwise) match that single-key
/// function exactly.
pub fn api_key_usage_summaries_batch(
    db: &SqliteDbState,
) -> Result<HashMap<String, PluginApiKeyUsageSummary>, String> {
    db.with_conn(|conn| {
        let mut entries: HashMap<String, BatchUsageEntry> = HashMap::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT l.api_key_id,
                            COALESCE(SUM(COALESCE(l.usage_request_count, 0)), 0),
                            COALESCE(SUM(CASE WHEN (l.stream_outcome = 'completed'
                                                  OR (l.stream_outcome IS NULL
                                                      AND l.status_code >= 200 AND l.status_code < 400))
                                              THEN l.usage_request_count ELSE 0 END), 0),
                            COALESCE(SUM(l.input_tokens), 0),
                            COALESCE(SUM(l.output_tokens), 0),
                            COALESCE(SUM(l.cache_read_tokens), 0),
                            COALESCE(SUM(l.cache_creation_tokens), 0),
                            COALESCE(GROUP_CONCAT(COALESCE(l.total_cost_usd, '0'), '|'), ''),
                            MAX(l.created_at)
                     FROM proxy_request_logs l
                     WHERE l.api_key_id IS NOT NULL
                       AND l.api_key_id != ''
                     GROUP BY l.api_key_id",
                )
                .map_err(|error| {
                    format!("Failed to prepare API key usage batch query: {error}")
                })?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, Option<i64>>(8)?,
                    ))
                })
                .map_err(|error| format!("Failed to query API key usage batch: {error}"))?;
            for row in rows {
                let (
                    api_key_id,
                    requests,
                    successes,
                    input,
                    output,
                    cache_read,
                    cache_creation,
                    costs,
                    detail_last_used_at,
                ) = row
                    .map_err(|error| format!("Failed to read API key usage batch row: {error}"))?;
                let entry = entries.entry(api_key_id).or_default();
                entry.total.add(
                    requests.max(0) as u64,
                    successes.max(0) as u64,
                    input.max(0) as u64,
                    output.max(0) as u64,
                    cache_read.max(0) as u64,
                    cache_creation.max(0) as u64,
                    &costs,
                );
                entry.detail_last_used_at = detail_last_used_at;
            }
        }
        {
            let mut stmt = conn
                .prepare(
                    "SELECT r.api_key_id,
                            COALESCE(SUM(r.request_count), 0),
                            COALESCE(SUM(r.success_count), 0),
                            COALESCE(SUM(r.input_tokens), 0),
                            COALESCE(SUM(r.output_tokens), 0),
                            COALESCE(SUM(r.cache_read_tokens), 0),
                            COALESCE(SUM(r.cache_creation_tokens), 0),
                            COALESCE(GROUP_CONCAT(COALESCE(r.total_cost_usd, '0'), '|'), ''),
                            MAX(r.date)
                     FROM usage_daily_rollups r
                     WHERE r.api_key_id != ''
                     GROUP BY r.api_key_id",
                )
                .map_err(|error| {
                    format!("Failed to prepare API key rollup batch query: {error}")
                })?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, Option<String>>(8)?,
                    ))
                })
                .map_err(|error| format!("Failed to query API key rollup batch: {error}"))?;
            for row in rows {
                let (
                    api_key_id,
                    requests,
                    successes,
                    input,
                    output,
                    cache_read,
                    cache_creation,
                    costs,
                    rollup_last_used_at,
                ) = row
                    .map_err(|error| format!("Failed to read API key rollup batch row: {error}"))?;
                let entry = entries.entry(api_key_id).or_default();
                entry.total.add(
                    requests.max(0) as u64,
                    successes.max(0) as u64,
                    input.max(0) as u64,
                    output.max(0) as u64,
                    cache_read.max(0) as u64,
                    cache_creation.max(0) as u64,
                    &costs,
                );
                entry.rollup_last_used_at = rollup_last_used_at;
            }
        }
        {
            let mut stmt = conn
                .prepare("SELECT json(data) FROM plugin_entity WHERE kind = ?1")
                .map_err(|error| {
                    format!("Failed to prepare API key tool usage batch query: {error}")
                })?;
            let rows = stmt
                .query_map([PluginEntityKind::ToolUsageDaily.as_str()], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(|error| format!("Failed to query API key tool usage batch: {error}"))?;
            for row in rows {
                let data = row.map_err(|error| {
                    format!("Failed to read API key tool usage batch row: {error}")
                })?;
                let record: ToolUsageDailyRecord = serde_json::from_str(&data).map_err(|error| {
                    format!("Failed to decode API key tool usage batch record: {error}")
                })?;
                let api_key_id = record.api_key_id.trim();
                if api_key_id.is_empty() {
                    continue;
                }
                let totals = tool_usage_totals(std::slice::from_ref(&record));
                let entry = entries.entry(api_key_id.to_string()).or_default();
                entry.total.add(
                    totals.request_count,
                    totals.success_count,
                    0,
                    0,
                    0,
                    0,
                    "",
                );
                if let Some(timestamp) = totals.last_used_at {
                    entry.tool_last_used_at =
                        max_timestamp(entry.tool_last_used_at, timestamp);
                }
            }
        }
        Ok(entries
            .into_iter()
            .map(|(api_key_id, entry)| {
                let model_seconds = match entry.detail_last_used_at {
                    Some(timestamp) => Some(timestamp),
                    None => entry
                        .rollup_last_used_at
                        .as_deref()
                        .and_then(date_to_local_midnight_seconds),
                };
                let last_used_at = merge_last_used_at(model_seconds, entry.tool_last_used_at);
                (api_key_id, entry.total.summary(last_used_at))
            })
            .collect())
    })
}

/// One key's usage for a selectable range, including model/channel breakdowns.
pub fn api_key_usage_detail(
    db: &SqliteDbState,
    api_key_id: &str,
    range: Option<&str>,
) -> Result<PluginApiKeyUsageDetail, String> {
    let range = ApiKeyUsageRange::parse(range);
    let bounds = RangeBounds::resolve(range, Local::now());
    db.with_conn(|conn| {
        let by_model = merge_buckets(
            query_detail_buckets(
                conn,
                api_key_id,
                &bounds,
                "COALESCE(NULLIF(TRIM(l.model), ''), 'unknown')",
            )?,
            query_rollup_buckets(
                conn,
                api_key_id,
                &bounds,
                "COALESCE(NULLIF(TRIM(r.model), ''), 'unknown')",
            )?,
        );
        let by_channel = merge_buckets(
            query_detail_buckets(
                conn,
                api_key_id,
                &bounds,
                "COALESCE(NULLIF(TRIM(l.provider_id), ''), 'unknown')",
            )?,
            query_rollup_buckets(
                conn,
                api_key_id,
                &bounds,
                "COALESCE(NULLIF(TRIM(r.provider_id), ''), 'unknown')",
            )?,
        );
        let labels = load_channel_labels(conn)?;
        let tool_records = load_tool_usage_records(conn, api_key_id, &bounds)?;
        let tool_totals = tool_usage_totals(&tool_records);
        let by_tool = tool_usage_rows(&tool_records);
        let mut summary_buckets = merge_buckets(
            query_detail_buckets(conn, api_key_id, &bounds, "''")?,
            query_rollup_buckets(conn, api_key_id, &bounds, "''")?,
        );
        let mut accumulator = summary_buckets.remove("").unwrap_or_default();
        accumulator.request_count = accumulator
            .request_count
            .saturating_add(tool_totals.request_count);
        accumulator.success_count = accumulator
            .success_count
            .saturating_add(tool_totals.success_count);
        let model_seconds = model_last_used_at_seconds(conn, api_key_id, &bounds)?;
        let summary = accumulator
            .summary(merge_last_used_at(model_seconds, tool_totals.last_used_at));
        Ok(PluginApiKeyUsageDetail {
            api_key_id: api_key_id.to_string(),
            range: range.as_str().to_string(),
            summary,
            by_model: breakdown_rows(by_model, None),
            by_channel: breakdown_rows(by_channel, Some(&labels)),
            by_tool,
        })
    })
}

/// Total cost (USD) of one key within an optional inclusive local-date range.
///
/// `start_date` starts at local 00:00:00 of that day; `end_date` covers the
/// entire local day through 23:59:59. `None` bounds are unbounded. Detail rows
/// and daily rollups are merged with `Decimal` arithmetic.
pub fn api_key_total_cost_usd_in_date_range(
    db: &SqliteDbState,
    api_key_id: &str,
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
) -> Result<Decimal, String> {
    let format = "%Y-%m-%d";
    let bounds = RangeBounds {
        detail_start: start_date.map(local_midnight_seconds),
        detail_end: end_date.map(|date| {
            local_midnight_seconds(date + Duration::days(1)).saturating_sub(1)
        }),
        rollup_start: start_date.map(|date| date.format(format).to_string()),
        rollup_end: end_date.map(|date| date.format(format).to_string()),
    };
    db.with_conn(|conn| {
        let merged = merge_buckets(
            query_detail_buckets(conn, api_key_id, &bounds, "''")?,
            query_rollup_buckets(conn, api_key_id, &bounds, "''")?,
        );
        Ok(merged
            .get("")
            .map(|accumulator| accumulator.total_cost)
            .unwrap_or(Decimal::ZERO))
    })
}

/// Re-exported for command-layer existence checks.
pub(crate) fn ensure_api_key_exists(db: &SqliteDbState, id: &str) -> Result<(), String> {
    store::get_api_key(db, id)?
        .map(|_| ())
        .ok_or_else(|| format!("API key '{id}' was not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::helpers::db_put;
    use crate::db::schema::{DbTable, PluginEntityKind};
    use serde_json::json;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    fn insert_detail(
        db: &SqliteDbState,
        request_id: &str,
        api_key_id: &str,
        provider_id: &str,
        model: &str,
        created_at: i64,
        input: i64,
        output: i64,
        cache_read: i64,
        cache_creation: i64,
        cost: &str,
        status: i64,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, usage_request_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, status_code, stream_outcome, created_at, api_key_id
                 ) VALUES (?1, ?2, 'claude', ?3, 2, ?4, ?5, ?6, ?7, ?8, ?9, 'completed', ?10, ?11)",
                rusqlite::params![
                    request_id,
                    provider_id,
                    model,
                    input,
                    output,
                    cache_read,
                    cache_creation,
                    cost,
                    status,
                    created_at,
                    api_key_id,
                ],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert detail row");
    }

    fn insert_rollup(
        db: &SqliteDbState,
        date: &str,
        api_key_id: &str,
        provider_id: &str,
        model: &str,
        requests: i64,
        input: i64,
        cost: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, api_key_id, request_count,
                    success_count, input_tokens, output_tokens, total_cost_usd
                 ) VALUES (?1, 'claude', ?2, ?3, ?4, ?5, ?5, ?6, 3, ?7)",
                rusqlite::params![date, provider_id, model, api_key_id, requests, input, cost],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert rollup row");
    }

    fn insert_custom_channel(db: &SqliteDbState, id: &str, name: &str) {
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::PluginEntity(PluginEntityKind::CustomChannel),
                id,
                &json!({ "name": name, "enabled": true }),
            )
        })
        .expect("insert custom channel");
    }

    fn today_date() -> NaiveDate {
        Local::now().date_naive()
    }

    fn local_noon(date: NaiveDate) -> i64 {
        Local
            .from_local_datetime(&date.and_hms_opt(12, 0, 0).unwrap())
            .earliest()
            .expect("local noon")
            .timestamp()
    }

    #[test]
    fn detail_and_rollup_sources_merge_for_every_range() {
        let db = test_db();
        let today = today_date();
        // The "today" range ends at `now`, so today's rows must not use a fixed
        // local noon: that timestamp is still in the future in the morning.
        let now = Local::now().timestamp();
        insert_detail(
            &db,
            "req-today",
            "key-1",
            "provider-a",
            "model-a",
            now,
            100,
            20,
            10,
            5,
            "0.100000",
            200,
        );
        insert_detail(
            &db,
            "req-old",
            "key-1",
            "provider-a",
            "model-a",
            local_noon(today - Duration::days(10)),
            200,
            30,
            0,
            0,
            "0.200000",
            200,
        );
        insert_rollup(
            &db,
            &(today - Duration::days(40)).format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-a",
            "model-a",
            3,
            300,
            "0.300000",
        );
        // Another key and unattributed rows must never leak into key-1.
        insert_detail(
            &db,
            "req-other-key",
            "key-2",
            "provider-a",
            "model-a",
            now,
            999,
            999,
            0,
            0,
            "9.000000",
            200,
        );
        insert_detail(
            &db,
            "req-unattributed",
            "",
            "provider-a",
            "model-a",
            now,
            999,
            999,
            0,
            0,
            "9.000000",
            200,
        );

        let today_usage = api_key_usage_detail(&db, "key-1", Some("today")).expect("today");
        assert_eq!(today_usage.range, "today");
        assert_eq!(today_usage.summary.request_count, 2);
        assert_eq!(today_usage.summary.success_count, 2);
        assert_eq!(today_usage.summary.input_tokens, 100);
        assert_eq!(today_usage.summary.total_tokens, 135);
        assert_eq!(today_usage.summary.total_cost_usd, "0.100000");
        assert!(today_usage.summary.last_used_at.is_some());

        let week = api_key_usage_detail(&db, "key-1", Some("last_7_days")).expect("7d");
        assert_eq!(week.summary.request_count, 2);
        assert_eq!(week.summary.input_tokens, 100);

        let month = api_key_usage_detail(&db, "key-1", Some("last_30_days")).expect("30d");
        assert_eq!(month.summary.request_count, 4);
        assert_eq!(month.summary.input_tokens, 300);
        assert_eq!(month.summary.total_cost_usd, "0.300000");

        // The rollup is 40 days old: only "all" sees it.
        let all = api_key_usage_detail(&db, "key-1", Some("all")).expect("all");
        assert_eq!(all.summary.request_count, 7);
        assert_eq!(all.summary.success_count, 7);
        assert_eq!(all.summary.input_tokens, 600);
        assert_eq!(all.summary.output_tokens, 53);
        assert_eq!(all.summary.total_tokens, 668);
        assert_eq!(all.summary.total_cost_usd, "0.600000");
        assert!(all.summary.last_used_at.is_some());

        let summary = api_key_usage_summary(&db, "key-1").expect("summary");
        assert_eq!(summary.request_count, 7);
        assert_eq!(summary.total_cost_usd, "0.600000");
    }

    #[test]
    fn batch_usage_summaries_match_single_key_summaries() {
        let db = test_db();
        let today = today_date();
        let base = local_noon(today - Duration::days(2));
        // Detail-only key with fractional cost precision.
        insert_detail(
            &db,
            "detail-1",
            "key-detail",
            "provider-a",
            "model-a",
            base,
            100,
            20,
            5,
            3,
            "0.123456",
            200,
        );
        insert_detail(
            &db,
            "detail-2",
            "key-detail",
            "provider-a",
            "model-a",
            base + 60,
            50,
            10,
            0,
            0,
            "0.000001",
            500,
        );
        // Rollup-only key.
        insert_rollup(
            &db,
            &(today - Duration::days(30)).format("%Y-%m-%d").to_string(),
            "key-rollup",
            "provider-a",
            "model-a",
            4,
            400,
            "1.250000",
        );
        insert_rollup(
            &db,
            &(today - Duration::days(20)).format("%Y-%m-%d").to_string(),
            "key-rollup",
            "provider-a",
            "model-a",
            3,
            300,
            "0.000003",
        );
        // Mixed key: detail and rollup rows merge; detail timestamp wins.
        insert_detail(
            &db,
            "mixed-1",
            "key-mixed",
            "provider-a",
            "model-a",
            base,
            10,
            5,
            1,
            1,
            "0.500000",
            200,
        );
        insert_rollup(
            &db,
            &(today - Duration::days(1)).format("%Y-%m-%d").to_string(),
            "key-mixed",
            "provider-a",
            "model-a",
            2,
            20,
            "0.250000",
        );
        // Unattributed rows must never appear.
        insert_detail(
            &db,
            "unattributed",
            "",
            "provider-a",
            "model-a",
            base,
            999,
            999,
            0,
            0,
            "9.000000",
            200,
        );

        let batch = api_key_usage_summaries_batch(&db).expect("batch summaries");
        assert_eq!(batch.len(), 3);
        assert!(!batch.contains_key("key-empty"));

        for key_id in [
            "key-detail",
            "key-rollup",
            "key-mixed",
            "key-empty",
            "missing-key",
        ] {
            let single = api_key_usage_summary(&db, key_id).expect("single summary");
            match batch.get(key_id) {
                Some(summary) => assert_eq!(summary, &single, "{key_id}"),
                None => assert_eq!(
                    single,
                    empty_api_key_usage_summary(),
                    "{key_id} has no usage rows"
                ),
            }
        }

        let detail = batch.get("key-detail").unwrap();
        assert_eq!(detail.request_count, 4);
        assert_eq!(detail.success_count, 4);
        assert_eq!(detail.input_tokens, 150);
        assert_eq!(detail.output_tokens, 30);
        assert_eq!(detail.cache_read_tokens, 5);
        assert_eq!(detail.cache_creation_tokens, 3);
        assert_eq!(detail.total_tokens, 188);
        assert_eq!(detail.total_cost_usd, "0.123457");
        assert_eq!(detail.last_used_at, timestamp_to_rfc3339(base + 60));

        let rollup = batch.get("key-rollup").unwrap();
        assert_eq!(rollup.request_count, 7);
        assert_eq!(rollup.input_tokens, 700);
        assert_eq!(rollup.total_cost_usd, "1.250003");
        assert_eq!(
            rollup.last_used_at,
            date_to_rfc3339(&(today - Duration::days(20)).format("%Y-%m-%d").to_string())
        );

        let mixed = batch.get("key-mixed").unwrap();
        assert_eq!(mixed.request_count, 4);
        assert_eq!(mixed.input_tokens, 30);
        assert_eq!(mixed.output_tokens, 8);
        assert_eq!(mixed.total_tokens, 40);
        assert_eq!(mixed.total_cost_usd, "0.750000");
        assert_eq!(mixed.last_used_at, timestamp_to_rfc3339(base));
    }

    #[test]
    fn breakdowns_group_by_model_and_channel_with_labels() {
        let db = test_db();
        insert_custom_channel(&db, "custom-1", "My Custom Channel");
        insert_detail(
            &db,
            "req-1",
            "key-1",
            "custom-1",
            "model-a",
            Local::now().timestamp(),
            100,
            10,
            0,
            0,
            "0.100000",
            200,
        );
        insert_detail(
            &db,
            "req-2",
            "key-1",
            "custom-1",
            "model-b",
            Local::now().timestamp(),
            10,
            1,
            0,
            0,
            "0.010000",
            200,
        );
        insert_rollup(
            &db,
            &today_date().format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-x",
            "model-a",
            4,
            400,
            "0.400000",
        );

        let detail = api_key_usage_detail(&db, "key-1", None).expect("usage detail");
        assert_eq!(detail.range, "all");
        assert_eq!(detail.by_model.len(), 2);
        assert_eq!(detail.by_model[0].id, "model-a");
        assert_eq!(detail.by_model[0].request_count, 6);
        assert_eq!(detail.by_model[0].total_tokens, 513);
        assert_eq!(detail.by_model[0].total_cost_usd, "0.500000");
        assert_eq!(detail.by_model[1].id, "model-b");
        assert_eq!(detail.by_model[1].request_count, 2);

        assert_eq!(detail.by_channel.len(), 2);
        assert_eq!(detail.by_channel[0].id, "provider-x");
        assert_eq!(detail.by_channel[0].label, "provider-x");
        assert_eq!(detail.by_channel[1].id, "custom-1");
        assert_eq!(detail.by_channel[1].label, "My Custom Channel");
    }

    #[test]
    fn unknown_ranges_fall_back_to_all() {
        assert_eq!(
            ApiKeyUsageRange::parse(Some("nonsense")),
            ApiKeyUsageRange::All
        );
        assert_eq!(ApiKeyUsageRange::parse(None), ApiKeyUsageRange::All);
        assert_eq!(
            ApiKeyUsageRange::parse(Some("last_7_days")),
            ApiKeyUsageRange::Last7Days
        );
    }

    #[test]
    fn total_cost_in_date_range_merges_detail_and_rollups_with_filters() {
        let db = test_db();
        let today = today_date();
        let start = today - Duration::days(5);
        let end = today - Duration::days(2);
        let day = |offset: i64| today - Duration::days(offset);

        let insert_cost_detail = |request_id: &str, key_id: &str, date: NaiveDate, cost: &str| {
            insert_detail(
                &db,
                request_id,
                key_id,
                "provider-a",
                "model-a",
                local_noon(date),
                10,
                5,
                0,
                0,
                cost,
                200,
            );
        };
        insert_cost_detail("detail-in-start", "key-1", start, "0.100000");
        insert_cost_detail("detail-in-end", "key-1", end, "0.200000");
        insert_cost_detail("detail-before", "key-1", day(6), "1.000000");
        insert_cost_detail("detail-after", "key-1", day(1), "2.000000");
        insert_cost_detail("detail-other-key", "key-2", start, "9.000000");
        insert_rollup(
            &db,
            &start.format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-a",
            "model-a",
            1,
            10,
            "0.300000",
        );
        insert_rollup(
            &db,
            &end.format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-a",
            "model-a",
            1,
            10,
            "0.400000",
        );
        insert_rollup(
            &db,
            &day(6).format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-a",
            "model-a",
            1,
            10,
            "3.000000",
        );
        insert_rollup(
            &db,
            &day(1).format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-a",
            "model-a",
            1,
            10,
            "4.000000",
        );

        let both = api_key_total_cost_usd_in_date_range(&db, "key-1", Some(start), Some(end))
            .expect("range total");
        assert_eq!(both, Decimal::from_str("1").unwrap());

        let all = api_key_total_cost_usd_in_date_range(&db, "key-1", None, None)
            .expect("all total");
        assert_eq!(all, Decimal::from_str("11").unwrap());

        let start_only =
            api_key_total_cost_usd_in_date_range(&db, "key-1", Some(end), None).expect("start");
        assert_eq!(start_only, Decimal::from_str("6.60").unwrap());

        let end_only =
            api_key_total_cost_usd_in_date_range(&db, "key-1", None, Some(start)).expect("end");
        assert_eq!(end_only, Decimal::from_str("4.40").unwrap());

        let other_key = api_key_total_cost_usd_in_date_range(&db, "key-2", Some(start), Some(end))
            .expect("other key");
        assert_eq!(other_key, Decimal::from_str("9").unwrap());

        let empty = api_key_total_cost_usd_in_date_range(&db, "missing-key", None, None)
            .expect("missing key");
        assert_eq!(empty, Decimal::ZERO);
    }

    #[test]
    fn total_cost_in_date_range_covers_the_whole_end_day() {
        let db = test_db();
        let today = today_date();
        let day = today - Duration::days(3);
        let next_day_start = local_midnight_seconds(day + Duration::days(1));
        insert_detail(
            &db,
            "detail-last-second",
            "key-1",
            "provider-a",
            "model-a",
            next_day_start - 1,
            10,
            5,
            0,
            0,
            "0.250000",
            200,
        );
        insert_detail(
            &db,
            "detail-next-midnight",
            "key-1",
            "provider-a",
            "model-a",
            next_day_start,
            10,
            5,
            0,
            0,
            "0.500000",
            200,
        );
        insert_rollup(
            &db,
            &day.format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-a",
            "model-a",
            1,
            10,
            "0.750000",
        );
        insert_rollup(
            &db,
            &(day + Duration::days(1)).format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-a",
            "model-a",
            1,
            10,
            "1.500000",
        );

        let single_day = api_key_total_cost_usd_in_date_range(&db, "key-1", Some(day), Some(day))
            .expect("single day");
        assert_eq!(single_day, Decimal::from_str("1.00").unwrap());

        let through_day =
            api_key_total_cost_usd_in_date_range(&db, "key-1", None, Some(day)).expect("through");
        assert_eq!(through_day, Decimal::from_str("1.00").unwrap());
    }

    fn local_at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(year, month, day, hour, minute, 0)
            .earliest()
            .expect("valid local time")
    }

    #[test]
    fn tool_calls_accumulate_per_day_and_split_across_days() {
        let db = test_db();
        let day1 = local_at(2026, 1, 2, 10, 0);
        let day1_later = local_at(2026, 1, 2, 11, 30);
        let day1_earlier = local_at(2026, 1, 2, 9, 0);
        let day2 = local_at(2026, 1, 3, 9, 0);

        record_api_key_tool_call_at(&db, "key-1", "web_search", true, day1).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "web_search", false, day1_later).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "web_fetch", true, day1_later).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "web_search", true, day1_earlier).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "web_search", true, day2).unwrap();
        // Blank key ids and tool names are ignored.
        record_api_key_tool_call_at(&db, "  ", "web_search", true, day1).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "  ", true, day1).unwrap();

        let bounds = RangeBounds::default();
        let records = db
            .with_conn(|conn| load_tool_usage_records(conn, "key-1", &bounds))
            .unwrap();
        assert_eq!(records.len(), 2);

        let first = &records[0];
        assert_eq!(first.api_key_id, "key-1");
        assert_eq!(first.date, "2026-01-02");
        assert_eq!(first.last_used_at, day1_later.timestamp());
        let search = &first.tools["web_search"];
        assert_eq!(search.request_count, 3);
        assert_eq!(search.success_count, 2);
        assert_eq!(search.last_used_at, day1_later.timestamp());
        let fetch = &first.tools["web_fetch"];
        assert_eq!(fetch.request_count, 1);
        assert_eq!(fetch.success_count, 1);
        assert_eq!(fetch.last_used_at, day1_later.timestamp());

        let second = &records[1];
        assert_eq!(second.date, "2026-01-03");
        assert_eq!(second.last_used_at, day2.timestamp());
        assert_eq!(second.tools["web_search"].request_count, 1);
        assert_eq!(second.tools["web_search"].success_count, 1);

        let stored_json: String = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT json(data) FROM plugin_entity
                     WHERE kind = 'tool_usage_daily' AND id = 'key-1|2026-01-02'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())
            })
            .unwrap();
        let stored: serde_json::Value = serde_json::from_str(&stored_json).unwrap();
        assert_eq!(stored["apiKeyId"], "key-1");
        assert_eq!(stored["date"], "2026-01-02");
        assert_eq!(stored["lastUsedAt"], day1_later.timestamp());
        assert_eq!(stored["tools"]["web_search"]["requestCount"], 3);
        assert_eq!(stored["tools"]["web_search"]["successCount"], 2);
        assert_eq!(
            stored["tools"]["web_search"]["lastUsedAt"],
            day1_later.timestamp()
        );
    }

    #[test]
    fn usage_summaries_merge_tool_calls_and_respect_ranges() {
        let db = test_db();
        let now = Local::now();
        let now_ts = now.timestamp();
        let today = now.date_naive();
        let ten_days_ago = now - Duration::days(10);
        let forty_days_ago = now - Duration::days(40);
        let detail_at = now_ts - 5;

        insert_detail(
            &db,
            "req-today",
            "key-1",
            "provider-a",
            "model-a",
            detail_at,
            100,
            20,
            10,
            5,
            "0.100000",
            200,
        );
        insert_rollup(
            &db,
            &(today - Duration::days(40)).format("%Y-%m-%d").to_string(),
            "key-1",
            "provider-a",
            "model-a",
            3,
            300,
            "0.300000",
        );
        record_api_key_tool_call_at(&db, "key-1", "web_search", true, now).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "web_search", true, now).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "web_fetch", false, now).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "web_search", true, ten_days_ago).unwrap();
        record_api_key_tool_call_at(&db, "key-1", "alpha_tool", true, forty_days_ago).unwrap();
        record_api_key_tool_call_at(&db, "key-tools-only", "web_search", true, now).unwrap();
        record_api_key_tool_call_at(&db, "key-other", "web_search", true, now).unwrap();

        let today_detail = api_key_usage_detail(&db, "key-1", Some("today")).expect("today");
        assert_eq!(today_detail.range, "today");
        assert_eq!(today_detail.summary.request_count, 5);
        assert_eq!(today_detail.summary.success_count, 4);
        assert_eq!(today_detail.summary.input_tokens, 100);
        assert_eq!(today_detail.summary.output_tokens, 20);
        assert_eq!(today_detail.summary.cache_read_tokens, 10);
        assert_eq!(today_detail.summary.cache_creation_tokens, 5);
        assert_eq!(today_detail.summary.total_tokens, 135);
        assert_eq!(today_detail.summary.total_cost_usd, "0.100000");
        assert_eq!(
            today_detail.summary.last_used_at,
            timestamp_to_rfc3339(now_ts)
        );
        assert_eq!(
            today_detail.by_tool,
            vec![
                PluginApiKeyToolUsageRow {
                    tool_name: "web_search".to_string(),
                    request_count: 2,
                    success_count: 2,
                    last_used_at: timestamp_to_rfc3339(now_ts),
                },
                PluginApiKeyToolUsageRow {
                    tool_name: "web_fetch".to_string(),
                    request_count: 1,
                    success_count: 0,
                    last_used_at: timestamp_to_rfc3339(now_ts),
                },
            ]
        );
        assert_eq!(today_detail.by_model.len(), 1);
        assert_eq!(today_detail.by_model[0].request_count, 2);

        let week = api_key_usage_detail(&db, "key-1", Some("last_7_days")).expect("7d");
        assert_eq!(week.summary.request_count, 5);
        assert_eq!(week.by_tool.len(), 2);

        let month = api_key_usage_detail(&db, "key-1", Some("last_30_days")).expect("30d");
        assert_eq!(month.summary.request_count, 6);
        assert_eq!(month.summary.success_count, 5);
        assert_eq!(month.summary.input_tokens, 100);
        assert_eq!(month.summary.total_cost_usd, "0.100000");
        assert_eq!(
            month.by_tool,
            vec![
                PluginApiKeyToolUsageRow {
                    tool_name: "web_search".to_string(),
                    request_count: 3,
                    success_count: 3,
                    last_used_at: timestamp_to_rfc3339(now_ts),
                },
                PluginApiKeyToolUsageRow {
                    tool_name: "web_fetch".to_string(),
                    request_count: 1,
                    success_count: 0,
                    last_used_at: timestamp_to_rfc3339(now_ts),
                },
            ]
        );

        let all = api_key_usage_detail(&db, "key-1", Some("all")).expect("all");
        assert_eq!(all.summary.request_count, 10);
        assert_eq!(all.summary.success_count, 9);
        assert_eq!(all.summary.input_tokens, 400);
        assert_eq!(all.summary.output_tokens, 23);
        assert_eq!(all.summary.total_tokens, 438);
        assert_eq!(all.summary.total_cost_usd, "0.400000");
        assert_eq!(all.summary.last_used_at, timestamp_to_rfc3339(now_ts));
        assert_eq!(
            all.by_tool
                .iter()
                .map(|row| (
                    row.tool_name.as_str(),
                    row.request_count,
                    row.success_count
                ))
                .collect::<Vec<_>>(),
            vec![
                ("web_search", 3, 3),
                ("alpha_tool", 1, 1),
                ("web_fetch", 1, 0),
            ]
        );
        assert_eq!(
            all.by_tool[1].last_used_at,
            timestamp_to_rfc3339(forty_days_ago.timestamp())
        );

        let summary = api_key_usage_summary(&db, "key-1").expect("summary");
        assert_eq!(summary, all.summary);

        let model_only = api_key_model_usage_summary(&db, "key-1").expect("model summary");
        assert_eq!(model_only.request_count, 5);
        assert_eq!(model_only.success_count, 5);
        assert_eq!(model_only.input_tokens, 400);
        assert_eq!(model_only.total_tokens, 438);
        assert_eq!(model_only.total_cost_usd, "0.400000");
        assert_eq!(model_only.last_used_at, timestamp_to_rfc3339(detail_at));

        let batch = api_key_usage_summaries_batch(&db).expect("batch");
        assert!(batch.contains_key("key-tools-only"));
        assert!(batch.contains_key("key-other"));
        for key_id in ["key-1", "key-tools-only", "key-other", "key-missing"] {
            let single = api_key_usage_summary(&db, key_id).expect("single");
            match batch.get(key_id) {
                Some(batched) => assert_eq!(batched, &single, "{key_id}"),
                None => assert_eq!(single, empty_api_key_usage_summary(), "{key_id}"),
            }
        }
        let tools_only = batch.get("key-tools-only").unwrap();
        assert_eq!(tools_only.request_count, 1);
        assert_eq!(tools_only.success_count, 1);
        assert_eq!(tools_only.total_tokens, 0);
        assert_eq!(tools_only.total_cost_usd, "0.000000");
        assert_eq!(tools_only.last_used_at, timestamp_to_rfc3339(now_ts));
    }

    #[test]
    fn last_used_at_prefers_the_later_of_rollup_date_and_tool_timestamp() {
        let db = test_db();
        let now = Local::now();
        let now_ts = now.timestamp();
        let today = now.date_naive();
        let yesterday = today - Duration::days(1);

        // Rollup yesterday + tool call today: the precise tool timestamp wins.
        insert_rollup(
            &db,
            &yesterday.format("%Y-%m-%d").to_string(),
            "key-rollup-tool",
            "provider-a",
            "model-a",
            1,
            10,
            "0.010000",
        );
        record_api_key_tool_call_at(&db, "key-rollup-tool", "web_search", true, now).unwrap();
        let summary = api_key_usage_summary(&db, "key-rollup-tool").expect("summary");
        assert_eq!(summary.last_used_at, timestamp_to_rfc3339(now_ts));
        let model_only =
            api_key_model_usage_summary(&db, "key-rollup-tool").expect("model summary");
        assert_eq!(
            model_only.last_used_at,
            timestamp_to_rfc3339(local_midnight_seconds(yesterday))
        );
        let detail =
            api_key_usage_detail(&db, "key-rollup-tool", Some("all")).expect("detail");
        assert_eq!(detail.summary.last_used_at, timestamp_to_rfc3339(now_ts));
        assert_eq!(detail.by_tool[0].last_used_at, timestamp_to_rfc3339(now_ts));

        // Rollup today + tool call yesterday: today's local midnight is later
        // than yesterday's tool timestamp.
        insert_rollup(
            &db,
            &today.format("%Y-%m-%d").to_string(),
            "key-rollup-later",
            "provider-a",
            "model-a",
            1,
            10,
            "0.010000",
        );
        let yesterday_at = now - Duration::days(1);
        record_api_key_tool_call_at(&db, "key-rollup-later", "web_search", true, yesterday_at)
            .unwrap();
        let summary = api_key_usage_summary(&db, "key-rollup-later").expect("summary");
        assert_eq!(
            summary.last_used_at,
            timestamp_to_rfc3339(local_midnight_seconds(today))
        );

        // A later model detail timestamp beats an older tool call.
        let detail_at = now_ts;
        insert_detail(
            &db,
            "req-latest",
            "key-detail-tool",
            "provider-a",
            "model-a",
            detail_at,
            10,
            5,
            0,
            0,
            "0.010000",
            200,
        );
        let two_days_ago = now - Duration::days(2);
        record_api_key_tool_call_at(&db, "key-detail-tool", "web_search", true, two_days_ago)
            .unwrap();
        let summary = api_key_usage_summary(&db, "key-detail-tool").expect("summary");
        assert_eq!(summary.last_used_at, timestamp_to_rfc3339(detail_at));
    }

    #[test]
    fn model_usage_summary_excludes_tool_calls() {
        let db = test_db();
        for _ in 0..3 {
            record_api_key_tool_call(&db, "key-tools", "web_search", true).unwrap();
        }
        let model_only = api_key_model_usage_summary(&db, "key-tools").expect("model summary");
        assert_eq!(model_only, empty_api_key_usage_summary());

        let combined = api_key_usage_summary(&db, "key-tools").expect("summary");
        assert_eq!(combined.request_count, 3);
        assert_eq!(combined.success_count, 3);
        assert_eq!(combined.total_tokens, 0);
        assert_eq!(combined.total_cost_usd, "0.000000");
        assert!(combined.last_used_at.is_some());
    }
}
