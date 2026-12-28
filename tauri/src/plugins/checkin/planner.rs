//! Deterministic, pure check-in planning: Beijing-day clock helpers, window
//! resolution, deterministic account shuffle with bucket jitter, due-action
//! evaluation and the global `next_run_at` estimate.
//!
//! Nothing in this module touches SQLite, files or the Bun host. Every
//! function is deterministic for its inputs, which is what makes a schedule
//! stable across restarts on the same Beijing day and re-randomized on the
//! next day.

use std::collections::HashMap;

use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Timelike, Utc};
use sha2::{Digest, Sha256};

use crate::plugins::types::PluginAccountMetaRecord;

use super::types::{
    CheckinNotifyMode, CheckinPlan, CheckinRetryConfig, CheckinScheduleConfig,
    DEFAULT_CHECKIN_END_TIME, DEFAULT_CHECKIN_START_TIME,
};

const ORDER_HASH_PREFIX: &str = "ai-toolbox:checkin-order:v1";
const OFFSET_HASH_PREFIX: &str = "ai-toolbox:checkin-offset:v1";
const LAST_SECOND_OF_DAY: u32 = 24 * 3600 - 1;

pub fn beijing_zone() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("UTC+8 is a valid fixed offset")
}

pub fn beijing_now() -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&beijing_zone())
}

/// `YYYY-MM-DD` of the Beijing calendar day containing `now`.
pub fn beijing_day(now: DateTime<FixedOffset>) -> String {
    now.format("%Y-%m-%d").to_string()
}

/// Seconds since Beijing midnight, `0..86400`.
pub fn beijing_seconds_of_day(now: DateTime<FixedOffset>) -> u32 {
    now.time().num_seconds_from_midnight()
}

/// Beijing datetime for `day` at `seconds_of_day`.
pub fn beijing_datetime(
    day: NaiveDate,
    seconds_of_day: u32,
) -> Option<DateTime<FixedOffset>> {
    let midnight_naive = day.and_hms_opt(0, 0, 0)?;
    let midnight = beijing_zone()
        .from_local_datetime(&midnight_naive)
        .single()?;
    Some(midnight + Duration::seconds(i64::from(seconds_of_day.min(LAST_SECOND_OF_DAY))))
}

/// Beijing datetime for a `YYYY-MM-DD` string at `seconds_of_day`.
pub fn beijing_datetime_for_day(
    day: &str,
    seconds_of_day: u32,
) -> Option<DateTime<FixedOffset>> {
    let date = NaiveDate::parse_from_str(day.trim(), "%Y-%m-%d").ok()?;
    beijing_datetime(date, seconds_of_day)
}

/// Parse a strict `HH:mm` string into minutes since midnight.
pub fn parse_hhmm(value: &str) -> Option<u32> {
    let trimmed = value.trim();
    let (hour, minute) = trimmed.split_once(':')?;
    if hour.len() != 2 || minute.len() != 2 {
        return None;
    }
    if !hour.bytes().all(|byte| byte.is_ascii_digit())
        || !minute.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let hour: u32 = hour.parse().ok()?;
    let minute: u32 = minute.parse().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(hour * 60 + minute)
}

pub fn format_hhmm(minutes: u32) -> String {
    let clamped = minutes.min(23 * 60 + 59);
    format!("{:02}:{:02}", clamped / 60, clamped % 60)
}

pub fn validate_hhmm(value: &str) -> bool {
    parse_hhmm(value).is_some()
}

pub fn window_label(start_mins: u32, end_mins: u32) -> String {
    format!("{}-{}", format_hhmm(start_mins), format_hhmm(end_mins))
}

/// Effective `(start_mins, end_mins)` of one plan provider.
///
/// A custom start keeps the plan's window duration and is clamped to `23:59`.
/// An invalid custom value falls back to the plan's own window.
pub fn resolve_provider_window(
    plan: &CheckinPlan,
    custom_start_time: Option<&str>,
) -> (u32, u32) {
    let default_start =
        parse_hhmm(DEFAULT_CHECKIN_START_TIME).expect("default start time is valid");
    let default_end = parse_hhmm(DEFAULT_CHECKIN_END_TIME).expect("default end time is valid");
    let plan_start = parse_hhmm(&plan.start_time).unwrap_or(default_start);
    let plan_end = parse_hhmm(&plan.end_time).unwrap_or(default_end).max(plan_start);
    let duration = plan_end - plan_start;
    match custom_start_time.and_then(parse_hhmm) {
        Some(custom_start) => {
            let custom_end = custom_start.saturating_add(duration).min(23 * 60 + 59);
            (custom_start, custom_end)
        }
        None => (plan_start, plan_end),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputedSlot {
    pub account_key: String,
    pub scheduled_secs: u32,
}

fn hash_with_prefix(prefix: &str, parts: &[&str]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    for part in parts {
        hasher.update([0u8]);
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

fn digest_u64(digest: &[u8; 32]) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(bytes)
}

/// Deterministic per-day order and bucket jitter for one provider's enabled
/// accounts.
///
/// - Ordering hash: `SHA-256("ai-toolbox:checkin-order:v1\0" + seed + "\0" +
///   day + "\0" + plan_id + "\0" + provider_id + "\0" + account_key)`.
/// - With a non-zero window the span is split into `N` equal buckets in that
///   shuffled order; each account gets a deterministic offset inside its own
///   bucket from the offset hash. Accounts therefore never bunch up at the
///   same second, and the result is stable across restarts on one day while
///   changing on the next day.
pub fn compute_account_slots_for_provider(
    seed: &str,
    beijing_day: &str,
    plan_id: &str,
    provider_id: &str,
    enabled_account_keys: &[String],
    eff_start_secs: u32,
    eff_end_secs: u32,
) -> Vec<ComputedSlot> {
    let mut account_keys: Vec<&str> = enabled_account_keys.iter().map(String::as_str).collect();
    account_keys.sort_unstable();
    account_keys.dedup();
    if account_keys.is_empty() {
        return Vec::new();
    }

    let order_base = [seed, beijing_day, plan_id, provider_id];
    let mut ordered: Vec<(&str, [u8; 32])> = account_keys
        .into_iter()
        .map(|account_key| {
            let digest = hash_with_prefix(
                ORDER_HASH_PREFIX,
                &[
                    order_base[0],
                    order_base[1],
                    order_base[2],
                    order_base[3],
                    account_key,
                ],
            );
            (account_key, digest)
        })
        .collect();
    ordered.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(right.0)));

    let start = eff_start_secs.min(LAST_SECOND_OF_DAY);
    let end = eff_end_secs.max(start).min(LAST_SECOND_OF_DAY);
    if start == end {
        return ordered
            .into_iter()
            .map(|(account_key, _)| ComputedSlot {
                account_key: account_key.to_string(),
                scheduled_secs: start,
            })
            .collect();
    }

    let account_count = ordered.len() as u32;
    let span = end - start;
    let mut slots = Vec::with_capacity(ordered.len());
    for (index, (account_key, _)) in ordered.into_iter().enumerate() {
        let index = index as u32;
        let bucket_start = start + span.saturating_mul(index) / account_count;
        let bucket_end = start + span.saturating_mul(index + 1) / account_count;
        let bucket_len = bucket_end.saturating_sub(bucket_start);
        let offset_secs = if bucket_len == 0 {
            0
        } else {
            let digest = hash_with_prefix(
                OFFSET_HASH_PREFIX,
                &[
                    order_base[0],
                    order_base[1],
                    order_base[2],
                    order_base[3],
                    account_key,
                ],
            );
            (digest_u64(&digest) % u64::from(bucket_len)) as u32
        };
        slots.push(ComputedSlot {
            account_key: account_key.to_string(),
            scheduled_secs: bucket_start + offset_secs,
        });
    }
    slots.sort_by(|left, right| {
        left.scheduled_secs
            .cmp(&right.scheduled_secs)
            .then_with(|| left.account_key.cmp(&right.account_key))
    });
    slots
}

/// One enabled account of one plan provider, prepared for pure evaluation.
#[derive(Clone, Debug)]
pub struct CheckinAccountInput {
    pub plan_id: String,
    pub plan_name: String,
    pub plan_enabled: bool,
    pub provider_id: String,
    pub provider_name: String,
    pub account_key: String,
    pub account_display_name: String,
    pub account_enabled: bool,
    pub plugin_enabled: bool,
    pub window_start_mins: u32,
    pub window_end_mins: u32,
    /// Today's deterministic slot in seconds since Beijing midnight.
    pub scheduled_secs: u32,
    pub meta: PluginAccountMetaRecord,
    pub notify_mode: CheckinNotifyMode,
    pub notify_channel_ids: Vec<String>,
}

pub struct CheckinEvaluationInputs<'a> {
    pub config: &'a CheckinScheduleConfig,
    pub accounts: &'a [CheckinAccountInput],
}

/// One account the scheduler must check in right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueCheckinAction {
    pub plan_id: String,
    pub plan_name: String,
    pub provider_id: String,
    pub provider_name: String,
    pub account_key: String,
    pub account_display_name: String,
    /// `scheduled` | `retry`.
    pub source: String,
    /// Human-readable label: `定时签到` / `失败重试 #N` / `定时补签 HH:mm`.
    pub label: String,
    pub window_label: String,
    pub scheduled_at: String,
    /// `YYYY-MM-DD HH:mm` marker for a fixed retry slot, if this action is
    /// one; persisted so the same slot never fires twice on a day.
    pub fixed_retry_slot: Option<String>,
    /// Same-day retry counter before this action runs, matching the value
    /// `apply_checkin_result_to_record` would have read.
    pub retry_count_before_run: u32,
    pub notify_mode: CheckinNotifyMode,
    pub notify_channel_ids: Vec<String>,
}

fn parsed_outcome(meta: &PluginAccountMetaRecord) -> Option<&str> {
    meta.last_checkin_outcome
        .as_deref()
        .map(str::trim)
        .filter(|outcome| !outcome.is_empty())
}

fn parse_rfc3339(value: Option<&str>) -> Option<DateTime<FixedOffset>> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
}

fn parse_until(meta: &PluginAccountMetaRecord) -> Option<DateTime<FixedOffset>> {
    parse_rfc3339(meta.last_checkin_until.as_deref())
}

fn is_terminal_outcome(outcome: Option<&str>) -> bool {
    matches!(
        outcome,
        Some("claimed" | "done" | "ineligible" | "inactive" | "captcha" | "action_required")
    )
}

/// Whether the vendor's own calendar day has rolled past the last recorded
/// check-in, even though the Beijing calendar day is still the same.
///
/// A vendor can report a `until` boundary earlier than Beijing midnight (for
/// example `10:00` for a vendor whose day starts at 10:00). Once `now >= until`
/// and the last check-in happened before that boundary, the stored same-day
/// terminal outcome belongs to the vendor's *previous* day and must no longer
/// settle the current vendor day.
pub fn vendor_day_rolled(
    meta: &PluginAccountMetaRecord,
    now: DateTime<FixedOffset>,
) -> bool {
    let Some(until) = parse_until(meta) else {
        return false;
    };
    if now < until {
        return false;
    }
    match parse_rfc3339(meta.last_checkin_at.as_deref()) {
        Some(last_checkin_at) => last_checkin_at < until,
        None => true,
    }
}

pub fn effective_retry_count(meta: &PluginAccountMetaRecord, today: &str) -> u32 {
    if meta.last_checkin_day.as_deref() == Some(today) {
        meta.last_checkin_retry_count
    } else {
        0
    }
}

fn fixed_retry_entries(retry: &CheckinRetryConfig) -> Vec<(u32, String)> {
    let mut entries: Vec<(u32, String)> = retry
        .fixed_retry_times
        .iter()
        .filter_map(|raw| parse_hhmm(raw))
        .map(|minutes| (minutes * 60, format_hhmm(minutes)))
        .collect();
    entries.sort_by_key(|(secs, _)| *secs);
    entries.dedup_by_key(|(secs, _)| *secs);
    entries
}

fn latest_passed_fixed_retry(
    retry: &CheckinRetryConfig,
    now_secs: u32,
    scheduled_secs: u32,
) -> Option<(u32, String)> {
    fixed_retry_entries(retry)
        .into_iter()
        .filter(|(secs, _)| *secs <= now_secs && *secs >= scheduled_secs)
        .max_by_key(|(secs, _)| *secs)
}

fn next_future_fixed_retry(
    retry: &CheckinRetryConfig,
    now_secs: u32,
    scheduled_secs: u32,
) -> Option<(u32, String)> {
    fixed_retry_entries(retry)
        .into_iter()
        .filter(|(secs, _)| *secs > now_secs && *secs >= scheduled_secs)
        .min_by_key(|(secs, _)| *secs)
}

fn action_for_account(
    config: &CheckinScheduleConfig,
    input: &CheckinAccountInput,
    today: &str,
    today_date: NaiveDate,
    now: DateTime<FixedOffset>,
    now_secs: u32,
) -> Option<DueCheckinAction> {
    if !input.plan_enabled || !input.account_enabled || !input.plugin_enabled {
        return None;
    }
    let meta = &input.meta;
    // The vendor's own day boundary has not turned yet.
    if let Some(until) = parse_until(meta) {
        if now < until {
            return None;
        }
    }
    let outcome = parsed_outcome(meta);
    let same_day = meta.last_checkin_day.as_deref() == Some(today)
        && !vendor_day_rolled(meta, now);
    if same_day && is_terminal_outcome(outcome) {
        return None;
    }

    let label_window = window_label(input.window_start_mins, input.window_end_mins);
    let scheduled_at = beijing_datetime(today_date, input.scheduled_secs)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default();
    let effective_retries = if same_day {
        meta.last_checkin_retry_count
    } else {
        0
    };
    let base_action = |source: &str, label: String, fixed_retry_slot: Option<String>| {
        DueCheckinAction {
            plan_id: input.plan_id.clone(),
            plan_name: input.plan_name.clone(),
            provider_id: input.provider_id.clone(),
            provider_name: input.provider_name.clone(),
            account_key: input.account_key.clone(),
            account_display_name: input.account_display_name.clone(),
            source: source.to_string(),
            label,
            window_label: label_window.clone(),
            scheduled_at: scheduled_at.clone(),
            fixed_retry_slot,
            retry_count_before_run: effective_retries,
            notify_mode: input.notify_mode,
            notify_channel_ids: input.notify_channel_ids.clone(),
        }
    };

    let has_checked_today = same_day && outcome.is_some();
    if !has_checked_today && now_secs >= input.scheduled_secs {
        return Some(base_action("scheduled", "定时签到".to_string(), None));
    }
    let retry = &config.retry;
    if same_day && outcome == Some("failed") {
        if retry.auto_retry_enabled && effective_retries < retry.max_retries_per_day {
            let delay_elapsed = parse_rfc3339(meta.last_checkin_at.as_deref())
                .map(|at| {
                    now.signed_duration_since(at)
                        >= Duration::minutes(i64::from(retry.retry_delay_minutes))
                })
                .unwrap_or(true);
            if delay_elapsed {
                return Some(base_action(
                    "retry",
                    format!("失败重试 #{}", effective_retries + 1),
                    None,
                ));
            }
        }
    }

    if retry.fixed_retry_enabled {
        let fixed_eligible = !has_checked_today || outcome == Some("failed");
        if fixed_eligible {
            if let Some((_secs, time)) =
                latest_passed_fixed_retry(retry, now_secs, input.scheduled_secs)
            {
                let marker = format!("{today} {time}");
                let last_slot = if same_day {
                    meta.last_fixed_retry_slot.as_deref()
                } else {
                    None
                };
                if last_slot != Some(marker.as_str()) {
                    return Some(base_action(
                        "retry",
                        format!("定时补签 {time}"),
                        Some(marker),
                    ));
                }
            }
        }
    }

    None
}

/// Accounts due right now, in stable plan/provider/slot order.
pub fn evaluate_due_actions(
    inputs: &CheckinEvaluationInputs<'_>,
    now: DateTime<FixedOffset>,
) -> Vec<DueCheckinAction> {
    if !inputs.config.enabled {
        return Vec::new();
    }
    let today = beijing_day(now);
    let today_date = now.date_naive();
    let now_secs = beijing_seconds_of_day(now);
    inputs
        .accounts
        .iter()
        .filter_map(|input| {
            action_for_account(
                inputs.config,
                input,
                &today,
                today_date,
                now,
                now_secs,
            )
        })
        .collect()
}

/// Retry counter after one check-in run, matching
/// `store::apply_checkin_result_to_record`: `source == "retry"` increments the
/// previous same-day count; every other source resets it to zero.
pub fn retry_count_after_checkin(source: &str, retry_count_before_run: u32) -> u32 {
    if source.trim() == "retry" {
        retry_count_before_run.saturating_add(1)
    } else {
        0
    }
}

/// Whether a scheduled check-in result should trigger a notification.
///
/// Only automatic ticks call this; manual runs never notify.
/// - `Off` never notifies.
/// - `claimed` / `done` / `ineligible` / `inactive` notify only under `Always`.
/// - `captcha` / `action_required` need manual action and notify under
///   `OnFailure` and `Always`.
/// - Any other outcome (including `failed` and unknown errors) is a retryable
///   failure: it stays silent while another automatic delayed retry is still
///   scheduled (`autoRetryEnabled`, not a fixed retry slot, and the retry
///   counter after this run is below `maxRetriesPerDay`), otherwise it
///   notifies under `OnFailure` and `Always`.
pub fn should_notify_checkin_result(
    notify_mode: CheckinNotifyMode,
    retry: &CheckinRetryConfig,
    source: &str,
    fixed_retry_slot: Option<&str>,
    retry_count_before_run: u32,
    outcome: &str,
) -> bool {
    if notify_mode == CheckinNotifyMode::Off {
        return false;
    }
    let outcome = outcome.trim();
    match outcome {
        "claimed" | "done" | "ineligible" | "inactive" => {
            notify_mode == CheckinNotifyMode::Always
        }
        "captcha" | "action_required" => true,
        _ => {
            let retry_count_after_run = retry_count_after_checkin(source, retry_count_before_run);
            let will_auto_retry = retry.auto_retry_enabled
                && fixed_retry_slot.is_none()
                && retry_count_after_run < retry.max_retries_per_day;
            !will_auto_retry
        }
    }
}

fn keep_earliest(slot: &mut Option<DateTime<FixedOffset>>, candidate: DateTime<FixedOffset>) {
    match slot {
        Some(current) if *current <= candidate => {}
        _ => *slot = Some(candidate),
    }
}

/// Global next scheduled moment: today's pending slots, delayed failure
/// retries and future fixed retry slots; otherwise tomorrow's earliest slot of
/// an enabled plan that has enabled accounts.
pub fn compute_next_run_at(
    config: &CheckinScheduleConfig,
    accounts: &[CheckinAccountInput],
    now: DateTime<FixedOffset>,
) -> Option<String> {
    if !config.enabled {
        return None;
    }
    let today = beijing_day(now);
    let today_date = now.date_naive();
    let now_secs = beijing_seconds_of_day(now);
    let mut earliest: Option<DateTime<FixedOffset>> = None;

    for input in accounts {
        if !(input.plan_enabled && input.account_enabled && input.plugin_enabled) {
            continue;
        }
        let meta = &input.meta;
        if let Some(until) = parse_until(meta) {
            if now < until {
                if beijing_day(until) == today {
                    let scheduled =
                        beijing_datetime(today_date, input.scheduled_secs).unwrap_or(now);
                    keep_earliest(&mut earliest, until.max(scheduled));
                }
                continue;
            }
        }
        let outcome = parsed_outcome(meta);
        let same_day = meta.last_checkin_day.as_deref() == Some(today.as_str())
            && !vendor_day_rolled(meta, now);
        if same_day && is_terminal_outcome(outcome) {
            continue;
        }
        let has_checked_today = same_day && outcome.is_some();
        if !has_checked_today {
            let scheduled = beijing_datetime(today_date, input.scheduled_secs).unwrap_or(now);
            keep_earliest(&mut earliest, if scheduled > now { scheduled } else { now });
            continue;
        }
        if same_day && outcome == Some("failed") {
            let effective_retries = meta.last_checkin_retry_count;
            if config.retry.auto_retry_enabled
                && effective_retries < config.retry.max_retries_per_day
            {
                let retry_at = parse_rfc3339(meta.last_checkin_at.as_deref())
                    .map(|at| {
                        at + Duration::minutes(i64::from(config.retry.retry_delay_minutes))
                    })
                    .unwrap_or(now);
                keep_earliest(&mut earliest, if retry_at > now { retry_at } else { now });
            }
            if config.retry.fixed_retry_enabled {
                let last_slot = meta.last_fixed_retry_slot.as_deref();
                let mut consider_future = true;
                if let Some((_secs, time)) =
                    latest_passed_fixed_retry(&config.retry, now_secs, input.scheduled_secs)
                {
                    let marker = format!("{today} {time}");
                    if last_slot != Some(marker.as_str()) {
                        keep_earliest(&mut earliest, now);
                        consider_future = false;
                    }
                }
                if consider_future {
                    if let Some((secs, _time)) =
                        next_future_fixed_retry(&config.retry, now_secs, input.scheduled_secs)
                    {
                        if let Some(dt) = beijing_datetime(today_date, secs) {
                            keep_earliest(&mut earliest, dt);
                        }
                    }
                }
            }
        }
    }

    if let Some(candidate) = earliest {
        return Some(candidate.to_rfc3339());
    }

    // Nothing left today: estimate tomorrow's earliest slot among enabled
    // plans that still have enabled accounts.
    let tomorrow = today_date + Duration::days(1);
    let tomorrow_day = tomorrow.format("%Y-%m-%d").to_string();
    let mut group_slots: HashMap<(String, String), Vec<(String, u32)>> = HashMap::new();
    for input in accounts {
        if !(input.plan_enabled && input.account_enabled && input.plugin_enabled) {
            continue;
        }
        let key = (input.plan_id.clone(), input.provider_id.clone());
        if group_slots.contains_key(&key) {
            continue;
        }
        let mut account_keys: Vec<String> = accounts
            .iter()
            .filter(|other| {
                other.plan_enabled
                    && other.account_enabled
                    && other.plugin_enabled
                    && other.plan_id == input.plan_id
                    && other.provider_id == input.provider_id
            })
            .map(|other| other.account_key.clone())
            .collect();
        account_keys.sort();
        account_keys.dedup();
        let slots = compute_account_slots_for_provider(
            &config.random_seed,
            &tomorrow_day,
            &input.plan_id,
            &input.provider_id,
            &account_keys,
            input.window_start_mins * 60,
            input.window_end_mins * 60,
        )
        .into_iter()
        .map(|slot| (slot.account_key, slot.scheduled_secs))
        .collect();
        group_slots.insert(key, slots);
    }
    let mut earliest_tomorrow: Option<DateTime<FixedOffset>> = None;
    for input in accounts {
        if !(input.plan_enabled && input.account_enabled && input.plugin_enabled) {
            continue;
        }
        let key = (input.plan_id.clone(), input.provider_id.clone());
        let Some(slots) = group_slots.get(&key) else {
            continue;
        };
        let Some((_, secs)) = slots
            .iter()
            .find(|(account_key, _)| account_key == &input.account_key)
        else {
            continue;
        };
        let Some(mut candidate) = beijing_datetime(tomorrow, *secs) else {
            continue;
        };
        if let Some(until) = parse_until(&input.meta) {
            if until > candidate {
                candidate = until;
            }
        }
        keep_earliest(&mut earliest_tomorrow, candidate);
    }
    earliest_tomorrow.map(|dt| dt.to_rfc3339())
}

/// Snapshot status for one account slot.
pub fn classify_slot_status(
    meta: &PluginAccountMetaRecord,
    today: &str,
    now: DateTime<FixedOffset>,
) -> &'static str {
    let same_day = meta.last_checkin_day.as_deref() == Some(today)
        && !vendor_day_rolled(meta, now);
    let outcome = parsed_outcome(meta);
    if same_day {
        match outcome {
            Some("claimed" | "done") => return "done",
            Some("ineligible" | "inactive" | "captcha" | "action_required") => return "settled",
            Some("failed") => return "failed",
            _ => {}
        }
    }
    if let Some(until) = parse_until(meta) {
        if now < until {
            return "waiting_until";
        }
    }
    "pending"
}

/// Next retry moment shown on a failed slot, considering both automatic
/// delayed retries and the next fixed retry slot.
pub fn next_retry_at_for(
    meta: &PluginAccountMetaRecord,
    retry: &CheckinRetryConfig,
    scheduled_secs: u32,
    today: &str,
    now: DateTime<FixedOffset>,
) -> Option<String> {
    let same_day = meta.last_checkin_day.as_deref() == Some(today)
        && !vendor_day_rolled(meta, now);
    let outcome = parsed_outcome(meta);
    if !(same_day && outcome == Some("failed")) {
        return None;
    }
    let mut earliest: Option<DateTime<FixedOffset>> = None;
    let effective_retries = meta.last_checkin_retry_count;
    if retry.auto_retry_enabled && effective_retries < retry.max_retries_per_day {
        let retry_at = parse_rfc3339(meta.last_checkin_at.as_deref())
            .map(|at| at + Duration::minutes(i64::from(retry.retry_delay_minutes)))
            .unwrap_or(now);
        keep_earliest(&mut earliest, retry_at);
    }
    if retry.fixed_retry_enabled {
        let now_secs = beijing_seconds_of_day(now);
        let today_date = now.date_naive();
        if let Some((_secs, time)) =
            latest_passed_fixed_retry(retry, now_secs, scheduled_secs)
        {
            let marker = format!("{today} {time}");
            if meta.last_fixed_retry_slot.as_deref() != Some(marker.as_str()) {
                keep_earliest(&mut earliest, now);
            }
        }
        if let Some((secs, _time)) =
            next_future_fixed_retry(retry, now_secs, scheduled_secs)
        {
            if let Some(dt) = beijing_datetime(today_date, secs) {
                keep_earliest(&mut earliest, dt);
            }
        }
    }
    earliest.map(|dt| dt.to_rfc3339())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::checkin::types::{
        CheckinPlanProvider, CheckinRetryConfig, DEFAULT_MAX_RETRIES_PER_DAY,
        DEFAULT_RETRY_DELAY_MINUTES,
    };

    fn at(rfc3339: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(rfc3339).expect("valid rfc3339")
    }

    fn plan(id: &str, start: &str, end: &str) -> CheckinPlan {
        CheckinPlan {
            id: id.to_string(),
            name: format!("Plan {id}"),
            enabled: true,
            start_time: start.to_string(),
            end_time: end.to_string(),
            providers: vec![CheckinPlanProvider {
                provider_id: "demo".to_string(),
                custom_start_time: None,
                ..CheckinPlanProvider::default()
            }],
            last_run_at: None,
        }
    }

    fn config_with_plan(plan: CheckinPlan) -> CheckinScheduleConfig {
        CheckinScheduleConfig {
            enabled: true,
            random_seed: "0123456789abcdef0123456789abcdef".to_string(),
            plans: vec![plan],
            retry: CheckinRetryConfig::default(),
            updated_at: "2026-12-19T00:00:00+08:00".to_string(),
        }
    }

    fn input(plan: &CheckinPlan, scheduled_secs: u32, meta: PluginAccountMetaRecord) -> CheckinAccountInput {
        let (start_mins, end_mins) = resolve_provider_window(plan, None);
        CheckinAccountInput {
            plan_id: plan.id.clone(),
            plan_name: plan.name.clone(),
            plan_enabled: plan.enabled,
            provider_id: "demo".to_string(),
            provider_name: "Demo".to_string(),
            account_key: meta.id.clone(),
            account_display_name: meta.id.clone(),
            account_enabled: true,
            plugin_enabled: true,
            window_start_mins: start_mins,
            window_end_mins: end_mins,
            scheduled_secs,
            meta,
            notify_mode: CheckinNotifyMode::Off,
            notify_channel_ids: Vec::new(),
        }
    }

    fn base_meta(id: &str) -> PluginAccountMetaRecord {
        PluginAccountMetaRecord {
            id: id.to_string(),
            provider_id: "demo".to_string(),
            ..PluginAccountMetaRecord::default()
        }
    }

    #[test]
    fn hhmm_validation_and_formatting_are_strict() {
        assert_eq!(parse_hhmm("07:00"), Some(420));
        assert_eq!(parse_hhmm("23:59"), Some(1439));
        assert_eq!(parse_hhmm(" 7:00"), None);
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("07:60"), None);
        assert_eq!(parse_hhmm("7:0"), None);
        assert_eq!(format_hhmm(420), "07:00");
        assert_eq!(format_hhmm(1439), "23:59");
        assert_eq!(format_hhmm(5000), "23:59");
        assert!(validate_hhmm("12:30"));
        assert!(!validate_hhmm("1230"));
    }

    #[test]
    fn provider_window_keeps_plan_duration_for_custom_start() {
        let base_plan = plan("p", "07:00", "07:30");
        assert_eq!(resolve_provider_window(&base_plan, None), (420, 450));
        assert_eq!(resolve_provider_window(&base_plan, Some("09:15")), (555, 585));
        // Clamped to 23:59 near midnight.
        assert_eq!(resolve_provider_window(&base_plan, Some("23:45")), (1425, 1439));
        // Invalid custom value falls back to the plan window.
        assert_eq!(resolve_provider_window(&base_plan, Some("bad")), (420, 450));

        let zero_width = plan("p", "08:00", "08:00");
        assert_eq!(resolve_provider_window(&zero_width, None), (480, 480));
        assert_eq!(resolve_provider_window(&zero_width, Some("10:00")), (600, 600));
    }

    #[test]
    fn slots_are_deterministic_within_a_day_and_change_across_days() {
        let keys: Vec<String> = (0..6).map(|index| format!("demo#{index}")).collect();
        let start = 420 * 60;
        let end = 450 * 60;
        let first = compute_account_slots_for_provider(
            "seed-a", "2026-12-19", "plan-1", "demo", &keys, start, end,
        );
        let second = compute_account_slots_for_provider(
            "seed-a", "2026-12-19", "plan-1", "demo", &keys, start, end,
        );
        assert_eq!(first, second, "same day restart must be identical");

        // Different input order produces the same schedule.
        let mut reversed = keys.clone();
        reversed.reverse();
        let reversed_slots = compute_account_slots_for_provider(
            "seed-a", "2026-12-19", "plan-1", "demo", &reversed, start, end,
        );
        assert_eq!(first, reversed_slots);

        let next_day = compute_account_slots_for_provider(
            "seed-a", "2026-12-20", "plan-1", "demo", &keys, start, end,
        );
        assert_ne!(first, next_day, "a new day re-randomizes the order");

        let other_seed = compute_account_slots_for_provider(
            "seed-b", "2026-12-19", "plan-1", "demo", &keys, start, end,
        );
        assert_ne!(first, other_seed);
    }

    #[test]
    fn slots_are_sorted_spread_across_buckets_and_inside_the_window() {
        let keys: Vec<String> = (0..8).map(|index| format!("acct-{index}")).collect();
        let start = 420 * 60;
        let end = 450 * 60;
        let slots = compute_account_slots_for_provider(
            "seed-jitter", "2026-12-19", "plan-1", "demo", &keys, start, end,
        );
        assert_eq!(slots.len(), keys.len());
        assert!(slots.windows(2).all(|pair| pair[0].scheduled_secs <= pair[1].scheduled_secs));
        assert!(slots.iter().all(|slot| slot.scheduled_secs >= start && slot.scheduled_secs < end));

        let bucket_len = (end - start) / keys.len() as u32;
        let mut buckets = std::collections::HashSet::new();
        for slot in &slots {
            buckets.insert((slot.scheduled_secs - start) / bucket_len);
        }
        assert_eq!(
            buckets.len(),
            keys.len(),
            "each account must land in its own bucket: {slots:?}"
        );
        assert!(
            slots.iter().any(|slot| slot.scheduled_secs % 60 != 0),
            "jitter should not always sit on minute boundaries"
        );
    }

    #[test]
    fn zero_width_window_puts_every_account_on_the_start_second() {
        let keys: Vec<String> = (0..4).map(|index| format!("acct-{index}")).collect();
        let slots = compute_account_slots_for_provider(
            "seed", "2026-12-19", "plan-1", "demo", &keys, 30_000, 30_000,
        );
        assert_eq!(slots.len(), 4);
        assert!(slots.iter().all(|slot| slot.scheduled_secs == 30_000));
        let ordered = compute_account_slots_for_provider(
            "seed", "2026-12-19", "plan-1", "demo", &keys, 30_000, 30_000,
        );
        assert_eq!(slots, ordered);
    }

    #[test]
    fn action_required_settles_the_day_without_auto_retry() {
        let plan = plan("p", "07:00", "07:30");
        let mut config = config_with_plan(plan.clone());
        config.retry.auto_retry_enabled = true;
        config.retry.fixed_retry_enabled = true;
        config.retry.fixed_retry_times = vec!["12:00".to_string(), "20:00".to_string()];

        let mut meta = base_meta("demo");
        meta.last_checkin_day = Some("2026-12-19".to_string());
        meta.last_checkin_outcome = Some("action_required".to_string());
        meta.last_checkin_at = Some("2026-12-19T07:05:00+08:00".to_string());
        let accounts = vec![input(&plan, 420 * 60, meta.clone())];
        let now = at("2026-12-19T12:30:00+08:00");

        assert_eq!(classify_slot_status(&meta, "2026-12-19", now), "settled");
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts,
            },
            now,
        )
        .is_empty());
        let next = compute_next_run_at(&config, &accounts, now).expect("tomorrow estimate");
        assert!(next.starts_with("2026-12-20T07:"), "{next}");
    }

    #[test]
    fn scheduled_action_fires_only_after_the_slot_and_not_when_disabled() {
        let plan = plan("p", "07:00", "07:30");
        let mut config = config_with_plan(plan.clone());
        let slot = 425 * 60;
        let accounts = vec![input(&plan, slot, base_meta("demo"))];

        // Before the slot: nothing due.
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts,
            },
            at("2026-12-19T07:04:59+08:00"),
        )
        .is_empty());

        let due = evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts,
            },
            at("2026-12-19T07:05:00+08:00"),
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].source, "scheduled");
        assert_eq!(due[0].label, "定时签到");
        assert_eq!(due[0].window_label, "07:00-07:30");
        assert_eq!(due[0].fixed_retry_slot, None);

        // Global disabled switch silences everything.
        config.enabled = false;
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts,
            },
            at("2026-12-19T07:05:00+08:00"),
        )
        .is_empty());
    }

    #[test]
    fn disabled_plan_account_or_plugin_is_never_due() {
        let plan = plan("p", "07:00", "07:30");
        let config = config_with_plan(plan.clone());
        let now = at("2026-12-19T08:00:00+08:00");

        let mut plan_disabled_account = input(&plan, 420 * 60, base_meta("demo"));
        plan_disabled_account.plan_enabled = false;
        let mut account_disabled = input(&plan, 420 * 60, base_meta("demo"));
        account_disabled.account_enabled = false;
        let mut plugin_disabled = input(&plan, 420 * 60, base_meta("demo"));
        plugin_disabled.plugin_enabled = false;

        for account in [plan_disabled_account, account_disabled, plugin_disabled] {
            let accounts = vec![account];
            assert!(evaluate_due_actions(
                &CheckinEvaluationInputs {
                    config: &config,
                    accounts: &accounts,
                },
                now,
            )
            .is_empty());
        }
    }

    #[test]
    fn terminal_outcomes_and_vendor_until_settle_the_day() {
        let plan = plan("p", "07:00", "07:30");
        let config = config_with_plan(plan.clone());
        let now = at("2026-12-19T09:00:00+08:00");
        for outcome in [
            "claimed",
            "done",
            "ineligible",
            "inactive",
            "captcha",
            "action_required",
        ] {
            let mut meta = base_meta("demo");
            meta.last_checkin_day = Some("2026-12-19".to_string());
            meta.last_checkin_outcome = Some(outcome.to_string());
            let accounts = vec![input(&plan, 420 * 60, meta)];
            assert!(
                evaluate_due_actions(
                    &CheckinEvaluationInputs {
                        config: &config,
                        accounts: &accounts
                    },
                    now
                )
                .is_empty(),
                "{outcome} must settle the day"
            );
        }

        let mut waiting = base_meta("demo");
        waiting.last_checkin_day = Some("2026-12-18".to_string());
        waiting.last_checkin_outcome = Some("claimed".to_string());
        waiting.last_checkin_until = Some("2026-12-19T10:00:00+08:00".to_string());
        let accounts = vec![input(&plan, 420 * 60, waiting)];
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts
            },
            now
        )
        .is_empty());
        assert_eq!(
            evaluate_due_actions(
                &CheckinEvaluationInputs {
                    config: &config,
                    accounts: &accounts
                },
                at("2026-12-19T10:00:00+08:00")
            )
            .len(),
            1
        );
    }

    #[test]
    fn failed_checkin_retries_after_delay_and_respects_daily_cap() {
        let plan = plan("p", "07:00", "07:30");
        let mut config = config_with_plan(plan.clone());
        config.retry.auto_retry_enabled = true;
        config.retry.retry_delay_minutes = DEFAULT_RETRY_DELAY_MINUTES;
        config.retry.max_retries_per_day = DEFAULT_MAX_RETRIES_PER_DAY;

        let mut meta = base_meta("demo");
        meta.last_checkin_day = Some("2026-12-19".to_string());
        meta.last_checkin_outcome = Some("failed".to_string());
        meta.last_checkin_at = Some("2026-12-19T07:05:00+08:00".to_string());
        meta.last_checkin_retry_count = 0;
        let accounts = vec![input(&plan, 420 * 60, meta.clone())];

        // Too soon.
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts
            },
            at("2026-12-19T07:34:59+08:00")
        )
        .is_empty());

        let due = evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts,
            },
            at("2026-12-19T07:35:00+08:00"),
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].source, "retry");
        assert_eq!(due[0].label, "失败重试 #1");

        // Cap reached: no more automatic retries.
        meta.last_checkin_retry_count = DEFAULT_MAX_RETRIES_PER_DAY;
        let accounts = vec![input(&plan, 420 * 60, meta.clone())];
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts
            },
            at("2026-12-19T09:00:00+08:00")
        )
        .is_empty());

        // Turning auto retry off also stops it.
        meta.last_checkin_retry_count = 0;
        let accounts = vec![input(&plan, 420 * 60, meta)];
        config.retry.auto_retry_enabled = false;
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts
            },
            at("2026-12-19T09:00:00+08:00")
        )
        .is_empty());
    }

    #[test]
    fn fixed_retry_slots_fire_once_and_never_before_the_primary_slot() {
        let base_plan = plan("p", "07:00", "07:30");
        let mut config = config_with_plan(base_plan.clone());
        config.retry.auto_retry_enabled = false;
        config.retry.fixed_retry_enabled = true;
        config.retry.fixed_retry_times = vec!["12:00".to_string(), "20:00".to_string()];

        let mut failed_meta = base_meta("demo");
        failed_meta.last_checkin_day = Some("2026-12-19".to_string());
        failed_meta.last_checkin_outcome = Some("failed".to_string());
        failed_meta.last_checkin_at = Some("2026-12-19T07:05:00+08:00".to_string());
        let accounts = vec![input(&base_plan, 420 * 60, failed_meta.clone())];
        // 12:00 slot fires with the marker once it is reached.
        let due = evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts,
            },
            at("2026-12-19T12:01:00+08:00"),
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].source, "retry");
        assert_eq!(due[0].label, "定时补签 12:00");
        assert_eq!(
            due[0].fixed_retry_slot.as_deref(),
            Some("2026-12-19 12:00")
        );

        // After the marker is persisted the 12:00 slot does not repeat.
        let mut meta = base_meta("demo");
        meta.last_checkin_day = Some("2026-12-19".to_string());
        meta.last_checkin_outcome = Some("failed".to_string());
        meta.last_checkin_at = Some("2026-12-19T12:01:00+08:00".to_string());
        meta.last_fixed_retry_slot = Some("2026-12-19 12:00".to_string());
        let accounts = vec![input(&base_plan, 420 * 60, meta)];
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts
            },
            at("2026-12-19T12:02:00+08:00")
        )
        .is_empty());
        // At 20:00 the next fixed slot fires.
        let due = evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts,
            },
            at("2026-12-19T20:00:30+08:00"),
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].label, "定时补签 20:00");
        assert_eq!(
            due[0].fixed_retry_slot.as_deref(),
            Some("2026-12-19 20:00")
        );

        // A slot earlier than the account's own scheduled time is ignored.
        let late_plan = plan("p", "12:30", "13:00");
        let late_config = {
            let mut value = config_with_plan(late_plan.clone());
            value.retry.auto_retry_enabled = false;
            value.retry.fixed_retry_enabled = true;
            value.retry.fixed_retry_times = vec!["12:00".to_string(), "20:00".to_string()];
            value
        };
        let late_accounts = vec![input(
            &late_plan,
            12 * 3600 + 35 * 60,
            failed_meta,
        )];
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &late_config,
                accounts: &late_accounts
            },
            at("2026-12-19T12:40:00+08:00")
        )
        .is_empty());
        assert_eq!(
            evaluate_due_actions(
                &CheckinEvaluationInputs {
                    config: &late_config,
                    accounts: &late_accounts
                },
                at("2026-12-19T20:00:00+08:00")
            )
            .len(),
            1
        );
    }

    #[test]
    fn next_run_at_prefers_pending_today_then_falls_back_to_tomorrow() {
        let plan = plan("p", "07:00", "07:30");
        let mut config = config_with_plan(plan.clone());
        let slot = 425 * 60;
        let accounts = vec![input(&plan, slot, base_meta("demo"))];

        // Before the slot: today's scheduled time.
        assert_eq!(
            compute_next_run_at(&config, &accounts, at("2026-12-19T06:00:00+08:00")),
            Some("2026-12-19T07:05:00+08:00".to_string())
        );
        // Past the slot and still pending: due now.
        assert_eq!(
            compute_next_run_at(&config, &accounts, at("2026-12-19T07:06:00+08:00")),
            Some("2026-12-19T07:06:00+08:00".to_string())
        );

        // Failed today: the retry moment is next.
        let mut failed = base_meta("demo");
        failed.last_checkin_day = Some("2026-12-19".to_string());
        failed.last_checkin_outcome = Some("failed".to_string());
        failed.last_checkin_at = Some("2026-12-19T07:05:00+08:00".to_string());
        let failed_accounts = vec![input(&plan, slot, failed)];
        assert_eq!(
            compute_next_run_at(
                &config,
                &failed_accounts,
                at("2026-12-19T07:06:00+08:00")
            ),
            Some("2026-12-19T07:35:00+08:00".to_string())
        );

        // Fixed retry slot later today.
        config.retry.auto_retry_enabled = false;
        config.retry.fixed_retry_enabled = true;
        config.retry.fixed_retry_times = vec!["12:00".to_string()];
        assert_eq!(
            compute_next_run_at(
                &config,
                &failed_accounts,
                at("2026-12-19T07:06:00+08:00")
            ),
            Some("2026-12-19T12:00:00+08:00".to_string())
        );

        // Settled today: tomorrow's earliest slot.
        let mut settled = base_meta("demo");
        settled.last_checkin_day = Some("2026-12-19".to_string());
        settled.last_checkin_outcome = Some("claimed".to_string());
        let settled_accounts = vec![input(&plan, slot, settled)];
        let next = compute_next_run_at(
            &config_with_plan(plan.clone()),
            &settled_accounts,
            at("2026-12-19T08:00:00+08:00"),
        )
        .expect("tomorrow estimate");
        assert!(next.starts_with("2026-12-20T07:"), "{next}");

        // Disabled config has no next run.
        let mut disabled = config_with_plan(plan);
        disabled.enabled = false;
        assert_eq!(
            compute_next_run_at(&disabled, &accounts, at("2026-12-19T06:00:00+08:00")),
            None
        );
    }

    #[test]
    fn slot_status_and_next_retry_follow_the_metadata() {
        let now = at("2026-12-19T08:00:00+08:00");
        let retry = CheckinRetryConfig::default();
        let mut meta = base_meta("demo");
        assert_eq!(classify_slot_status(&meta, "2026-12-19", now), "pending");

        meta.last_checkin_until = Some("2026-12-19T09:00:00+08:00".to_string());
        assert_eq!(
            classify_slot_status(&meta, "2026-12-19", now),
            "waiting_until"
        );
        meta.last_checkin_until = None;

        for (outcome, expected) in [
            ("claimed", "done"),
            ("done", "done"),
            ("ineligible", "settled"),
            ("inactive", "settled"),
            ("captcha", "settled"),
            ("action_required", "settled"),
            ("failed", "failed"),
        ] {
            meta.last_checkin_day = Some("2026-12-19".to_string());
            meta.last_checkin_outcome = Some(outcome.to_string());
            assert_eq!(
                classify_slot_status(&meta, "2026-12-19", now),
                expected,
                "{outcome}"
            );
        }

        meta.last_checkin_at = Some("2026-12-19T07:50:00+08:00".to_string());
        meta.last_checkin_retry_count = 1;
        assert_eq!(
            next_retry_at_for(&meta, &retry, 420 * 60, "2026-12-19", now),
            Some("2026-12-19T08:20:00+08:00".to_string())
        );
        assert_eq!(
            effective_retry_count(&meta, "2026-12-19"),
            1
        );
        assert_eq!(effective_retry_count(&meta, "2026-12-20"), 0);
        assert_eq!(
            next_retry_at_for(&meta, &retry, 420 * 60, "2026-12-20", now),
            None
        );
    }

    #[test]
    fn vendor_day_rolled_only_when_until_passed_and_last_checkin_predates_it() {
        let mut meta = base_meta("demo");
        assert!(!vendor_day_rolled(
            &meta,
            at("2026-12-19T10:00:00+08:00")
        ));

        meta.last_checkin_until = Some("2026-12-19T10:00:00+08:00".to_string());
        // Missing last_checkin_at counts as pre-boundary.
        assert!(vendor_day_rolled(
            &meta,
            at("2026-12-19T10:00:00+08:00")
        ));

        meta.last_checkin_at = Some("2026-12-19T09:00:00+08:00".to_string());
        assert!(!vendor_day_rolled(
            &meta,
            at("2026-12-19T09:59:59+08:00")
        ));
        assert!(vendor_day_rolled(
            &meta,
            at("2026-12-19T10:00:00+08:00")
        ));
        assert!(vendor_day_rolled(
            &meta,
            at("2026-12-19T10:05:00+08:00")
        ));

        // A check-in at or after the boundary belongs to the new vendor day.
        meta.last_checkin_at = Some("2026-12-19T10:00:00+08:00".to_string());
        assert!(!vendor_day_rolled(
            &meta,
            at("2026-12-19T10:05:00+08:00")
        ));
        meta.last_checkin_at = Some("2026-12-19T10:01:00+08:00".to_string());
        assert!(!vendor_day_rolled(
            &meta,
            at("2026-12-19T10:05:00+08:00")
        ));
    }

    #[test]
    fn notification_decision_respects_mode_and_outcome_class() {
        let retry = CheckinRetryConfig::default();
        for outcome in [
            "claimed",
            "done",
            "ineligible",
            "inactive",
            "captcha",
            "action_required",
            "failed",
            "unknown_error",
        ] {
            assert!(
                !should_notify_checkin_result(
                    CheckinNotifyMode::Off,
                    &retry,
                    "scheduled",
                    None,
                    0,
                    outcome,
                ),
                "off must never notify for {outcome}"
            );
        }

        for outcome in ["claimed", "done", "ineligible", "inactive"] {
            assert!(
                !should_notify_checkin_result(
                    CheckinNotifyMode::OnFailure,
                    &retry,
                    "scheduled",
                    None,
                    0,
                    outcome,
                ),
                "on_failure must ignore {outcome}"
            );
            assert!(
                should_notify_checkin_result(
                    CheckinNotifyMode::Always,
                    &retry,
                    "scheduled",
                    None,
                    0,
                    outcome,
                ),
                "always must notify for {outcome}"
            );
        }

        for outcome in ["captcha", "action_required"] {
            for mode in [CheckinNotifyMode::OnFailure, CheckinNotifyMode::Always] {
                assert!(
                    should_notify_checkin_result(mode, &retry, "scheduled", None, 0, outcome),
                    "{mode:?} must notify for {outcome}"
                );
            }
        }
    }

    #[test]
    fn notification_decision_waits_while_an_automatic_retry_is_still_due() {
        let retry = CheckinRetryConfig {
            auto_retry_enabled: true,
            max_retries_per_day: 3,
            ..CheckinRetryConfig::default()
        };
        for mode in [CheckinNotifyMode::OnFailure, CheckinNotifyMode::Always] {
            // Scheduled failure resets the counter to 0 < 3: retries remain.
            assert!(!should_notify_checkin_result(
                mode, &retry, "scheduled", None, 2, "failed",
            ));
            // Retry #1 / #2 still leave room for another delayed retry.
            assert!(!should_notify_checkin_result(
                mode, &retry, "retry", None, 0, "failed",
            ));
            assert!(!should_notify_checkin_result(
                mode, &retry, "retry", None, 1, "failed",
            ));
            // Retry #3 reaches max_retries_per_day: exhausted, notify.
            assert!(should_notify_checkin_result(
                mode, &retry, "retry", None, 2, "failed",
            ));
            // Unknown failure outcomes follow the same retry rules.
            assert!(!should_notify_checkin_result(
                mode, &retry, "scheduled", None, 0, "weird_error",
            ));
            assert!(should_notify_checkin_result(
                mode, &retry, "retry", None, 2, "weird_error",
            ));
            // Fixed retry slots notify immediately even with retries left.
            assert!(should_notify_checkin_result(
                mode,
                &retry,
                "retry",
                Some("2026-12-19 12:00"),
                0,
                "failed",
            ));
        }

        // Auto retry off: the very first failure is final.
        let no_auto = CheckinRetryConfig {
            auto_retry_enabled: false,
            max_retries_per_day: 3,
            ..CheckinRetryConfig::default()
        };
        for mode in [CheckinNotifyMode::OnFailure, CheckinNotifyMode::Always] {
            assert!(should_notify_checkin_result(
                mode, &no_auto, "scheduled", None, 0, "failed",
            ));
        }

        // Single allowed retry: retry #1 exhausts the daily budget.
        let single = CheckinRetryConfig {
            auto_retry_enabled: true,
            max_retries_per_day: 1,
            ..CheckinRetryConfig::default()
        };
        assert!(!should_notify_checkin_result(
            CheckinNotifyMode::OnFailure,
            &single,
            "scheduled",
            None,
            0,
            "failed",
        ));
        assert!(should_notify_checkin_result(
            CheckinNotifyMode::OnFailure,
            &single,
            "retry",
            None,
            0,
            "failed",
        ));
    }

    #[test]
    fn retry_count_after_checkin_matches_result_recording() {
        assert_eq!(retry_count_after_checkin("scheduled", 5), 0);
        assert_eq!(retry_count_after_checkin("manual", 5), 0);
        assert_eq!(retry_count_after_checkin("retry", 0), 1);
        assert_eq!(retry_count_after_checkin("retry", 2), 3);
    }

    #[test]
    fn due_actions_carry_notify_config_and_retry_count_before_run() {
        let plan = plan("p", "07:00", "07:30");
        let config = config_with_plan(plan.clone());
        let mut scheduled_input = input(&plan, 420 * 60, base_meta("demo"));
        scheduled_input.notify_mode = CheckinNotifyMode::OnFailure;
        scheduled_input.notify_channel_ids = vec!["ch-a".to_string(), "ch-b".to_string()];
        let due = evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &[scheduled_input],
            },
            at("2026-12-19T07:05:00+08:00"),
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].source, "scheduled");
        assert_eq!(due[0].retry_count_before_run, 0);
        assert_eq!(due[0].notify_mode, CheckinNotifyMode::OnFailure);
        assert_eq!(
            due[0].notify_channel_ids,
            vec!["ch-a".to_string(), "ch-b".to_string()]
        );

        let mut failed_meta = base_meta("demo");
        failed_meta.last_checkin_day = Some("2026-12-19".to_string());
        failed_meta.last_checkin_outcome = Some("failed".to_string());
        failed_meta.last_checkin_at = Some("2026-12-19T07:05:00+08:00".to_string());
        failed_meta.last_checkin_retry_count = 1;
        let mut retry_input = input(&plan, 420 * 60, failed_meta);
        retry_input.notify_mode = CheckinNotifyMode::Always;
        let due = evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &[retry_input],
            },
            at("2026-12-19T07:35:00+08:00"),
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].source, "retry");
        assert_eq!(due[0].label, "失败重试 #2");
        assert_eq!(due[0].retry_count_before_run, 1);
        assert_eq!(due[0].notify_mode, CheckinNotifyMode::Always);
        assert!(due[0].notify_channel_ids.is_empty());
    }

    #[test]
    fn same_day_terminal_outcome_reopens_after_vendor_day_rolls() {
        let base_plan = plan("p", "07:00", "07:30");
        let config = config_with_plan(base_plan.clone());
        let mut meta = base_meta("demo");
        meta.last_checkin_day = Some("2026-12-19".to_string());
        meta.last_checkin_outcome = Some("done".to_string());
        meta.last_checkin_at = Some("2026-12-19T09:00:00+08:00".to_string());
        meta.last_checkin_until = Some("2026-12-19T10:00:00+08:00".to_string());
        let accounts = vec![input(&base_plan, 420 * 60, meta.clone())];

        // Before `until`: still settled for today.
        let before_until = at("2026-12-19T09:30:00+08:00");
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &accounts,
            },
            before_until,
        )
        .is_empty());
        assert_eq!(
            classify_slot_status(&meta, "2026-12-19", before_until),
            "done"
        );
        assert_eq!(
            compute_next_run_at(&config, &accounts, before_until).as_deref(),
            Some("2026-12-19T10:00:00+08:00")
        );

        // At and after `until`: the old same-day result is no longer terminal.
        for timestamp in [
            "2026-12-19T10:00:00+08:00",
            "2026-12-19T10:05:00+08:00",
        ] {
            let now = at(timestamp);
            let due = evaluate_due_actions(
                &CheckinEvaluationInputs {
                    config: &config,
                    accounts: &accounts,
                },
                now,
            );
            assert_eq!(due.len(), 1, "{timestamp}");
            assert_eq!(due[0].source, "scheduled");
            assert_eq!(due[0].label, "定时签到");
            assert_eq!(
                classify_slot_status(&meta, "2026-12-19", now),
                "pending"
            );
            assert_eq!(
                compute_next_run_at(&config, &accounts, now).as_deref(),
                Some(timestamp)
            );
        }

        // A new check-in after the boundary settles the vendor's new day.
        meta.last_checkin_at = Some("2026-12-19T10:05:00+08:00".to_string());
        let settled_accounts = vec![input(&base_plan, 420 * 60, meta.clone())];
        let after_new_checkin = at("2026-12-19T10:10:00+08:00");
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &settled_accounts,
            },
            after_new_checkin,
        )
        .is_empty());
        assert_eq!(
            classify_slot_status(&meta, "2026-12-19", after_new_checkin),
            "done"
        );
        let next = compute_next_run_at(&config, &settled_accounts, after_new_checkin)
            .expect("tomorrow estimate");
        assert!(next.starts_with("2026-12-20T07:"), "{next}");

        // A schedule later than `until` still waits for its own slot.
        let late_plan = plan("p", "12:00", "12:30");
        let mut roll_meta = base_meta("demo");
        roll_meta.last_checkin_day = Some("2026-12-19".to_string());
        roll_meta.last_checkin_outcome = Some("done".to_string());
        roll_meta.last_checkin_at = Some("2026-12-19T09:00:00+08:00".to_string());
        roll_meta.last_checkin_until = Some("2026-12-19T10:00:00+08:00".to_string());
        let late_accounts = vec![input(&late_plan, 12 * 3600 + 10 * 60, roll_meta)];
        let late_config = config_with_plan(late_plan);
        let early_after_until = at("2026-12-19T10:05:00+08:00");
        assert!(evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &late_config,
                accounts: &late_accounts,
            },
            early_after_until,
        )
        .is_empty());
        assert_eq!(
            compute_next_run_at(&late_config, &late_accounts, early_after_until).as_deref(),
            Some("2026-12-19T12:10:00+08:00")
        );
        assert_eq!(
            evaluate_due_actions(
                &CheckinEvaluationInputs {
                    config: &late_config,
                    accounts: &late_accounts,
                },
                at("2026-12-19T12:10:00+08:00"),
            )
            .len(),
            1
        );

        // A rolled failed attempt behaves like a fresh vendor day too.
        let mut rolled_failure = base_meta("demo");
        rolled_failure.last_checkin_day = Some("2026-12-19".to_string());
        rolled_failure.last_checkin_outcome = Some("failed".to_string());
        rolled_failure.last_checkin_at = Some("2026-12-19T09:00:00+08:00".to_string());
        rolled_failure.last_checkin_until = Some("2026-12-19T10:00:00+08:00".to_string());
        rolled_failure.last_checkin_retry_count = 3;
        let failure_accounts = vec![input(&base_plan, 420 * 60, rolled_failure.clone())];
        let rolled_now = at("2026-12-19T10:05:00+08:00");
        assert_eq!(
            classify_slot_status(&rolled_failure, "2026-12-19", rolled_now),
            "pending"
        );
        assert_eq!(
            next_retry_at_for(
                &rolled_failure,
                &CheckinRetryConfig::default(),
                420 * 60,
                "2026-12-19",
                rolled_now,
            ),
            None
        );
        let due = evaluate_due_actions(
            &CheckinEvaluationInputs {
                config: &config,
                accounts: &failure_accounts,
            },
            rolled_now,
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].source, "scheduled");
    }
}
