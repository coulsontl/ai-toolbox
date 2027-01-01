use super::{
    save_state_unchecked, GatewayUsageTool, LazyLedger, SessionUsageRecord, SourceState,
    SqliteDbState,
};
use rusqlite::{params, Connection, OptionalExtension};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Exact saved contribution, also retained as the repair audit snapshot.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Contribution {
    date: String,
    model: String,
    /// Rollups are keyed by project too; older ledgers have no value here and
    /// fall back to the unknown-project bucket they were imported under.
    #[serde(default)]
    project: String,
    /// Rollup key dimensions beyond `model`: older ledgers lack these fields
    /// and deserialize to the empty legacy dimensions.
    #[serde(default)]
    request_model: String,
    #[serde(default)]
    pricing_model: String,
    #[serde(default)]
    pricing_tier: String,
    tokens: [u64; 4],
    extra: u64,
    calls: u64,
    cost: String,
    pub archived: bool,
}

impl Contribution {
    pub(super) fn set_cost(&mut self, cost: &str) {
        self.cost = cost.into();
    }
}

pub(super) fn read_contribution(
    conn: &Connection,
    request_id: &str,
) -> Result<Option<Contribution>, String> {
    conn.query_row(
        "SELECT date(created_at, 'unixepoch', 'localtime'), model, input_tokens, output_tokens,
                cache_read_tokens, cache_creation_tokens, extra_tokens, usage_request_count, total_cost_usd,
                COALESCE(project_path, ''),
                COALESCE(request_model, ''), COALESCE(pricing_model, ''), COALESCE(pricing_tier, '')
         FROM proxy_request_logs WHERE request_id = ?1 AND data_source = 'session' AND app_type = 'claude_desktop'",
        [request_id], |row| Ok(Contribution {
            date: row.get(0)?, model: row.get(1)?, project: row.get(9)?,
            tokens: [row.get::<_, i64>(2)?.max(0) as u64, row.get::<_, i64>(3)?.max(0) as u64,
                row.get::<_, i64>(4)?.max(0) as u64, row.get::<_, i64>(5)?.max(0) as u64],
            extra: row.get::<_, i64>(6)?.max(0) as u64, calls: row.get::<_, i64>(7)?.max(0) as u64,
            cost: row.get(8)?, archived: false,
            request_model: row.get(10)?, pricing_model: row.get(11)?, pricing_tier: row.get(12)?,
        }),
    ).optional().map_err(|error| error.to_string())
}

pub(super) fn mark_archived(conn: &Connection, cutoff: i64) -> Result<(), String> {
    let mut query = conn.prepare("SELECT request_id FROM proxy_request_logs WHERE data_source = 'session' AND app_type = 'claude_desktop' AND created_at < ?1").map_err(|error| error.to_string())?;
    let ids = query
        .query_map([cutoff], |row| row.get::<_, String>(0))
        .map_err(|error| error.to_string())?
        .collect::<Result<HashSet<_>, _>>()
        .map_err(|error| error.to_string())?;
    if ids.is_empty() {
        return Ok(());
    }
    let mut query = conn.prepare("SELECT id, json(data) FROM usage_session_state WHERE id LIKE 'claude_desktop:%'").map_err(|error| error.to_string())?;
    let rows = query
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let mut any_changed = false;
    for (source_id, json) in rows {
        let mut state: SourceState =
            serde_json::from_str(&json).map_err(|error| error.to_string())?;
        let mut changed = false;
        for (id, record) in &mut state.records {
            if ids.contains(id) {
                if let Some(accounting) = &mut record.accounting {
                    accounting.archived = true;
                    changed = true;
                }
            }
        }
        if changed {
            save_state_unchecked(conn, &source_id, &state)?;
            any_changed = true;
        }
    }
    if any_changed {
        // The caller commits this transaction; invalidating here drops any
        // cached index so the next sync re-reads the archived flags.
        super::invalidate_caches();
    }
    Ok(())
}

fn subtract(conn: &Connection, saved: &Contribution, require_exact: bool) -> Result<bool, String> {
    let existing = conn.query_row(
        "SELECT request_count, input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, extra_tokens, total_cost_usd
         FROM usage_daily_rollups WHERE date = ?1 AND app_type = 'claude_desktop' AND provider_id = 'session' AND model = ?2 AND project_path = ?3 AND request_model = ?4 AND pricing_model = ?5 AND pricing_tier = ?6 AND api_key_id = ''",
        params![saved.date, saved.model, saved.project, saved.request_model, saved.pricing_model, saved.pricing_tier], |row| Ok((row.get::<_, i64>(0)?,
            [row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?, row.get::<_, i64>(4)?], row.get::<_, i64>(5)?, row.get::<_, String>(6)?)),
    ).optional().map_err(|error| error.to_string())?;
    let Some((calls, tokens, extra, cost)) = existing else {
        return Ok(false);
    };
    let cost = cost.parse::<Decimal>().map_err(|error| error.to_string())?;
    let removed_cost = saved
        .cost
        .parse::<Decimal>()
        .map_err(|error| error.to_string())?;
    let counts_fit = calls >= saved.calls as i64
        && extra >= saved.extra as i64
        && tokens
            .iter()
            .zip(saved.tokens)
            .all(|(have, remove)| *have >= remove as i64);
    let exact = calls == saved.calls as i64
        && extra == saved.extra as i64
        && tokens
            .iter()
            .zip(saved.tokens)
            .all(|(have, remove)| *have == remove as i64)
        && cost == removed_cost;
    if !counts_fit || cost + Decimal::new(1, 9) < removed_cost || (require_exact && !exact) {
        return Ok(false);
    }
    if exact {
        conn.execute("DELETE FROM usage_daily_rollups WHERE date = ?1 AND app_type = 'claude_desktop' AND provider_id = 'session' AND model = ?2 AND project_path = ?3 AND request_model = ?4 AND pricing_model = ?5 AND pricing_tier = ?6 AND api_key_id = ''", params![saved.date, saved.model, saved.project, saved.request_model, saved.pricing_model, saved.pricing_tier])
            .map_err(|error| error.to_string())?;
    } else {
        conn.execute(
            "UPDATE usage_daily_rollups SET request_count = request_count - ?7, success_count = MAX(0, success_count - ?7),
                input_tokens = input_tokens - ?8, output_tokens = output_tokens - ?9,
                cache_read_tokens = cache_read_tokens - ?10, cache_creation_tokens = cache_creation_tokens - ?11,
                extra_tokens = extra_tokens - ?12, total_cost_usd = ?13
             WHERE date = ?1 AND app_type = 'claude_desktop' AND provider_id = 'session' AND model = ?2 AND project_path = ?3 AND request_model = ?4 AND pricing_model = ?5 AND pricing_tier = ?6 AND api_key_id = ''",
            params![saved.date, saved.model, saved.project, saved.request_model, saved.pricing_model, saved.pricing_tier,
                saved.calls as i64, saved.tokens[0] as i64, saved.tokens[1] as i64,
                saved.tokens[2] as i64, saved.tokens[3] as i64, saved.extra as i64, (cost - removed_cost).max(Decimal::ZERO).to_string()],
        ).map_err(|error| error.to_string())?;
    }
    Ok(true)
}

pub(super) fn retire_desktop_records(
    db: &SqliteDbState,
    ledger: &mut LazyLedger,
    records: Vec<SessionUsageRecord>,
) -> Result<u64, String> {
    if records.is_empty() {
        return Ok(0);
    }
    let candidates = records
        .into_iter()
        .filter(|record| record.cli_key == GatewayUsageTool::ClaudeDesktop)
        .map(|record| (record.request_id.clone(), record))
        .collect::<BTreeMap<_, _>>();
    if candidates.is_empty() {
        return Ok(0);
    }
    ledger.load_prefix(&format!("{}:", GatewayUsageTool::ClaudeDesktop.as_str()))?;
    let mut candidates = candidates
        .into_values()
        .filter_map(|record| {
            let old = ledger
                .loaded_states()
                .values()
                .filter_map(|state| state.records.get(&record.request_id))
                .find(|record| !record.retired)?
                .clone();
            (old.accounting.is_some()
                || old.fingerprint == record.legacy_fingerprint()
                || old.fingerprint == record.fingerprint())
            .then_some((record, old))
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Ok(0);
    }
    let mut repaired = HashMap::<String, Contribution>::new();
    let mut committed_states = Vec::<(String, SourceState)>::new();
    db.with_conn_mut(|conn| {
        let transaction = conn.transaction().map_err(|error| error.to_string())?;
        let mut legacy_groups = BTreeMap::<String, Vec<(String, Contribution)>>::new();
        for (record, previous) in candidates.drain(..) {
            if previous.matched_proxy_id.is_some() { continue; }
            if let Some(saved) = read_contribution(&transaction, &record.request_id)? {
                transaction.execute("DELETE FROM proxy_request_logs WHERE request_id = ?1 AND data_source = 'session'", [&record.request_id]).map_err(|error| error.to_string())?;
                repaired.insert(record.request_id, saved);
            } else if let Some(saved) = previous.accounting.filter(|saved| saved.archived) {
                if subtract(&transaction, &saved, false)? { repaired.insert(record.request_id, saved); }
            } else if record.model == "unknown" && record.reported_cost_usd.is_none() {
                // Old ledgers saved only fingerprints. Their unpriced unknown
                // bucket is repairable only when the entire bucket reconciles.
                let date: String = transaction.query_row("SELECT date(?1, 'unixepoch', 'localtime')", [record.created_at], |row| row.get(0)).map_err(|error| error.to_string())?;
                let saved = Contribution { date: date.clone(), model: "unknown".into(),
                    project: record.project_path.clone().unwrap_or_default(),
                    tokens: [record.usage.input_tokens.unwrap_or(0), record.usage.output_tokens.unwrap_or(0), record.usage.cache_read_tokens.unwrap_or(0), record.usage.cache_creation_tokens.unwrap_or(0)],
                    calls: 1, cost: "0".into(), archived: true, ..Default::default() };
                // Old ledgers recorded no project, so their bucket can only be
                // reconciled against the unknown-project rollup row.
                legacy_groups.entry(date).or_default().push((record.request_id, saved));
            }
        }
        for group in legacy_groups.into_values() {
            let mut total = group[0].1.clone();
            for (_, contribution) in group.iter().skip(1) {
                total.calls += contribution.calls;
                for index in 0..4 { total.tokens[index] += contribution.tokens[index]; }
            }
            if subtract(&transaction, &total, true)? { repaired.extend(group); }
        }
        for (source_id, state) in ledger.loaded_states().iter() {
            if !state.records.keys().any(|id| repaired.contains_key(id)) { continue; }
            let mut updated = state.clone();
            for (id, record) in &mut updated.records {
                if let Some(saved) = repaired.get(id) {
                    record.retired = true;
                    record.accounting = Some(saved.clone());
                }
            }
            save_state_unchecked(&transaction, source_id, &updated)?;
            committed_states.push((source_id.clone(), updated));
        }
        transaction.commit().map_err(|error| error.to_string())
    })?;
    for (source_id, state) in committed_states {
        ledger.record_committed(&source_id, state);
    }
    Ok(repaired.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;

    const MODEL: &str = "tier-test-model";
    const PROJECT: &str = "/repo";
    const DATE: &str = "2026-05-18";

    fn contribution(pricing_tier: &str) -> Contribution {
        Contribution {
            date: DATE.into(),
            model: MODEL.into(),
            project: PROJECT.into(),
            request_model: MODEL.into(),
            pricing_model: MODEL.into(),
            pricing_tier: pricing_tier.into(),
            tokens: [1000, 100, 50, 20],
            extra: 7,
            calls: 1,
            cost: "0.250000".into(),
            archived: true,
        }
    }

    fn create_tiered_rollups(db: &SqliteDbState, calls: i64, cost: &str) {
        db.with_conn(|conn| {
            conn.execute_batch(&format!(
                "INSERT INTO usage_daily_rollups
                    (date, app_type, provider_id, model, request_model, pricing_model, pricing_tier,
                     project_path, api_key_id, request_count, success_count, input_tokens, output_tokens,
                     cache_read_tokens, cache_creation_tokens, extra_tokens, total_cost_usd)
                 VALUES
                    ('{DATE}', 'claude_desktop', 'session', '{MODEL}', '{MODEL}', '{MODEL}', '',
                     '{PROJECT}', '', {calls}, {calls}, {inp}, {outp}, 50, 20, 7, '{cost}'),
                    ('{DATE}', 'claude_desktop', 'session', '{MODEL}', '{MODEL}', '{MODEL}', '272000',
                     '{PROJECT}', '', {calls}, {calls}, {inp}, {outp}, 50, 20, 7, '{cost}');",
                inp = 1000 * calls,
                outp = 100 * calls,
            ))
            .map_err(|error| error.to_string())
        })
        .unwrap();
    }

    fn rollup_rows(db: &SqliteDbState) -> Vec<(String, i64, String)> {
        db.with_conn(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT pricing_tier, request_count, total_cost_usd
                     FROM usage_daily_rollups
                     WHERE date = ?1 AND app_type = 'claude_desktop' AND provider_id = 'session'
                       AND model = ?2 AND project_path = ?3
                     ORDER BY pricing_tier",
                )
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map(params![DATE, MODEL, PROJECT], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(|error| error.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| error.to_string())?;
            Ok(rows)
        })
        .unwrap()
    }

    #[test]
    fn subtract_exact_deletes_only_the_matching_pricing_tier_row() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        create_tiered_rollups(&db, 1, "0.250000");

        db.with_conn(|conn| {
            assert!(subtract(conn, &contribution("272000"), true)?);
            Ok(())
        })
        .unwrap();

        assert_eq!(
            rollup_rows(&db),
            vec![(String::new(), 1, "0.250000".to_string())],
            "only the tiered row is deleted; the base-tier row must stay untouched"
        );
    }

    #[test]
    fn subtract_partial_updates_only_the_matching_pricing_tier_row() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        create_tiered_rollups(&db, 3, "0.750000");

        db.with_conn(|conn| {
            assert!(subtract(conn, &contribution("272000"), false)?);
            Ok(())
        })
        .unwrap();

        assert_eq!(
            rollup_rows(&db),
            vec![
                (String::new(), 3, "0.750000".to_string()),
                ("272000".to_string(), 2, "0.500000".to_string()),
            ],
            "only the tiered row is decremented; the base-tier row must stay untouched"
        );
    }
}
