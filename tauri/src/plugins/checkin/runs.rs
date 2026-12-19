//! Daily JSONL check-in run logs.
//!
//! One file per Beijing calendar day at
//! `<app_data>/plugins/checkin-runs/YYYY-MM-DD.jsonl`, pruned to the newest
//! [`DEFAULT_CHECKIN_RUNS_RETENTION_DAYS`] days on every append. Like
//! `test-runs/`, these files are disposable local diagnostics kept outside
//! SQLite and outside backups.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{Duration, NaiveDate};

use crate::plugins::paths::PluginPaths;

use super::planner;
use super::types::{
    CheckinRunRecord, CheckinRunsQuery, CheckinRunsResponse, DEFAULT_CHECKIN_RUNS_RETENTION_DAYS,
};

const DEFAULT_LIST_LIMIT: usize = 200;
const MAX_LIST_LIMIT: usize = 1_000;

static CHECKIN_RUN_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn lock_writes() -> std::sync::MutexGuard<'static, ()> {
    CHECKIN_RUN_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("jsonl"))
        .collect()
}

/// Beijing day used as the file name. The record's own day wins when it is a
/// valid `YYYY-MM-DD`, so the file name can never contain path syntax.
fn day_for_file(record: &CheckinRunRecord) -> String {
    let day = record.beijing_day.trim();
    if NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok() {
        return day.to_string();
    }
    planner::beijing_day(planner::beijing_now())
}

/// Append one run record to its Beijing day's file. Serialized in-process by
/// a mutex; older files are pruned at the same time.
pub fn append_run(paths: &PluginPaths, record: &CheckinRunRecord) -> Result<(), String> {
    let dir = paths.checkin_runs_dir();
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create {}: {error}", dir.display()))?;

    let _guard = lock_writes();
    let today = planner::beijing_now().date_naive();
    prune_old_files(&dir, today);

    let path = dir.join(format!("{}.jsonl", day_for_file(record)));
    let line = serde_json::to_string(record)
        .map_err(|error| format!("Failed to encode a check-in run record: {error}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("Failed to open {}: {error}", path.display()))?;
    file.write_all(line.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .map_err(|error| format!("Failed to append to {}: {error}", path.display()))
}

/// Delete day files older than the retention window. Only valid
/// `YYYY-MM-DD` files are considered.
fn prune_old_files(dir: &Path, today: NaiveDate) {
    let cutoff = today - Duration::days(DEFAULT_CHECKIN_RUNS_RETENTION_DAYS - 1);
    for path in jsonl_files(dir) {
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(date) = NaiveDate::parse_from_str(stem, "%Y-%m-%d") else {
            continue;
        };
        if date < cutoff {
            if let Err(error) = fs::remove_file(&path) {
                log::warn!(
                    "Failed to remove expired check-in run log {}: {error}",
                    path.display()
                );
            }
        }
    }
}

fn read_file_records(path: &Path) -> Vec<CheckinRunRecord> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) => {
            log::warn!("Failed to read check-in run log {}: {error}", path.display());
            return Vec::new();
        }
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<CheckinRunRecord>(&line).ok())
        .collect()
}

fn range_accepts(range: &str, beijing_day: &str, today: NaiveDate) -> bool {
    let days = match range {
        "today" => 1,
        "7d" => 7,
        "30d" => 30,
        _ => return true,
    };
    let Ok(day) = NaiveDate::parse_from_str(beijing_day.trim(), "%Y-%m-%d") else {
        return false;
    };
    let oldest = today - Duration::days(days - 1);
    day >= oldest && day <= today
}

fn record_matches(
    record: &CheckinRunRecord,
    range: &str,
    today: NaiveDate,
    provider_id: Option<&str>,
    source: Option<&str>,
    outcome: Option<&str>,
    search: Option<&str>,
) -> bool {
    if !range_accepts(range, &record.beijing_day, today) {
        return false;
    }
    if let Some(provider_id) = provider_id {
        if record.provider_id.trim() != provider_id {
            return false;
        }
    }
    if let Some(source) = source {
        if !record.source.eq_ignore_ascii_case(source) {
            return false;
        }
    }
    if let Some(outcome) = outcome {
        if !record.outcome.eq_ignore_ascii_case(outcome) {
            return false;
        }
    }
    if let Some(search) = search {
        let haystack = format!(
            "{} {} {} {} {} {} {} {} {} {} {}",
            record.provider_id,
            record.provider_name,
            record.account_key,
            record.account_display_name,
            record.plan_id,
            record.plan_name,
            record.window_label,
            record.source,
            record.outcome,
            record.message.as_deref().unwrap_or_default(),
            record.timestamp,
        )
        .to_lowercase();
        if !haystack.contains(search) {
            return false;
        }
    }
    true
}

/// List run records newest-first, applying the optional filters. `total` is
/// the number of matching records before `limit` is applied.
pub fn list_runs(
    paths: &PluginPaths,
    query: CheckinRunsQuery,
) -> Result<CheckinRunsResponse, String> {
    let dir = paths.checkin_runs_dir();
    if !dir.is_dir() {
        return Ok(CheckinRunsResponse::default());
    }
    let today = planner::beijing_now().date_naive();
    let range = query
        .range
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("all")
        .to_ascii_lowercase();
    let provider_id = query
        .provider_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let source = query
        .source
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let outcome = query
        .outcome
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let limit = query
        .limit
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);

    let mut files = jsonl_files(&dir);
    files.sort_by(|left, right| right.cmp(left));

    let mut records = Vec::new();
    for path in files {
        records.extend(read_file_records(&path));
    }
    records.retain(|record| {
        record_matches(
            record,
            &range,
            today,
            provider_id,
            source,
            outcome,
            search.as_deref(),
        )
    });
    records.sort_by(|left, right| {
        right
            .timestamp
            .cmp(&left.timestamp)
            .then_with(|| right.id.cmp(&left.id))
    });
    let total = records.len();
    records.truncate(limit);
    Ok(CheckinRunsResponse {
        items: records,
        total,
    })
}

/// Remove every stored run file and return how many non-empty lines were
/// deleted.
pub fn clear_runs(paths: &PluginPaths) -> Result<usize, String> {
    let dir = paths.checkin_runs_dir();
    if !dir.is_dir() {
        return Ok(0);
    }
    let _guard = lock_writes();
    let mut removed_records = 0usize;
    for path in jsonl_files(&dir) {
        if let Ok(file) = fs::File::open(&path) {
            removed_records += BufReader::new(file)
                .lines()
                .map_while(Result::ok)
                .filter(|line| !line.trim().is_empty())
                .count();
        }
        fs::remove_file(&path)
            .map_err(|error| format!("Failed to remove {}: {error}", path.display()))?;
    }
    Ok(removed_records)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, day: &str, timestamp: &str, provider: &str, source: &str, outcome: &str) -> CheckinRunRecord {
        CheckinRunRecord {
            id: id.to_string(),
            timestamp: timestamp.to_string(),
            beijing_day: day.to_string(),
            provider_id: provider.to_string(),
            provider_name: format!("{provider} channel"),
            account_key: format!("{provider}#1"),
            account_display_name: format!("{provider} display"),
            source: source.to_string(),
            plan_id: "default".to_string(),
            plan_name: "Default".to_string(),
            window_label: "07:00-07:30".to_string(),
            outcome: outcome.to_string(),
            credit: Some(1.0),
            streak: Some(2),
            message: Some(format!("message for {provider}")),
        }
    }

    fn paths_in_temp(temp: &tempfile::TempDir) -> PluginPaths {
        PluginPaths::new(temp.path())
    }

    #[test]
    fn append_writes_beijing_day_file_and_list_is_newest_first() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths_in_temp(&temp);
        let today = planner::beijing_now().date_naive();
        let day = today.format("%Y-%m-%d").to_string();
        append_run(
            &paths,
            &record("1", &day, &format!("{day}T07:05:00+08:00"), "alpha", "scheduled", "claimed"),
        )
        .unwrap();
        append_run(
            &paths,
            &record("2", &day, &format!("{day}T07:10:00+08:00"), "beta", "retry", "failed"),
        )
        .unwrap();

        assert!(paths.checkin_runs_dir().join(format!("{day}.jsonl")).is_file());
        let listed = list_runs(&paths, CheckinRunsQuery::default()).unwrap();
        assert_eq!(listed.total, 2);
        assert_eq!(listed.items[0].id, "2");
        assert_eq!(listed.items[1].id, "1");

        let limited = list_runs(
            &paths,
            CheckinRunsQuery {
                limit: Some(1),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(limited.total, 2);
        assert_eq!(limited.items.len(), 1);
        assert_eq!(limited.items[0].id, "2");
    }

    #[test]
    fn list_filters_by_provider_source_outcome_search_and_range() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths_in_temp(&temp);
        let today = planner::beijing_now().date_naive();
        let today_text = today.format("%Y-%m-%d").to_string();
        let day_7d = (today - Duration::days(3)).format("%Y-%m-%d").to_string();
        let day_30d = (today - Duration::days(10)).format("%Y-%m-%d").to_string();
        let day_old = (today - Duration::days(40)).format("%Y-%m-%d").to_string();
        append_run(
            &paths,
            &record("today", &today_text, &format!("{today_text}T07:00:00+08:00"), "alpha", "scheduled", "claimed"),
        )
        .unwrap();
        append_run(
            &paths,
            &record("week", &day_7d, &format!("{day_7d}T07:00:00+08:00"), "beta", "retry", "failed"),
        )
        .unwrap();
        append_run(
            &paths,
            &record("month", &day_30d, &format!("{day_30d}T07:00:00+08:00"), "alpha", "manual", "failed"),
        )
        .unwrap();
        // Older than retention: written directly to bypass append's pruning.
        fs::create_dir_all(paths.checkin_runs_dir()).unwrap();
        let old_path = paths.checkin_runs_dir().join(format!("{day_old}.jsonl"));
        let old_record = record("old", &day_old, &format!("{day_old}T07:00:00+08:00"), "alpha", "scheduled", "claimed");
        fs::write(&old_path, format!("{}\nnot-json\n", serde_json::to_string(&old_record).unwrap())).unwrap();

        let all = list_runs(&paths, CheckinRunsQuery::default()).unwrap();
        assert_eq!(all.total, 4);
        assert_eq!(
            all.items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
            vec!["today", "week", "month", "old"]
        );

        let today_only = list_runs(
            &paths,
            CheckinRunsQuery {
                range: Some("today".to_string()),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(today_only.total, 1);
        assert_eq!(today_only.items[0].id, "today");

        let week = list_runs(
            &paths,
            CheckinRunsQuery {
                range: Some("7d".to_string()),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(week.items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), vec!["today", "week"]);

        let month = list_runs(
            &paths,
            CheckinRunsQuery {
                range: Some("30d".to_string()),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(month.total, 3);

        let by_provider = list_runs(
            &paths,
            CheckinRunsQuery {
                provider_id: Some("alpha".to_string()),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(by_provider.total, 3);

        let by_source = list_runs(
            &paths,
            CheckinRunsQuery {
                source: Some("RETRY".to_string()),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(by_source.total, 1);
        assert_eq!(by_source.items[0].id, "week");

        let by_outcome = list_runs(
            &paths,
            CheckinRunsQuery {
                outcome: Some("failed".to_string()),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(by_outcome.total, 2);

        let by_search = list_runs(
            &paths,
            CheckinRunsQuery {
                search: Some("BETA DISPLAY".to_string()),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(by_search.total, 1);
        assert_eq!(by_search.items[0].id, "week");

        let no_match = list_runs(
            &paths,
            CheckinRunsQuery {
                search: Some("does-not-exist".to_string()),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(no_match.total, 0);
        assert!(no_match.items.is_empty());
    }

    #[test]
    fn append_prunes_files_older_than_thirty_days() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths_in_temp(&temp);
        let today = planner::beijing_now().date_naive();
        let dir = paths.checkin_runs_dir();
        fs::create_dir_all(&dir).unwrap();
        let kept_day = (today - Duration::days(DEFAULT_CHECKIN_RUNS_RETENTION_DAYS - 1))
            .format("%Y-%m-%d")
            .to_string();
        let expired_day = (today - Duration::days(DEFAULT_CHECKIN_RUNS_RETENTION_DAYS))
            .format("%Y-%m-%d")
            .to_string();
        let kept = dir.join(format!("{kept_day}.jsonl"));
        let expired = dir.join(format!("{expired_day}.jsonl"));
        fs::write(&kept, "").unwrap();
        fs::write(&expired, "").unwrap();
        let unrelated = dir.join("notes.txt");
        fs::write(&unrelated, "keep").unwrap();

        let today_text = today.format("%Y-%m-%d").to_string();
        append_run(
            &paths,
            &record("new", &today_text, &format!("{today_text}T07:00:00+08:00"), "alpha", "scheduled", "claimed"),
        )
        .unwrap();

        assert!(kept.is_file());
        assert!(!expired.exists());
        assert!(unrelated.is_file());
    }

    #[test]
    fn clear_runs_deletes_files_and_counts_records() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths_in_temp(&temp);
        assert_eq!(clear_runs(&paths).unwrap(), 0);

        let today_text = planner::beijing_now().date_naive().format("%Y-%m-%d").to_string();
        append_run(
            &paths,
            &record("a", &today_text, &format!("{today_text}T07:00:00+08:00"), "alpha", "scheduled", "claimed"),
        )
        .unwrap();
        append_run(
            &paths,
            &record("b", &today_text, &format!("{today_text}T07:01:00+08:00"), "beta", "scheduled", "failed"),
        )
        .unwrap();
        let removed = clear_runs(&paths).unwrap();
        assert_eq!(removed, 2);
        assert!(jsonl_files(&paths.checkin_runs_dir()).is_empty());
        let listed = list_runs(&paths, CheckinRunsQuery::default()).unwrap();
        assert_eq!(listed.total, 0);
    }

    #[test]
    fn invalid_record_day_falls_back_to_today_and_cannot_escape_the_directory() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths_in_temp(&temp);
        let today_text = planner::beijing_now().date_naive().format("%Y-%m-%d").to_string();
        let escaped = record("x", "../../evil", &format!("{today_text}T07:00:00+08:00"), "alpha", "manual", "claimed");
        append_run(&paths, &escaped).unwrap();
        assert!(paths.checkin_runs_dir().join(format!("{today_text}.jsonl")).is_file());
        assert!(!temp.path().join("evil.jsonl").exists());
    }
}
