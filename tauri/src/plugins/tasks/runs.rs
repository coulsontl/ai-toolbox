//! Per-task JSONL execution traces.
//!
//! Traces are diagnostic data kept outside SQLite, so backups never carry task
//! output. Every free-form field is redacted with the shared `redact_secrets`
//! rules and truncated before it reaches disk. The newest
//! [`MAX_RUNS_PER_TASK`] records are retained.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use super::types::TaskRunRecord;
use crate::plugins::bun_host::redact_secrets;
use crate::plugins::paths::PluginPaths;

pub const MAX_RUNS_PER_TASK: usize = 50;
pub const MAX_RUN_TEXT_CHARS: usize = 64 * 1024;

static RUN_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn sanitize_text(text: &str) -> String {
    let redacted = redact_secrets(text);
    if redacted.chars().count() <= MAX_RUN_TEXT_CHARS {
        return redacted;
    }
    let mut truncated = redacted
        .chars()
        .take(MAX_RUN_TEXT_CHARS)
        .collect::<String>();
    truncated.push_str("\n…[truncated]");
    truncated
}

/// Redact and truncate every free-form field before serialization.
pub fn sanitize_record(mut record: TaskRunRecord) -> TaskRunRecord {
    record.output = sanitize_text(&record.output);
    record.message = record.message.map(|value| sanitize_text(&value));
    record.error = record.error.map(|value| sanitize_text(&value));
    record
}

fn read_lines(path: &Path) -> Vec<String> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            log::warn!("Failed to read task run log {}: {error}", path.display());
            Vec::new()
        }
    }
}

fn write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }
    let temp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    fs::write(&temp, contents)
        .map_err(|error| format!("Failed to write {}: {error}", temp.display()))?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("Failed to replace {}: {error}", path.display())
    })
}

/// Append one run, pruning the file to the newest 50 records.
pub fn append_run(paths: &PluginPaths, mut record: TaskRunRecord) -> Result<(), String> {
    if record.id.trim().is_empty() {
        record.id = uuid::Uuid::new_v4().simple().to_string();
    }
    let record = sanitize_record(record);
    let line = serde_json::to_string(&record)
        .map_err(|error| format!("Failed to encode a task run: {error}"))?;
    let path = paths.task_runs_path(&record.task_id);

    let _guard = RUN_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut lines = read_lines(&path);
    lines.push(line);
    if lines.len() > MAX_RUNS_PER_TASK {
        let excess = lines.len() - MAX_RUNS_PER_TASK;
        lines.drain(..excess);
    }
    let mut contents = lines.join("\n");
    contents.push('\n');
    write_atomic(&path, &contents)
}

/// Read runs newest-first.
pub fn list_runs(
    paths: &PluginPaths,
    task_id: &str,
    limit: usize,
) -> Result<Vec<TaskRunRecord>, String> {
    let path = paths.task_runs_path(task_id);
    let mut runs: Vec<TaskRunRecord> = read_lines(&path)
        .iter()
        .filter_map(|line| serde_json::from_str::<TaskRunRecord>(line).ok())
        .collect();
    runs.sort_by(|left, right| {
        right
            .started_at
            .cmp(&left.started_at)
            .then_with(|| right.id.cmp(&left.id))
    });
    let limit = if limit == 0 {
        MAX_RUNS_PER_TASK
    } else {
        limit.min(200)
    };
    runs.truncate(limit);
    Ok(runs)
}

/// Empty the run log without removing the file.
pub fn clear_runs(paths: &PluginPaths, task_id: &str) -> Result<(), String> {
    let path = paths.task_runs_path(task_id);
    if !path.exists() {
        return Ok(());
    }
    let _guard = RUN_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    write_atomic(&path, "")
}

/// Delete the run log entirely.
pub fn delete_runs_file(paths: &PluginPaths, task_id: &str) -> Result<(), String> {
    let path = paths.task_runs_path(task_id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Failed to delete {}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(task_id: &str, started_at: i64, output: &str) -> TaskRunRecord {
        TaskRunRecord {
            id: format!("run-{started_at}"),
            task_id: task_id.to_string(),
            trigger: "manual".to_string(),
            action_id: None,
            started_at,
            finished_at: started_at + 10,
            duration_ms: 10,
            status: "success".to_string(),
            level: None,
            message: Some("password=super-secret-value".to_string()),
            error: None,
            output: output.to_string(),
        }
    }

    #[test]
    fn append_and_list_are_newest_first() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        append_run(&paths, run("task-a", 100, "first")).unwrap();
        append_run(&paths, run("task-a", 200, "second")).unwrap();

        let runs = list_runs(&paths, "task-a", 10).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].started_at, 200);
        assert_eq!(runs[1].started_at, 100);
        assert!(list_runs(&paths, "task-b", 10).unwrap().is_empty());
    }

    #[test]
    fn records_are_redacted_before_disk() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        append_run(
            &paths,
            run("task-a", 100, r#"{"api_key":"sk-1234567890abcdef"}"#),
        )
        .unwrap();

        let raw = fs::read_to_string(paths.task_runs_path("task-a")).unwrap();
        assert!(!raw.contains("sk-1234567890abcdef"), "{raw}");
        assert!(!raw.contains("super-secret-value"), "{raw}");
        assert!(raw.contains("***"), "{raw}");
    }

    #[test]
    fn output_is_truncated_at_64k_characters() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let long = "a".repeat(MAX_RUN_TEXT_CHARS + 100);
        append_run(&paths, run("task-a", 100, &long)).unwrap();

        let runs = list_runs(&paths, "task-a", 1).unwrap();
        assert!(runs[0].output.ends_with("…[truncated]"));
        assert_eq!(
            runs[0].output.chars().count(),
            MAX_RUN_TEXT_CHARS + "\n…[truncated]".chars().count()
        );
    }

    #[test]
    fn only_the_newest_fifty_runs_are_kept() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        for index in 0..(MAX_RUNS_PER_TASK + 5) {
            append_run(&paths, run("task-a", index as i64, "ok")).unwrap();
        }
        let runs = list_runs(&paths, "task-a", 100).unwrap();
        assert_eq!(runs.len(), MAX_RUNS_PER_TASK);
        assert_eq!(runs.first().unwrap().started_at, 54);
        assert_eq!(runs.last().unwrap().started_at, 5);
    }

    #[test]
    fn clear_and_delete_are_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        append_run(&paths, run("task-a", 100, "ok")).unwrap();

        clear_runs(&paths, "task-a").unwrap();
        assert!(list_runs(&paths, "task-a", 10).unwrap().is_empty());
        delete_runs_file(&paths, "task-a").unwrap();
        assert!(!paths.task_runs_path("task-a").exists());
        delete_runs_file(&paths, "task-a").unwrap();
    }

    #[test]
    fn task_ids_cannot_escape_the_runs_directory() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        append_run(&paths, run("../../evil", 100, "ok")).unwrap();
        let path = paths.task_runs_path("../../evil");
        assert_eq!(path.parent(), Some(paths.task_runs_dir().as_path()));
        assert!(path.exists());
        assert!(!temp.path().join("evil.jsonl").exists());
    }
}
