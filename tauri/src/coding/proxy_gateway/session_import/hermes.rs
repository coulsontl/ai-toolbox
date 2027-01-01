use super::parsers::native_record;
use super::{
    persist_records, GatewaySessionUsageImportResult, GatewayUsageTool, LazyLedger,
    SessionUsageGranularity, SqliteDbState, TokenUsage, SESSION_SETTLE_SECONDS,
};
use rusqlite::{Connection, OpenFlags};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Snapshot {
    tokens: [u64; 4],
    calls: u64,
    cost: String,
    last_seen: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unpriced_tokens: Option<[u64; 4]>,
}

struct ModelUsage {
    session: String,
    model: String,
    provider: Option<String>,
    scope: String,
    /// Hermes ≥ 0.19 splits a session by task; the main loop has an empty task,
    /// and only the main loop may coexist with the `sessions` rollup.
    task: String,
    first_seen: Option<i64>,
    snapshot: Snapshot,
    cost_source: String,
}

pub(super) fn open_read_only(path: &Path) -> Result<Connection, String> {
    let source = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| error.to_string())?;
    source
        .busy_timeout(Duration::from_millis(200))
        .map_err(|error| error.to_string())?;
    source
        .execute_batch("PRAGMA query_only = ON; BEGIN DEFERRED")
        .map_err(|error| error.to_string())?;
    Ok(source)
}

/// Every state database under a Hermes root, with the ledger prefix to file
/// its rows under. Profiles used to be invisible to the importer, so their
/// usage was silently missing whenever more than one Hermes profile had run.
///
/// The root database keeps the bare `hermes` prefix so an existing ledger
/// continues where it left off; each profile gets its own prefix because
/// session ids are only unique within one database.
pub(super) fn database_paths(root: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut paths = Vec::new();
    let root_db = root.join("state.db");
    if root_db.is_file() {
        paths.push((root_db, "hermes".to_string()));
    }
    if let Ok(entries) = std::fs::read_dir(root.join("profiles")) {
        for entry in entries.filter_map(Result::ok) {
            let db = entry.path().join("state.db");
            if db.is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                paths.push((db, format!("hermes:profile:{name}")));
            }
        }
        paths.sort_by(|left, right| left.0.cmp(&right.0));
    }
    paths
}

pub(super) fn columns(source: &Connection, table: &str) -> Result<HashSet<String>, String> {
    // Table names are fixed adapter constants, never transcript values.
    let mut query = source
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|error| error.to_string())?;
    // SQLite matches identifiers case-insensitively, so a schema that declared
    // `Cwd` must still satisfy a `contains("cwd")` probe.
    let result = query
        .query_map([], |row| {
            row.get::<_, String>(1)
                .map(|name| name.to_ascii_lowercase())
        })
        .map_err(|error| error.to_string())?
        .collect::<Result<HashSet<_>, _>>()
        .map_err(|error| error.to_string());
    result
}

fn read_usage(source: &Connection, table: &str) -> Result<Vec<ModelUsage>, String> {
    let available = columns(source, table)?;
    if available.is_empty() {
        return Ok(Vec::new());
    }
    let field = |name: &str, fallback: &str| {
        if available.contains(name) {
            format!("COALESCE({name}, {fallback})")
        } else {
            fallback.to_string()
        }
    };
    // `session_model_usage_v21` is the pre-v22 spelling, left behind when the
    // 0.19 migration aborted on a foreign key. Its columns match the current
    // table, so it reads through the same path; only the identity differs.
    let model_table = matches!(table, "session_model_usage" | "session_model_usage_v21");
    let session = if model_table { "session_id" } else { "id" };
    let model = if model_table {
        field("model", "'unknown'")
    } else {
        "'unknown'".into()
    };
    let first_seen = field(
        if model_table {
            "first_seen"
        } else {
            "started_at"
        },
        "NULL",
    );
    let last_seen = field(if model_table { "last_seen" } else { "ended_at" }, "NULL");
    let names = [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "api_call_count",
        "actual_cost_usd",
        "estimated_cost_usd",
        "billing_provider",
        "billing_base_url",
        "billing_mode",
        "task",
        "cost_status",
    ];
    let expressions = names
        .iter()
        .enumerate()
        .map(|(index, name)| field(name, if index >= 7 { "''" } else { "0" }))
        .collect::<Vec<_>>();
    let sql = format!(
        "SELECT {session}, {model}, {first_seen}, {last_seen}, {} FROM {table}",
        expressions.join(", ")
    );
    let mut query = source.prepare(&sql).map_err(|error| error.to_string())?;
    let result = query
        .query_map([], |row| {
            let actual: f64 = row.get(9)?;
            let estimated: f64 = row.get(10)?;
            let status: String = row.get(15)?;
            let is_actual =
                actual > 0.0 || matches!(status.as_str(), "actual" | "reported" | "known");
            let cost_source = if status == "included" || is_actual {
                "reported"
            } else if estimated > 0.0 || status == "estimated" {
                "native_estimate"
            } else {
                "unavailable"
            };
            let provider: String = row.get(11)?;
            let route: String = row.get(12)?;
            let mode: String = row.get(13)?;
            let task: String = row.get(14)?;
            let scope = if model_table {
                format!(
                    "{:x}",
                    Sha256::digest(
                        serde_json::json!([provider, route, mode, task])
                            .to_string()
                            .as_bytes()
                    )
                )
            } else {
                "legacy".into()
            };
            Ok(ModelUsage {
                session: row.get(0)?,
                model: row.get(1)?,
                provider: (!provider.is_empty()).then_some(provider),
                scope,
                task,
                first_seen: row.get::<_, Option<f64>>(2)?.map(|value| value as i64),
                snapshot: Snapshot {
                    tokens: [
                        row.get::<_, i64>(4)?.max(0) as u64,
                        row.get::<_, i64>(5)?.max(0) as u64,
                        row.get::<_, i64>(6)?.max(0) as u64,
                        row.get::<_, i64>(7)?.max(0) as u64,
                    ],
                    calls: row.get::<_, i64>(8)?.max(0) as u64,
                    cost: Decimal::from_f64_retain(if status == "included" {
                        0.0
                    } else if is_actual {
                        actual
                    } else {
                        estimated
                    })
                    .unwrap_or_default()
                    .to_string(),
                    last_seen: row.get::<_, Option<f64>>(3)?.map(|value| value as i64),
                    unpriced_tokens: None,
                },
                cost_source: cost_source.into(),
            })
        })
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string());
    result
}

/// Price-sensitive extra gate hash for Hermes. `unsettled` marks a pass that
/// deferred a recent row, so the next sync rescans even when the database and
/// pricing table are unchanged.
fn hermes_gate_extra_hash(prices_hash: [u8; 32], unsettled: bool) -> [u8; 32] {
    let marker: &[u8] = if unsettled { b"unsettled" } else { b"settled" };
    super::combine_gate_hashes(prices_hash, marker)
}

pub(super) fn sync_database(
    db: &SqliteDbState,
    path: &Path,
    source_prefix: &str,
    ledger: &mut LazyLedger,
    prices_hash: Option<[u8; 32]>,
    now: i64,
) -> Result<GatewaySessionUsageImportResult, String> {
    if !path.is_file() {
        return Ok(Default::default());
    }
    let parser_revision = super::parsers::revision(GatewayUsageTool::Hermes);
    let gate_key = format!("hermes:database:{}", path.to_string_lossy());
    let stamp = super::sqlite_file_stamp(path)?;
    if let Some(hash) = prices_hash {
        let extra = hermes_gate_extra_hash(hash, false);
        if super::external_db_stamp_matches(
            db.instance_id(),
            &gate_key,
            parser_revision,
            stamp,
            Some(extra),
        ) {
            return Ok(Default::default());
        }
    }
    let source = open_read_only(path)?;
    // Schema v21 rows and current rows can coexist after an interrupted
    // upgrade: the migration renames the old table before copying it, and a
    // foreign-key failure leaves both behind. Read both and keep, per full
    // key, the row with the larger token total — one logical usage row is
    // never billed twice.
    let mut rows = Vec::new();
    for table in ["session_model_usage_v21", "session_model_usage"] {
        for row in read_usage(&source, table)? {
            let key = (
                row.session.clone(),
                row.model.clone(),
                row.scope.clone(),
                row.task.clone(),
            );
            let total = |row: &ModelUsage| row.snapshot.tokens.iter().sum::<u64>();
            match rows.iter_mut().find(|(existing, _)| *existing == key) {
                // A later table only replaces the row when it holds more.
                Some((_, existing)) if total(existing) < total(&row) => *existing = row,
                Some(_) => {}
                None => rows.push((key, row)),
            }
        }
    }
    let mut rows = rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>();
    rows.retain(|row| {
        row.snapshot.calls > 0
            || row.snapshot.tokens.iter().any(|value| *value > 0)
            || row.snapshot.cost.parse::<Decimal>().unwrap_or_default() != Decimal::ZERO
    });
    let mut continued_legacy = BTreeMap::<String, ModelUsage>::new();
    rows.retain(|row| {
        let old_source = format!("{source_prefix}:{}:unknown:legacy", row.session);
        if !ledger
            .meta(&old_source)
            .is_some_and(|meta| meta.has_cumulative_usage)
        {
            return true;
        }
        // A pre-upgrade cumulative total has no historical model allocation.
        // Continue that session's total identity when richer rows appear;
        // importing every model's full history would charge the baseline again.
        let aggregate = continued_legacy
            .entry(row.session.clone())
            .or_insert_with(|| ModelUsage {
                session: row.session.clone(),
                model: "unknown".into(),
                provider: None,
                scope: "legacy".into(),
                task: String::new(),
                first_seen: row.first_seen,
                snapshot: Snapshot {
                    cost: "0".into(),
                    ..Default::default()
                },
                cost_source: row.cost_source.clone(),
            });
        for index in 0..4 {
            aggregate.snapshot.tokens[index] += row.snapshot.tokens[index];
        }
        aggregate.snapshot.calls += row.snapshot.calls;
        aggregate.snapshot.cost = (aggregate
            .snapshot
            .cost
            .parse::<Decimal>()
            .unwrap_or_default()
            + row.snapshot.cost.parse::<Decimal>().unwrap_or_default())
        .to_string();
        aggregate.snapshot.last_seen = aggregate.snapshot.last_seen.max(row.snapshot.last_seen);
        aggregate.first_seen = aggregate.first_seen.min(row.first_seen);
        if aggregate.cost_source != row.cost_source {
            aggregate.cost_source = "native_estimate".into();
        }
        false
    });
    rows.extend(continued_legacy.into_values());
    // Fall back to the per-session rollup only for sessions that have no main
    // loop row (`task = ''`). Schema v22 stores that row itself, so using the
    // rollup as well would count the session twice.
    let main_loop_sessions = rows
        .iter()
        .filter(|row| row.task.is_empty())
        .map(|row| row.session.clone())
        .collect::<HashSet<_>>();
    rows.extend(
        read_usage(&source, "sessions")?
            .into_iter()
            .filter(|row| !main_loop_sessions.contains(&row.session)),
    );
    let mut result = GatewaySessionUsageImportResult {
        scanned_files: 1,
        ..Default::default()
    };
    let mut has_unsettled = false;
    for mut row in rows {
        if row
            .snapshot
            .last_seen
            .is_some_and(|time| time > now - SESSION_SETTLE_SECONDS)
        {
            has_unsettled = true;
            continue;
        }
        let source_id = format!("{source_prefix}:{}:{}:{}", row.session, row.model, row.scope);
        let mut state = ledger.load_one(&source_id)?;
        let previous = state.cumulative_usage.clone().unwrap_or_default();
        let mut delta = [0; 4];
        for (index, value) in row.snapshot.tokens.iter_mut().enumerate() {
            *value = (*value).max(previous.tokens[index]);
            delta[index] = value.saturating_sub(previous.tokens[index]);
        }
        row.snapshot.calls = row.snapshot.calls.max(previous.calls);
        let calls = row.snapshot.calls - previous.calls;
        if row.cost_source == "unavailable" {
            let mut unpriced = previous.unpriced_tokens.unwrap_or_default();
            for (pending, added) in unpriced.iter_mut().zip(delta) {
                *pending = pending.saturating_add(added);
            }
            let estimate = db.with_conn(|conn| {
                Ok(
                    super::super::usage_stats::session_model_has_pricing(conn, &row.model).then(
                        || {
                            // Hermes rows are cumulative session summaries. Only
                            // a row covering a single API call may apply context
                            // tiers; multi-call totals stay on the base tier.
                            let apply_context_tiers =
                                row.snapshot.calls <= 1 && calls <= 1;
                            super::super::usage_stats::calculate_session_costs_with_1h_and_tiers(
                                conn,
                                &row.model,
                                unpriced[0],
                                unpriced[1],
                                unpriced[2],
                                unpriced[3],
                                0,
                                apply_context_tiers,
                            )
                            .cost
                            .total()
                        },
                    ),
                )
            })?;
            row.snapshot.cost = (previous.cost.parse::<Decimal>().unwrap_or_default()
                + estimate.unwrap_or_default())
            .to_string();
            row.snapshot.unpriced_tokens = if estimate.is_some() {
                row.cost_source = "model_pricing".into();
                None
            } else {
                unpriced
                    .iter()
                    .any(|tokens| *tokens > 0)
                    .then_some(unpriced)
            };
        }
        let cost = row.snapshot.cost.parse::<Decimal>().unwrap_or_default()
            - previous.cost.parse::<Decimal>().unwrap_or_default();
        if delta.iter().all(|value| *value == 0) && calls == 0 && cost.is_zero() {
            // Learning an explicit zero price still resolves pending usage.
            // Persist that fact even though no monetary adjustment is needed.
            if row.snapshot.unpriced_tokens != previous.unpriced_tokens {
                state.cumulative_usage = Some(row.snapshot);
                db.with_conn(|conn| super::save_state_unchecked(conn, &source_id, &state))?;
                ledger.record_committed(&source_id, state);
            }
            continue;
        }
        // Two models can have identical counters. Cost corrections can also
        // return to a previous snapshot without changing last_seen. Identify
        // each committed delta by its full scope and retained ledger sequence.
        let identity = format!(
            "delta:{:x}:{}",
            Sha256::digest(source_id.as_bytes()),
            state.records.len()
        );
        let mut record = native_record(
            GatewayUsageTool::Hermes,
            &row.session,
            &identity,
            Some(row.model),
            TokenUsage {
                input_tokens: Some(delta[0]),
                output_tokens: Some(delta[1]),
                cache_read_tokens: Some(delta[2]),
                cache_creation_tokens: Some(delta[3]),
                ..Default::default()
            },
            row.snapshot
                .last_seen
                .unwrap_or(now - SESSION_SETTLE_SECONDS),
        );
        record.metadata.granularity = SessionUsageGranularity::Session;
        record.metadata.call_count = Some(calls);
        record.metadata.native_provider = row.provider;
        record.metadata.window_start = previous.last_seen.or(row.first_seen);
        record.metadata.window_end = row.snapshot.last_seen;
        record.metadata.cost_source = Some(row.cost_source);
        // An estimate can later be replaced by a smaller actual cost. The
        // cumulative adjustment is signed; it must not charge both values.
        record.reported_cost_usd = Some(cost.to_string());
        state.cumulative_usage = Some(row.snapshot);
        let (_state, changes) =
            persist_records(db, &source_id, state, vec![record], ledger, now)?;
        result.merge(changes);
    }
    if let Some(hash) = prices_hash {
        let extra = hermes_gate_extra_hash(hash, has_unsettled);
        super::record_external_db_stamp(
            db.instance_id(),
            ledger.epoch(),
            &gate_key,
            parser_revision,
            stamp,
            Some(extra),
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_names_are_normalized_for_case_insensitive_probes() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE Probe (Id TEXT, Directory TEXT)")
            .unwrap();
        let columns = columns(&connection, "Probe").unwrap();
        assert!(columns.contains("id"));
        assert!(columns.contains("directory"));
    }
}
