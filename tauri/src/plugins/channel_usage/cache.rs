//! Persistent quota snapshot cache for custom channels.
//!
//! Stored at `<app_data>/plugins/custom-channel-quotas.json`. This file is
//! intentionally outside the settings backup whitelist (`plugins/keys/`,
//! `plugin-auth.json`, `packages/`, `data/`, `task-storage/`, `local/`), so
//! cached quotas are disposable local state and are never uploaded.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::plugins::custom_channels::api_key_preview;
use crate::plugins::paths::PluginPaths;

use super::http::UsageError;
use super::types::{
    ChannelKeyQuotaSnapshot, ChannelQuotaItem, ChannelQuotaRecord, ACCOUNT_KEY_REF,
};

pub const MAX_PLUGIN_QUOTA_REPORT_BYTES: usize = 256 * 1024;
pub const MAX_PLUGIN_QUOTA_REPORT_ITEMS: usize = 64;
const MAX_REPORT_TEXT_CHARS: usize = 512;
const MAX_REPORT_PLAN_CHARS: usize = 256;
const MAX_REPORT_ERROR_CHARS: usize = 1024;
const MAX_FINITE_QUOTA: f64 = 1e15;
const CACHE_FILE_VERSION: u32 = 1;

static QUOTA_CACHE_LOCK: Mutex<()> = Mutex::new(());

fn lock_cache() -> MutexGuard<'static, ()> {
    QUOTA_CACHE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn default_cache_version() -> u32 {
    CACHE_FILE_VERSION
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaCacheFile {
    #[serde(default = "default_cache_version")]
    version: u32,
    #[serde(default)]
    channels: BTreeMap<String, ChannelQuotaRecord>,
}

impl Default for QuotaCacheFile {
    fn default() -> Self {
        Self {
            version: CACHE_FILE_VERSION,
            channels: BTreeMap::new(),
        }
    }
}

pub fn format_cache_timestamp(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn load_cache(paths: &PluginPaths) -> Result<QuotaCacheFile, String> {
    let path = paths.custom_channel_quotas_path();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(QuotaCacheFile::default()),
        Err(error) => {
            return Err(format!(
                "Failed to read '{}': {error}",
                path.display()
            ))
        }
    };
    if bytes.is_empty() {
        return Ok(QuotaCacheFile::default());
    }
    serde_json::from_slice::<QuotaCacheFile>(&bytes)
        .map_err(|error| format!("Invalid custom channel quota cache: {error}"))
}

fn save_cache(paths: &PluginPaths, cache: &QuotaCacheFile) -> Result<(), String> {
    let path = paths.custom_channel_quotas_path();
    let bytes = serde_json::to_vec_pretty(cache)
        .map_err(|error| format!("Failed to serialize quota cache: {error}"))?;
    write_atomic(&path, &bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("'{}' has no parent folder", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("custom-channel-quotas.json");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = parent.join(format!(".{file_name}.{}.{nonce}.tmp", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "Failed to write '{}': {error}",
            temporary.display()
        ));
    }
    if let Err(error) = rename_retrying_sharing_violation(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("Failed to replace '{}': {error}", path.display()));
    }
    Ok(())
}

fn rename_retrying_sharing_violation(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_error = None;
    for attempt in 0..3 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let sharing_violation = cfg!(windows) && error.raw_os_error() == Some(32);
                if !sharing_violation {
                    return Err(error);
                }
                last_error = Some(error);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
    Err(last_error.expect("a failed rename always records its error"))
}

/// One query attempt for a single key (or for `"__account__"`).
#[derive(Clone, Debug)]
pub struct KeyQueryOutcome {
    pub key_ref: String,
    pub key_preview: String,
    pub source: String,
    pub source_plugin_id: Option<String>,
    pub plan: Option<String>,
    pub items: Vec<ChannelQuotaItem>,
    pub error: Option<UsageError>,
}

/// Apply one or more query outcomes to the cache, preserving last-known-good
/// data on transient failures.
pub fn record_query_outcomes(
    paths: &PluginPaths,
    channel_id: &str,
    account_scope: bool,
    outcomes: Vec<KeyQueryOutcome>,
    replace_all_entries: bool,
    now: DateTime<Utc>,
) -> Result<ChannelQuotaRecord, String> {
    let _guard = lock_cache();
    let mut cache = load_cache(paths)?;
    let timestamp = format_cache_timestamp(now);
    let existing = cache.channels.get(channel_id).cloned();
    let existing_by_ref: HashMap<&str, &ChannelKeyQuotaSnapshot> = existing
        .as_ref()
        .map(|record| {
            record
                .entries
                .iter()
                .map(|entry| (entry.key_ref.as_str(), entry))
                .collect()
        })
        .unwrap_or_default();

    let mut next_entries: Vec<ChannelKeyQuotaSnapshot> = Vec::new();
    if account_scope {
        for outcome in &outcomes {
            let previous = existing_by_ref.get(outcome.key_ref.as_str()).copied();
            next_entries.push(build_snapshot_from_outcome(outcome, previous, &timestamp));
        }
    } else if replace_all_entries {
        for outcome in &outcomes {
            let previous = existing_by_ref.get(outcome.key_ref.as_str()).copied();
            next_entries.push(build_snapshot_from_outcome(outcome, previous, &timestamp));
        }
    } else {
        next_entries = existing
            .as_ref()
            .map(|record| record.entries.clone())
            .unwrap_or_default();
        for outcome in &outcomes {
            let previous = next_entries
                .iter()
                .find(|entry| entry.key_ref == outcome.key_ref)
                .cloned();
            let snapshot = build_snapshot_from_outcome(outcome, previous.as_ref(), &timestamp);
            if let Some(slot) = next_entries
                .iter_mut()
                .find(|entry| entry.key_ref == outcome.key_ref)
            {
                *slot = snapshot;
            } else {
                next_entries.push(snapshot);
            }
        }
    }

    let record = ChannelQuotaRecord {
        channel_id: channel_id.to_string(),
        account_scope,
        entries: next_entries,
        updated_at: timestamp,
    };
    cache.channels.insert(channel_id.to_string(), record.clone());
    save_cache(paths, &cache)?;
    Ok(record)
}

fn build_snapshot_from_outcome(
    outcome: &KeyQueryOutcome,
    previous: Option<&ChannelKeyQuotaSnapshot>,
    now: &str,
) -> ChannelKeyQuotaSnapshot {
    match &outcome.error {
        None => ChannelKeyQuotaSnapshot {
            key_ref: outcome.key_ref.clone(),
            key_preview: if outcome.key_preview.is_empty() {
                previous.map(|entry| entry.key_preview.clone()).unwrap_or_default()
            } else {
                outcome.key_preview.clone()
            },
            source: outcome.source.clone(),
            source_plugin_id: outcome.source_plugin_id.clone(),
            plan: outcome.plan.clone(),
            items: outcome.items.clone(),
            ok: true,
            stale: false,
            error: None,
            updated_at: Some(now.to_string()),
            last_attempt_at: now.to_string(),
        },
        Some(error) if error.transient => {
            let had_success = previous.is_some_and(|entry| entry.ok && entry.updated_at.is_some());
            if had_success {
                let previous = previous.expect("had_success implies previous");
                ChannelKeyQuotaSnapshot {
                    key_ref: outcome.key_ref.clone(),
                    key_preview: if outcome.key_preview.is_empty() {
                        previous.key_preview.clone()
                    } else {
                        outcome.key_preview.clone()
                    },
                    source: if previous.source.is_empty() {
                        outcome.source.clone()
                    } else {
                        previous.source.clone()
                    },
                    source_plugin_id: if previous.source_plugin_id.is_some() {
                        previous.source_plugin_id.clone()
                    } else {
                        outcome.source_plugin_id.clone()
                    },
                    plan: previous.plan.clone(),
                    items: previous.items.clone(),
                    ok: true,
                    stale: true,
                    error: Some(error.message.clone()),
                    updated_at: previous.updated_at.clone(),
                    last_attempt_at: now.to_string(),
                }
            } else {
                ChannelKeyQuotaSnapshot {
                    key_ref: outcome.key_ref.clone(),
                    key_preview: outcome.key_preview.clone(),
                    source: outcome.source.clone(),
                    source_plugin_id: outcome.source_plugin_id.clone(),
                    plan: None,
                    items: Vec::new(),
                    ok: false,
                    stale: false,
                    error: Some(error.message.clone()),
                    updated_at: None,
                    last_attempt_at: now.to_string(),
                }
            }
        }
        Some(error) => ChannelKeyQuotaSnapshot {
            key_ref: outcome.key_ref.clone(),
            key_preview: outcome.key_preview.clone(),
            source: outcome.source.clone(),
            source_plugin_id: outcome.source_plugin_id.clone(),
            plan: None,
            items: Vec::new(),
            ok: false,
            stale: false,
            error: Some(error.message.clone()),
            updated_at: None,
            last_attempt_at: now.to_string(),
        },
    }
}

pub fn list_channel_quotas(paths: &PluginPaths) -> Result<Vec<ChannelQuotaRecord>, String> {
    let _guard = lock_cache();
    let cache = load_cache(paths)?;
    Ok(cache
        .channels
        .into_values()
        .filter(|record| !record.entries.is_empty())
        .collect())
}

pub fn get_channel_quota_record(
    paths: &PluginPaths,
    channel_id: &str,
) -> Result<Option<ChannelQuotaRecord>, String> {
    let _guard = lock_cache();
    let cache = load_cache(paths)?;
    Ok(cache.channels.get(channel_id).cloned())
}

/// Remove every cached snapshot for a deleted custom channel.
pub fn clear_channel(paths: &PluginPaths, channel_id: &str) -> Result<(), String> {
    let _guard = lock_cache();
    let mut cache = load_cache(paths)?;
    if cache.channels.remove(channel_id).is_none() {
        return Ok(());
    }
    if cache.channels.is_empty() {
        // Keep the file rather than racing with concurrent readers; an empty
        // cache is valid and tiny.
    }
    save_cache(paths, &cache)
}

/// Drop cached entries whose API key is no longer present on the channel.
/// Account-level entries are always retained.
pub fn prune_channel_keys(
    paths: &PluginPaths,
    channel_id: &str,
    valid_keys: &[String],
) -> Result<(), String> {
    let _guard = lock_cache();
    let mut cache = load_cache(paths)?;
    let Some(record) = cache.channels.get(channel_id).cloned() else {
        return Ok(());
    };
    let valid_refs: HashSet<String> = valid_keys
        .iter()
        .map(|key| super::types::key_ref_for_api_key(key))
        .collect();
    let old_entry_count = record.entries.len();
    let retained: Vec<ChannelKeyQuotaSnapshot> = record
        .entries
        .into_iter()
        .filter(|entry| entry.key_ref == ACCOUNT_KEY_REF || valid_refs.contains(&entry.key_ref))
        .collect();
    if retained.len() == old_entry_count {
        return Ok(());
    }
    if retained.is_empty() {
        cache.channels.remove(channel_id);
    } else if let Some(slot) = cache.channels.get_mut(channel_id) {
        slot.entries = retained;
        slot.updated_at = format_cache_timestamp(Utc::now());
    }
    save_cache(paths, &cache)
}

/// Strict payload used by plugins reporting quota snapshots.
#[derive(Clone, Debug)]
pub struct ValidatedPluginQuotaReport {
    pub key_ref: String,
    pub key_preview: String,
    pub account_scope: bool,
    pub plan: Option<String>,
    pub items: Vec<ChannelQuotaItem>,
    pub ok: bool,
    pub error: Option<String>,
}

fn clean_optional_text(
    value: Option<&Value>,
    field: &str,
    max_chars: usize,
) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or_else(|| format!("payload.{field} must be a string"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!(
            "payload.{field} exceeds {max_chars} characters"
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_item_number(value: Option<&Value>, field: &str) -> Result<Option<f64>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let number = value
        .as_f64()
        .ok_or_else(|| format!("item.{field} must be a number"))?;
    if !number.is_finite() || number.abs() > MAX_FINITE_QUOTA {
        return Err(format!("item.{field} is out of range"));
    }
    Ok(Some(number))
}

fn sanitize_plugin_key_preview(raw: Option<String>) -> Result<String, String> {
    let Some(raw) = raw else {
        return Ok(String::new());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > 64 {
        return Err("payload.keyPreview is too long".to_string());
    }
    if trimmed.contains("...") || trimmed.contains('•') || trimmed.contains('*') {
        Ok(trimmed.to_string())
    } else {
        Ok(api_key_preview(trimmed))
    }
}

pub fn validate_plugin_quota_report(
    payload: &Value,
) -> Result<ValidatedPluginQuotaReport, String> {
    let Some(object) = payload.as_object() else {
        return Err("Quota report payload must be a JSON object".to_string());
    };
    let serialized_len = serde_json::to_string(payload)
        .map_err(|_| "Quota report payload is not serializable".to_string())?
        .len();
    if serialized_len > MAX_PLUGIN_QUOTA_REPORT_BYTES {
        return Err(format!(
            "Quota report payload exceeds {} bytes",
            MAX_PLUGIN_QUOTA_REPORT_BYTES
        ));
    }
    let account_scope = match object.get("accountScope") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("payload.accountScope must be a boolean".to_string()),
    };
    let ok = match object.get("ok") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("payload.ok must be a boolean".to_string()),
    };
    let key_ref = match object.get("keyRef") {
        None | Some(Value::Null) => {
            if account_scope {
                ACCOUNT_KEY_REF.to_string()
            } else {
                ACCOUNT_KEY_REF.to_string()
            }
        }
        Some(value) => {
            let raw = value
                .as_str()
                .ok_or_else(|| "payload.keyRef must be a string".to_string())?
                .trim();
            if raw.is_empty() {
                ACCOUNT_KEY_REF.to_string()
            } else if raw == ACCOUNT_KEY_REF {
                ACCOUNT_KEY_REF.to_string()
            } else if raw.len() == 16 && raw.chars().all(|ch| ch.is_ascii_hexdigit()) {
                raw.to_ascii_lowercase()
            } else {
                return Err(
                    "payload.keyRef must be '__account__' or a 16-character hex digest"
                        .to_string(),
                );
            }
        }
    };
    let key_ref = if account_scope {
        ACCOUNT_KEY_REF.to_string()
    } else {
        key_ref
    };
    let key_preview = sanitize_plugin_key_preview(
        object
            .get("keyPreview")
            .and_then(|value| {
                if value.is_null() {
                    None
                } else {
                    value.as_str().map(str::to_string)
                }
            }),
    )?;
    let plan = clean_optional_text(object.get("plan"), "plan", MAX_REPORT_PLAN_CHARS)?;
    let error_text = clean_optional_text(object.get("error"), "error", MAX_REPORT_ERROR_CHARS)?;

    let items = if ok {
        let raw_items = match object.get("items") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items.clone(),
            Some(_) => return Err("payload.items must be an array".to_string()),
        };
        if raw_items.len() > MAX_PLUGIN_QUOTA_REPORT_ITEMS {
            return Err(format!(
                "payload.items exceeds {} entries",
                MAX_PLUGIN_QUOTA_REPORT_ITEMS
            ));
        }
        let mut validated_items = Vec::with_capacity(raw_items.len());
        for (index, raw_item) in raw_items.iter().enumerate() {
            let item_object = raw_item
                .as_object()
                .ok_or_else(|| format!("payload.items[{index}] must be an object"))?;
            let kind = item_object
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|kind| matches!(*kind, "balance" | "window" | "text"))
                .ok_or_else(|| {
                    format!("payload.items[{index}].kind must be balance, window or text")
                })?;
            let remaining = validate_item_number(item_object.get("remaining"), "remaining")?;
            let used = validate_item_number(item_object.get("used"), "used")?;
            let total = validate_item_number(item_object.get("total"), "total")?;
            let mut percent = validate_item_number(item_object.get("percent"), "percent")?;
            if let Some(value) = percent {
                percent = Some(value.clamp(0.0, 100.0));
            }
            let mut resets_at = clean_optional_text(
                item_object.get("resetsAt"),
                "resetsAt",
                64,
            )?;
            if let Some(text) = &resets_at {
                if DateTime::parse_from_rfc3339(text).is_err() {
                    return Err(format!(
                        "payload.items[{index}].resetsAt must be RFC3339"
                    ));
                }
            }
            let item = ChannelQuotaItem {
                kind: kind.to_string(),
                label: clean_optional_text(item_object.get("label"), "label", 256)?,
                remaining,
                used,
                total,
                unit: clean_optional_text(item_object.get("unit"), "unit", 32)?,
                percent,
                resets_at: resets_at.take(),
                display: clean_optional_text(item_object.get("display"), "display", 512)?,
                is_valid: match item_object.get("isValid") {
                    None | Some(Value::Null) => None,
                    Some(Value::Bool(value)) => Some(*value),
                    Some(_) => return Err(format!("payload.items[{index}].isValid must be boolean")),
                },
                invalid_message: clean_optional_text(
                    item_object.get("invalidMessage"),
                    "invalidMessage",
                    512,
                )?,
                extra: clean_optional_text(item_object.get("extra"), "extra", MAX_REPORT_TEXT_CHARS)?,
            };
            validated_items.push(item);
        }
        validated_items
    } else {
        Vec::new()
    };

    let final_error = if ok {
        None
    } else {
        match error_text {
            Some(text) => Some(text),
            None => Some("Plugin reported a quota failure".to_string()),
        }
    };

    Ok(ValidatedPluginQuotaReport {
        key_ref,
        key_preview,
        account_scope,
        plan: if ok { plan } else { None },
        items,
        ok,
        error: final_error,
    })
}

/// Store a plugin-reported quota snapshot. The source is always forced to
/// `"plugin"` with the reporting plugin id, regardless of payload contents.
pub fn record_plugin_report(
    paths: &PluginPaths,
    plugin_id: &str,
    channel_id: &str,
    payload: &Value,
    now: DateTime<Utc>,
) -> Result<ChannelKeyQuotaSnapshot, String> {
    let report = validate_plugin_quota_report(payload)?;
    let timestamp = format_cache_timestamp(now);
    let snapshot = ChannelKeyQuotaSnapshot {
        key_ref: report.key_ref,
        key_preview: report.key_preview,
        source: "plugin".to_string(),
        source_plugin_id: Some(plugin_id.to_string()),
        plan: report.plan,
        items: report.items,
        ok: report.ok,
        stale: false,
        error: report.error,
        updated_at: if report.ok {
            Some(timestamp.clone())
        } else {
            None
        },
        last_attempt_at: timestamp.clone(),
    };
    let _guard = lock_cache();
    let mut cache = load_cache(paths)?;
    let mut record = cache
        .channels
        .remove(channel_id)
        .unwrap_or_else(|| ChannelQuotaRecord {
            channel_id: channel_id.to_string(),
            ..Default::default()
        });
    record.channel_id = channel_id.to_string();
    if report.account_scope {
        record.account_scope = true;
        record.entries = vec![snapshot.clone()];
    } else {
        if let Some(slot) = record
            .entries
            .iter_mut()
            .find(|entry| entry.key_ref == snapshot.key_ref)
        {
            *slot = snapshot.clone();
        } else {
            record.entries.push(snapshot.clone());
        }
    }
    record.updated_at = timestamp;
    cache.channels.insert(channel_id.to_string(), record);
    save_cache(paths, &cache)?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::channel_usage::types::{key_ref_for_api_key, USAGE_MODE_BUILTIN};
    use tempfile::tempdir;

    fn test_paths() -> (tempfile::TempDir, PluginPaths) {
        let dir = tempdir().expect("tempdir");
        let paths = PluginPaths::new(dir.path().to_path_buf());
        (dir, paths)
    }

    fn success_outcome(key: &str) -> KeyQueryOutcome {
        KeyQueryOutcome {
            key_ref: key_ref_for_api_key(key),
            key_preview: api_key_preview(key),
            source: USAGE_MODE_BUILTIN.to_string(),
            source_plugin_id: None,
            plan: Some("Pro".to_string()),
            items: vec![ChannelQuotaItem::balance(
                Some("Balance".to_string()),
                12.5,
                "USD",
                None,
                None,
            )],
            error: None,
        }
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn success_persists_sanitized_snapshot_without_plaintext_key() {
        let (_dir, paths) = test_paths();
        let key = "sk-super-secret-value-1234";
        let outcome = success_outcome(key);
        let record = record_query_outcomes(
            &paths,
            "ch-1",
            false,
            vec![outcome],
            true,
            now(),
        )
        .expect("record outcomes");
        assert_eq!(record.entries.len(), 1);
        assert!(record.entries[0].ok);
        assert!(!record.entries[0].stale);
        assert_eq!(record.entries[0].updated_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(record.entries[0].key_ref, key_ref_for_api_key(key));
        assert_eq!(record.entries[0].key_preview, "sk-s...1234");

        let file = fs::read_to_string(paths.custom_channel_quotas_path()).expect("cache file");
        assert!(!file.contains(key));
        let listed = list_channel_quotas(&paths).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!serde_json::to_string(&listed).unwrap().contains(key));
    }

    #[test]
    fn transient_failure_keeps_last_good_and_marks_stale() {
        let (_dir, paths) = test_paths();
        let key = "sk-keep-last-good-key";
        record_query_outcomes(
            &paths,
            "ch-1",
            false,
            vec![success_outcome(key)],
            true,
            now(),
        )
        .unwrap();
        let mut failed = success_outcome(key);
        failed.items.clear();
        failed.plan = None;
        failed.error = Some(UsageError::transient("HTTP 429 from https://api.example.com"));
        let later = DateTime::parse_from_rfc3339("2026-01-01T00:10:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let record = record_query_outcomes(
            &paths,
            "ch-1",
            false,
            vec![failed],
            true,
            later,
        )
        .unwrap();
        let entry = &record.entries[0];
        assert!(entry.ok);
        assert!(entry.stale);
        assert_eq!(entry.items.len(), 1);
        assert_eq!(entry.items[0].remaining, Some(12.5));
        assert_eq!(entry.plan.as_deref(), Some("Pro"));
        assert_eq!(entry.updated_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(entry.last_attempt_at, "2026-01-01T00:10:00Z");
        assert!(entry.error.as_deref().unwrap().contains("429"));
    }

    #[test]
    fn transient_failure_without_history_is_not_stale() {
        let (_dir, paths) = test_paths();
        let key = "sk-first-attempt-fails";
        let mut failed = success_outcome(key);
        failed.error = Some(UsageError::transient("Usage request timed out"));
        let record =
            record_query_outcomes(&paths, "ch-1", false, vec![failed], true, now()).unwrap();
        let entry = &record.entries[0];
        assert!(!entry.ok);
        assert!(!entry.stale);
        assert!(entry.items.is_empty());
        assert!(entry.error.is_some());
        assert!(entry.updated_at.is_none());
    }

    #[test]
    fn definitive_failure_clears_previous_success() {
        let (_dir, paths) = test_paths();
        let key = "sk-definitive-failure";
        record_query_outcomes(
            &paths,
            "ch-1",
            false,
            vec![success_outcome(key)],
            true,
            now(),
        )
        .unwrap();
        let mut failed = success_outcome(key);
        failed.error = Some(UsageError::definitive("HTTP 401 from https://api.example.com"));
        let record = record_query_outcomes(
            &paths,
            "ch-1",
            false,
            vec![failed],
            true,
            now(),
        )
        .unwrap();
        let entry = &record.entries[0];
        assert!(!entry.ok);
        assert!(!entry.stale);
        assert!(entry.items.is_empty());
        assert!(entry.plan.is_none());
        assert!(entry.updated_at.is_none());
        assert!(entry.error.as_deref().unwrap().contains("401"));
    }

    #[test]
    fn single_key_refresh_preserves_other_entries() {
        let (_dir, paths) = test_paths();
        let key_a = "sk-key-aaaaaaaaaaaa";
        let key_b = "sk-key-bbbbbbbbbbbb";
        record_query_outcomes(
            &paths,
            "ch-1",
            false,
            vec![success_outcome(key_a), success_outcome(key_b)],
            true,
            now(),
        )
        .unwrap();
        let mut outcome_b = success_outcome(key_b);
        outcome_b.items[0].remaining = Some(99.0);
        let record =
            record_query_outcomes(&paths, "ch-1", false, vec![outcome_b], false, now()).unwrap();
        assert_eq!(record.entries.len(), 2);
        assert_eq!(record.entries[0].key_ref, key_ref_for_api_key(key_a));
        assert_eq!(record.entries[1].items[0].remaining, Some(99.0));
    }

    #[test]
    fn prune_and_clear_remove_stale_entries() {
        let (_dir, paths) = test_paths();
        let key_a = "sk-key-aaaaaaaaaaaa";
        let key_b = "sk-key-bbbbbbbbbbbb";
        record_query_outcomes(
            &paths,
            "ch-1",
            false,
            vec![success_outcome(key_a), success_outcome(key_b)],
            true,
            now(),
        )
        .unwrap();
        prune_channel_keys(&paths, "ch-1", &[key_b.to_string()]).unwrap();
        let record = get_channel_quota_record(&paths, "ch-1")
            .unwrap()
            .expect("record");
        assert_eq!(record.entries.len(), 1);
        assert_eq!(record.entries[0].key_ref, key_ref_for_api_key(key_b));

        clear_channel(&paths, "ch-1").unwrap();
        assert!(get_channel_quota_record(&paths, "ch-1").unwrap().is_none());
    }

    #[test]
    fn plugin_report_forces_plugin_source_and_rejects_bad_payloads() {
        let (_dir, paths) = test_paths();
        let payload = serde_json::json!({
            "accountScope": false,
            "keyRef": key_ref_for_api_key("sk-plugin-browser-key"),
            "keyPreview": "sk-p...-key",
            "plan": "Relay Plan",
            "items": [{
                "kind": "balance",
                "label": "Balance",
                "remaining": 3.5,
                "unit": "USD",
                "display": "$3.50"
            }],
            "source": "builtin",
            "sourcePluginId": "evil"
        });
        let snapshot = record_plugin_report(&paths, "plugin.example.quota", "ch-1", &payload, now())
            .expect("record plugin report");
        assert_eq!(snapshot.source, "plugin");
        assert_eq!(snapshot.source_plugin_id.as_deref(), Some("plugin.example.quota"));
        assert!(snapshot.ok);
        assert_eq!(snapshot.items.len(), 1);

        let record = get_channel_quota_record(&paths, "ch-1").unwrap().unwrap();
        assert_eq!(record.entries[0].source, "plugin");
        assert_eq!(record.entries[0].source_plugin_id.as_deref(), Some("plugin.example.quota"));
        assert!(record.entries[0].updated_at.is_some());

        assert!(validate_plugin_quota_report(&serde_json::json!("not object")).is_err());
        assert!(validate_plugin_quota_report(&serde_json::json!({
            "items": [{"kind": "script", "display": "x"}]
        }))
        .is_err());
        assert!(validate_plugin_quota_report(&serde_json::json!({
            "keyRef": "not-a-ref"
        }))
        .is_err());
        assert!(validate_plugin_quota_report(&serde_json::json!({
            "items": [{"kind": "balance", "remaining": "NaN"}]
        }))
        .is_err());
        assert!(validate_plugin_quota_report(&serde_json::json!({
            "items": [{"kind": "text", "resetsAt": "not-a-date"}]
        }))
        .is_err());
    }

    #[test]
    fn plugin_report_masks_raw_key_preview_and_defaults_account_ref() {
        let (_dir, paths) = test_paths();
        let payload = serde_json::json!({
            "keyPreview": "sk-plugin-secret-raw-key-9999",
            "items": [{"kind": "balance", "remaining": 1.0}]
        });
        let snapshot = record_plugin_report(&paths, "p1", "ch-1", &payload, now()).unwrap();
        assert_eq!(snapshot.key_ref, ACCOUNT_KEY_REF);
        assert_eq!(snapshot.key_preview, "sk-p...9999");
        assert!(!snapshot.key_preview.contains("secret-raw"));
    }

    #[test]
    fn cache_file_lives_under_plugins_directory() {
        let (_dir, paths) = test_paths();
        let path = paths.custom_channel_quotas_path();
        assert!(path.ends_with("plugins/custom-channel-quotas.json") || path.ends_with("plugins\\custom-channel-quotas.json"));
    }
}
