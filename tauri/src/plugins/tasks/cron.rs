//! Cron and interval schedule validation plus next-run computation.
//!
//! Cron expressions use exactly five fields and are evaluated in the local
//! timezone (the stored `timezone` is informational until a timezone-aware
//! runtime is introduced; no extra dependency is added for that).

use std::str::FromStr;

use chrono::{DateTime, Local, Utc};
use croner::Cron;

use super::types::TaskSchedule;

fn normalize_cron_expr(expr: &str) -> String {
    expr.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn validate_cron_expr(expr: &str) -> Result<String, String> {
    let normalized = normalize_cron_expr(expr);
    let fields = normalized
        .split(' ')
        .filter(|part| !part.is_empty())
        .count();
    if fields != 5 {
        return Err(
            "Cron schedule must have exactly 5 fields (minute hour day month weekday)".to_string(),
        );
    }
    Cron::from_str(&normalized)
        .map_err(|error| format!("Invalid cron expression '{normalized}': {error}"))?;
    Ok(normalized)
}

fn validate_timezone(timezone: &str) -> Result<(), String> {
    let trimmed = timezone.trim();
    let segments_valid = !trimmed.starts_with('/')
        && !trimmed.ends_with('/')
        && trimmed
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !segments_valid
        || !trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '+' | '.'))
    {
        return Err(format!(
            "Invalid timezone '{timezone}'; use an IANA name such as Asia/Shanghai"
        ));
    }
    Ok(())
}

/// Validate and normalize one schedule.
pub fn normalize_schedule(schedule: &TaskSchedule) -> Result<TaskSchedule, String> {
    match schedule {
        TaskSchedule::Cron { expr, timezone } => {
            let expr = validate_cron_expr(expr)?;
            let timezone = timezone
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            if let Some(timezone) = &timezone {
                validate_timezone(timezone)?;
            }
            Ok(TaskSchedule::Cron { expr, timezone })
        }
        TaskSchedule::Interval { minutes } => {
            if !(1..=43200).contains(minutes) {
                return Err("Interval schedules must be between 1 and 43200 minutes".to_string());
            }
            Ok(TaskSchedule::Interval { minutes: *minutes })
        }
    }
}

pub fn validate_schedule(schedule: &TaskSchedule) -> Result<(), String> {
    normalize_schedule(schedule).map(|_| ())
}

/// Next run timestamp in milliseconds, strictly after `from_ms`.
pub fn compute_next_run_ms(schedule: &TaskSchedule, from_ms: i64) -> Result<i64, String> {
    match normalize_schedule(schedule)? {
        TaskSchedule::Cron { expr, .. } => {
            let cron = Cron::from_str(&expr)
                .map_err(|error| format!("Invalid cron expression '{expr}': {error}"))?;
            let base = DateTime::<Utc>::from_timestamp_millis(from_ms)
                .unwrap_or_else(Utc::now)
                .with_timezone(&Local);
            let next = cron
                .find_next_occurrence(&base, false)
                .map_err(|error| format!("Failed to compute the next run: {error}"))?;
            Ok(next.timestamp_millis())
        }
        TaskSchedule::Interval { minutes } => Ok(from_ms + i64::from(minutes) * 60_000),
    }
}

/// Preview the next occurrences of a cron expression, newest last.
pub fn preview_next_runs(expr: &str, count: usize) -> Result<Vec<i64>, String> {
    let expr = validate_cron_expr(expr)?;
    let cron = Cron::from_str(&expr)
        .map_err(|error| format!("Invalid cron expression '{expr}': {error}"))?;
    let mut cursor = Local::now();
    let mut runs = Vec::new();
    for _ in 0..count.min(10) {
        let next = cron
            .find_next_occurrence(&cursor, false)
            .map_err(|error| format!("Failed to compute the next run: {error}"))?;
        runs.push(next.timestamp_millis());
        cursor = next;
    }
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_five_field_cron_and_normalizes_whitespace() {
        let schedule = TaskSchedule::Cron {
            expr: "  0   9 * * *  ".to_string(),
            timezone: Some(" Asia/Shanghai ".to_string()),
        };
        assert_eq!(
            normalize_schedule(&schedule).expect("valid"),
            TaskSchedule::Cron {
                expr: "0 9 * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            }
        );
    }

    #[test]
    fn rejects_invalid_cron_intervals_and_timezones() {
        for expr in ["", "0 9 * *", "0 9 * * * *", "61 * * * *"] {
            assert!(
                validate_schedule(&TaskSchedule::Cron {
                    expr: expr.to_string(),
                    timezone: None,
                })
                .is_err(),
                "{expr} must be rejected"
            );
        }
        assert!(validate_schedule(&TaskSchedule::Interval { minutes: 0 }).is_err());
        assert!(validate_schedule(&TaskSchedule::Interval { minutes: 43_201 }).is_err());
        assert!(validate_schedule(&TaskSchedule::Cron {
            expr: "0 9 * * *".to_string(),
            timezone: Some("../../etc/passwd".to_string()),
        })
        .is_err());
    }

    #[test]
    fn interval_next_run_is_a_fixed_delay() {
        assert_eq!(
            compute_next_run_ms(&TaskSchedule::Interval { minutes: 5 }, 1_000).expect("next"),
            1_000 + 5 * 60_000
        );
        assert_eq!(
            compute_next_run_ms(&TaskSchedule::Interval { minutes: 43_200 }, 0).expect("next"),
            43_200 * 60_000
        );
    }

    #[test]
    fn cron_next_run_is_strictly_in_the_future() {
        let now = Local::now().timestamp_millis();
        let next = compute_next_run_ms(
            &TaskSchedule::Cron {
                expr: "* * * * *".to_string(),
                timezone: None,
            },
            now,
        )
        .expect("next");
        assert!(next > now);
        assert!(next - now <= 60_000);
    }

    #[test]
    fn preview_returns_ascending_occurrences_and_caps_the_count() {
        let runs = preview_next_runs("0 * * * *", 3).expect("preview");
        assert_eq!(runs.len(), 3);
        assert!(runs.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            preview_next_runs("* * * * *", 50).expect("preview").len(),
            10
        );
    }
}
