//! Cron and interval schedule validation plus next-run computation.
//!
//! Cron expressions use exactly five fields. When a schedule carries an IANA
//! timezone name the occurrence is evaluated in that timezone; otherwise the
//! local timezone is used.

use std::str::FromStr;

use chrono::{DateTime, Local, TimeZone, Utc};
use chrono_tz::Tz;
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

/// Parse and validate an IANA timezone name such as `Asia/Shanghai`.
pub fn parse_timezone(timezone: &str) -> Result<Tz, String> {
    let trimmed = timezone.trim();
    trimmed
        .parse::<Tz>()
        .map_err(|_| format!("Invalid IANA timezone '{trimmed}'; use a name such as Asia/Shanghai"))
}

/// Validate and normalize one schedule.
pub fn normalize_schedule(schedule: &TaskSchedule) -> Result<TaskSchedule, String> {
    match schedule {
        TaskSchedule::Cron { expr, timezone } => {
            let expr = validate_cron_expr(expr)?;
            let timezone = match timezone
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(raw) => Some(parse_timezone(raw)?.name().to_string()),
                None => None,
            };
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

fn next_occurrence_ms<Z: TimeZone>(cron: &Cron, base: DateTime<Z>) -> Result<i64, String> {
    let next = cron
        .find_next_occurrence(&base, false)
        .map_err(|error| format!("Failed to compute the next run: {error}"))?;
    Ok(next.timestamp_millis())
}

fn collect_next_runs<Z: TimeZone>(
    cron: &Cron,
    mut cursor: DateTime<Z>,
    count: usize,
) -> Result<Vec<i64>, String> {
    let mut runs = Vec::with_capacity(count);
    for _ in 0..count {
        let next = cron
            .find_next_occurrence(&cursor, false)
            .map_err(|error| format!("Failed to compute the next run: {error}"))?;
        runs.push(next.timestamp_millis());
        cursor = next;
    }
    Ok(runs)
}

/// Next run timestamp in milliseconds, strictly after `from_ms`.
pub fn compute_next_run_ms(schedule: &TaskSchedule, from_ms: i64) -> Result<i64, String> {
    match normalize_schedule(schedule)? {
        TaskSchedule::Cron { expr, timezone } => {
            let cron = Cron::from_str(&expr)
                .map_err(|error| format!("Invalid cron expression '{expr}': {error}"))?;
            let base = DateTime::<Utc>::from_timestamp_millis(from_ms).unwrap_or_else(Utc::now);
            match timezone {
                Some(name) => {
                    let tz = parse_timezone(&name)?;
                    next_occurrence_ms(&cron, base.with_timezone(&tz))
                }
                None => next_occurrence_ms(&cron, base.with_timezone(&Local)),
            }
        }
        TaskSchedule::Interval { minutes } => Ok(from_ms + i64::from(minutes) * 60_000),
    }
}

/// Preview the next occurrences of a cron expression, newest last.
///
/// `timezone` is an optional IANA timezone name; when omitted or blank the
/// local timezone is used.
pub fn preview_next_runs(
    expr: &str,
    count: usize,
    timezone: Option<&str>,
) -> Result<Vec<i64>, String> {
    let expr = validate_cron_expr(expr)?;
    let cron = Cron::from_str(&expr)
        .map_err(|error| format!("Invalid cron expression '{expr}': {error}"))?;
    let limit = count.min(10);
    match timezone.map(str::trim).filter(|value| !value.is_empty()) {
        Some(name) => {
            let tz = parse_timezone(name)?;
            collect_next_runs(&cron, Utc::now().with_timezone(&tz), limit)
        }
        None => collect_next_runs(&cron, Local::now(), limit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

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
    fn parse_timezone_accepts_iana_names_and_rejects_unknown_or_traversal_input() {
        assert_eq!(
            parse_timezone(" Asia/Shanghai ").expect("valid").name(),
            "Asia/Shanghai"
        );
        assert_eq!(parse_timezone("UTC").expect("valid").name(), "UTC");
        for invalid in [
            "Mars/Phobos",
            "../../etc/passwd",
            "",
            "   ",
            "asia/shanghai",
        ] {
            let error = parse_timezone(invalid).unwrap_err();
            assert!(error.contains("Invalid IANA timezone"), "{error}");
        }
        assert!(validate_schedule(&TaskSchedule::Cron {
            expr: "0 9 * * *".to_string(),
            timezone: Some("Mars/Phobos".to_string()),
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
    fn cron_timezone_shifts_the_utc_timestamp_by_the_zone_offset() {
        let from_ms = Utc
            .with_ymd_and_hms(2026, 1, 10, 0, 0, 0)
            .single()
            .expect("timestamp")
            .timestamp_millis();
        let expected_utc = Utc
            .with_ymd_and_hms(2026, 1, 10, 8, 10, 0)
            .single()
            .expect("timestamp")
            .timestamp_millis();
        let cron = |timezone: &str| TaskSchedule::Cron {
            expr: "10 8 * * *".to_string(),
            timezone: Some(timezone.to_string()),
        };

        let utc = compute_next_run_ms(&cron("UTC"), from_ms).expect("utc");
        let shanghai = compute_next_run_ms(&cron("Asia/Shanghai"), from_ms).expect("shanghai");
        let new_york = compute_next_run_ms(&cron("America/New_York"), from_ms).expect("new york");

        assert_eq!(utc, expected_utc);
        // Asia/Shanghai is UTC+8 all year, so 08:10 local is 00:10 UTC.
        assert_eq!(shanghai, expected_utc - 8 * 3_600_000);
        // America/New_York is UTC-5 in January (EST), so 08:10 local is 13:10 UTC.
        assert_eq!(new_york, expected_utc + 5 * 3_600_000);

        let local = DateTime::<Utc>::from_timestamp_millis(shanghai)
            .expect("datetime")
            .with_timezone(&"Asia/Shanghai".parse::<Tz>().expect("tz"));
        assert_eq!((local.hour(), local.minute()), (8, 10));
    }

    #[test]
    fn cron_with_invalid_stored_timezone_is_rejected() {
        assert!(compute_next_run_ms(
            &TaskSchedule::Cron {
                expr: "10 8 * * *".to_string(),
                timezone: Some("Mars/Phobos".to_string()),
            },
            0,
        )
        .is_err());
    }

    #[test]
    fn preview_returns_ascending_occurrences_and_caps_the_count() {
        let runs = preview_next_runs("0 * * * *", 3, None).expect("preview");
        assert_eq!(runs.len(), 3);
        assert!(runs.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            preview_next_runs("* * * * *", 50, None)
                .expect("preview")
                .len(),
            10
        );
    }

    #[test]
    fn preview_honors_the_requested_timezone() {
        let runs = preview_next_runs("10 8 * * *", 3, Some("Asia/Shanghai")).expect("preview");
        assert_eq!(runs.len(), 3);
        assert!(runs.windows(2).all(|pair| pair[0] < pair[1]));
        let tz: Tz = "Asia/Shanghai".parse().expect("tz");
        for run in runs {
            let local = DateTime::<Utc>::from_timestamp_millis(run)
                .expect("datetime")
                .with_timezone(&tz);
            assert_eq!((local.hour(), local.minute()), (8, 10));
        }
        assert!(preview_next_runs("10 8 * * *", 3, Some("Mars/Phobos")).is_err());
    }
}
