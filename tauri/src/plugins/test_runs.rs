//! Daily JSONL traces for plugin-channel and custom-channel connectivity tests.
//!
//! These logs exist for post-mortem diagnosis: they record the exact request
//! shape, the upstream response body and the derived result. They are kept out
//! of SQLite on purpose so backups and restores never carry test bodies.
//!
//! Every written value is redacted and size-limited:
//! - credential-shaped header names are replaced with `***` before writing;
//! - URL userinfo and query parameters such as `key` / `token` are masked;
//! - bodies and error strings pass through the shared `redact_secrets` rules
//!   and are truncated to [`BODY_LIMIT`] characters.
//!
//! Files are named `YYYY-MM-DD.jsonl` using the local date and are pruned to
//! the newest [`RETENTION_DAYS`] calendar days.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Duration, Local};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::OnceLock;
use crate::host::State;

use crate::plugins::bun_host::redact_secrets;
use crate::plugins::paths::PluginPaths;
use crate::plugins::PluginManagerState;

/// How many calendar days of test traces are kept, including today.
pub const RETENTION_DAYS: i64 = 7;

/// Maximum characters kept for one request/response body.
pub const BODY_LIMIT: usize = 32 * 1024;

/// Maximum characters kept for one header value.
const HEADER_VALUE_LIMIT: usize = 2 * 1024;

/// Maximum number of records one query returns.
const DEFAULT_QUERY_LIMIT: usize = 100;
const MAX_QUERY_LIMIT: usize = 1_000;

static TEST_RUN_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TEST_RUN_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One captured HTTP request. `headers` and `body` are already redacted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestRunRequest {
    pub method: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// One captured HTTP response. `headers` and `body` are already redacted.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TestRunResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// One persisted test trace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestRunRecord {
    pub id: String,
    pub at: String,
    /// `plugin-provider` or `custom-channel`.
    pub kind: String,
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_spec: Option<String>,
    pub model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_model_id: Option<String>,
    /// The plugin account key selected for the probe, never a credential.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    /// Masked hint for the custom-channel key used by the probe.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub request: TestRunRequest,
    pub response: TestRunResponse,
}

impl TestRunRecord {
    /// Build a record with a stable local timestamp and process-wide sequence.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: impl Into<String>,
        target_id: impl Into<String>,
        model_id: impl Into<String>,
        request: TestRunRequest,
        response: TestRunResponse,
    ) -> Self {
        let now = Local::now();
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        let sequence = TEST_RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        Self {
            id: format!("{millis}-{sequence}"),
            at: now.to_rfc3339(),
            kind: kind.into(),
            target_id: target_id.into(),
            target_name: None,
            plugin_spec: None,
            model_id: model_id.into(),
            upstream_model_id: None,
            account_key: None,
            key_hint: None,
            success: false,
            status_code: None,
            latency_ms: None,
            error: None,
            request,
            response,
        }
    }

    /// Redact and truncate every free-form field before serialization.
    fn sanitized(mut self) -> Self {
        self.target_name = self
            .target_name
            .map(|value| sanitize_text(&value, HEADER_VALUE_LIMIT));
        self.plugin_spec = self
            .plugin_spec
            .map(|value| sanitize_text(&value, HEADER_VALUE_LIMIT));
        self.account_key = self
            .account_key
            .map(|value| sanitize_text(&value, HEADER_VALUE_LIMIT));
        self.key_hint = self
            .key_hint
            .map(|value| sanitize_text(&value, HEADER_VALUE_LIMIT));
        self.error = self.error.map(|value| sanitize_text(&value, BODY_LIMIT));

        self.request.url = sanitize_url(&self.request.url);
        self.request.headers = self.request.headers.map(|value| sanitize_headers(&value));
        self.request.body = self
            .request
            .body
            .map(|value| sanitize_text(&value, BODY_LIMIT));

        self.response.headers = self.response.headers.map(|value| sanitize_headers(&value));
        self.response.body = self
            .response
            .body
            .map(|value| sanitize_text(&value, BODY_LIMIT));
        self
    }
}

/// Filter accepted by the read API and the `aitoolbox plugin test-runs` command.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListTestRunsFilter {
    #[serde(default)]
    pub kind: Option<String>,
    /// Matches the target id or display name, case-insensitively.
    #[serde(default)]
    pub target: Option<String>,
    /// Matches the public or upstream model id, case-insensitively.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub success: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Append one trace to today's file and prune expired files.
///
/// Logging must never fail a connectivity test; callers use this best-effort
/// wrapper and only a filesystem failure is written to the application log.
pub fn append_test_run(paths: &PluginPaths, record: TestRunRecord) {
    if let Err(error) = append_test_run_inner(paths, record) {
        log::warn!("Failed to write the plugin test-run log: {error}");
    }
}

fn append_test_run_inner(paths: &PluginPaths, record: TestRunRecord) -> Result<(), String> {
    let dir = paths.test_runs_dir();
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create {}: {error}", dir.display()))?;

    let _guard = TEST_RUN_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    prune_old_files(&dir);

    let path = dir.join(format!("{}.jsonl", Local::now().format("%Y-%m-%d")));
    let line = serde_json::to_string(&record.sanitized())
        .map_err(|error| format!("Failed to encode a test-run record: {error}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("Failed to open {}: {error}", path.display()))?;
    file.write_all(line.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .map_err(|error| format!("Failed to append to {}: {error}", path.display()))
}

/// Read traces newest-first, applying the optional filters.
pub fn list_test_runs(
    paths: &PluginPaths,
    filter: ListTestRunsFilter,
) -> Result<Vec<TestRunRecord>, String> {
    let dir = paths.test_runs_dir();
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    prune_old_files(&dir);

    let limit = filter
        .limit
        .unwrap_or(DEFAULT_QUERY_LIMIT)
        .clamp(1, MAX_QUERY_LIMIT);
    let kind = filter
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let target = filter
        .target
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let model = filter
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);

    let mut files = jsonl_files(&dir);
    files.sort_by(|left, right| right.cmp(left));

    let mut runs = Vec::new();
    for path in files {
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(error) => {
                log::warn!("Failed to read test-run log {}: {error}", path.display());
                continue;
            }
        };
        let lines = BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .collect::<Vec<_>>();
        for line in lines.iter().rev() {
            if line.trim().is_empty() {
                continue;
            }
            let Ok(record) = serde_json::from_str::<TestRunRecord>(line.as_str()) else {
                continue;
            };
            if record_matches(
                &record,
                kind.as_deref(),
                target.as_deref(),
                model.as_deref(),
                filter.success,
            ) {
                runs.push(record);
                if runs.len() >= limit {
                    return Ok(runs);
                }
            }
        }
    }
    Ok(runs)
}

fn record_matches(
    record: &TestRunRecord,
    kind: Option<&str>,
    target: Option<&str>,
    model: Option<&str>,
    success: Option<bool>,
) -> bool {
    if let Some(kind) = kind {
        if !record.kind.eq_ignore_ascii_case(kind) {
            return false;
        }
    }
    if let Some(target) = target {
        let name = record.target_name.as_deref().unwrap_or_default();
        if !record.target_id.to_lowercase().contains(target)
            && !name.to_lowercase().contains(target)
        {
            return false;
        }
    }
    if let Some(model) = model {
        let upstream = record.upstream_model_id.as_deref().unwrap_or_default();
        if !record.model_id.to_lowercase().contains(model)
            && !upstream.to_lowercase().contains(model)
        {
            return false;
        }
    }
    if let Some(success) = success {
        if record.success != success {
            return false;
        }
    }
    true
}

/// Delete daily files older than the retention window.
///
/// Runs on append and read; a failure to delete an old file is only logged and
/// never blocks the caller.
fn prune_old_files(dir: &Path) {
    let cutoff = Local::now().date_naive() - Duration::days(RETENTION_DAYS - 1);
    for path in jsonl_files(dir) {
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(date) = chrono::NaiveDate::parse_from_str(stem, "%Y-%m-%d") else {
            continue;
        };
        if date < cutoff {
            if let Err(error) = fs::remove_file(&path) {
                log::warn!(
                    "Failed to remove expired test-run log {}: {error}",
                    path.display()
                );
            }
        }
    }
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

/// Mask credential-shaped header values.
fn sanitize_headers(headers: &Value) -> Value {
    let Some(object) = headers.as_object() else {
        return Value::String(sanitize_text(&headers.to_string(), HEADER_VALUE_LIMIT));
    };
    let mut sanitized = Map::new();
    for (name, value) in object {
        let text = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let text = if is_secret_header(name) {
            "***".to_string()
        } else {
            sanitize_text(&text, HEADER_VALUE_LIMIT)
        };
        sanitized.insert(name.clone(), Value::String(text));
    }
    Value::Object(sanitized)
}

/// Credential-shaped header or query names.
///
/// Matching is suffix-based like the control-plane redactor
/// (`control_api::redact::is_secret_header_name`), so vendor-specific
/// spellings such as `subscription-key`, `x-custom-secret`, `client_secret`
/// or `x-foo-token` never reach the JSONL in clear text.
fn is_secret_name(name: &str) -> bool {
    let normalized = name
        .chars()
        .filter(|ch| !matches!(ch, '_' | '-' | ' ' | '.'))
        .collect::<String>()
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    matches!(
        normalized.as_str(),
        "authorization" | "proxyauthorization" | "cookie" | "setcookie" | "auth"
    ) || (normalized.ends_with("key") && normalized != "idempotencykey")
        || normalized.ends_with("token")
        || normalized.ends_with("secret")
        || normalized.ends_with("password")
        || normalized.ends_with("signature")
}

fn is_secret_header(name: &str) -> bool {
    is_secret_name(name)
}

/// Mask sensitive URL query parameters and redact credential-looking text.
fn sanitize_url(url: &str) -> String {
    let (base, fragment) = match url.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (url, None),
    };
    let sanitized = match base.split_once('?') {
        Some((path, query)) => {
            let pairs = query
                .split('&')
                .map(|pair| {
                    let (key, _) = pair.split_once('=').unwrap_or((pair, ""));
                    if is_secret_query_key(key) {
                        format!("{key}=***")
                    } else {
                        pair.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("&");
            format!("{path}?{pairs}")
        }
        None => base.to_string(),
    };
    let sanitized = match fragment {
        Some(fragment) => format!("{sanitized}#{fragment}"),
        None => sanitized,
    };
    sanitize_text(&sanitized, HEADER_VALUE_LIMIT)
}

fn is_secret_query_key(key: &str) -> bool {
    is_secret_name(key)
}

/// Query-string credentials can leak into error strings that embed a URL;
/// mask them textually as well as in the structured URL field.
///
/// The key name matches by suffix (`*key` / `*token` / `*secret` /
/// `*password` / `*signature`, plus `auth`) so vendor spellings such as
/// `subscription-key`, `x-custom-secret` or `client_secret` are covered.
/// Over-masking an ordinary name like `monkey` is acceptable: this log is
/// diagnostic data, and leaking a credential is worse than losing a value.
fn secret_query_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r"(?i)([?&](?:[A-Za-z0-9_.-]*(?:key|token|secret|password|signature)|auth)=)[^&\s]+",
        )
        .expect("test-run query redaction regex")
    })
}

/// URL userinfo (`scheme://user:pass@host`) is a credential too, and
/// [`redact_secrets`] only knows key/value shapes. Mirrors the control-plane
/// redactor: userinfo stops at the first `/`, `?` or `#` so a query value that
/// merely contains `@` stays readable.
fn url_userinfo_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)([^/@?#\s]+)@")
            .expect("test-run userinfo redaction regex")
    })
}

/// Redact credential shapes first, then truncate on a character boundary.
fn sanitize_text(text: &str, limit: usize) -> String {
    let redacted = url_userinfo_pattern().replace_all(text, "$1***@");
    let redacted = secret_query_pattern()
        .replace_all(&redacted, "$1***")
        .into_owned();
    let redacted = redact_secrets(&redacted);
    if redacted.chars().count() <= limit {
        return redacted;
    }
    let mut truncated = redacted.chars().take(limit).collect::<String>();
    truncated.push_str("\n…[truncated]");
    truncated
}

/// `GET /v1/plugins/test-runs` and the desktop equivalent.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_test_runs(
    manager: State<'_, PluginManagerState>,
    filter: Option<ListTestRunsFilter>,
) -> Result<Vec<TestRunRecord>, String> {
    list_test_runs(manager.paths(), filter.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> TestRunRecord {
        let mut record = TestRunRecord::new(
            "custom-channel",
            "custom-demo",
            "demo-model",
            TestRunRequest {
                method: "POST".to_string(),
                url: "https://generativelanguage.googleapis.com/v1beta/models/demo:generateContent?key=AIza-secret".to_string(),
                headers: Some(serde_json::json!({
                    "authorization": "Bearer super-secret",
                    "content-type": "application/json",
                })),
                body: Some(r#"{"prompt":"use sk-1234567890abcdef"}"#.to_string()),
            },
            TestRunResponse {
                status_code: Some(200),
                headers: Some(serde_json::json!({"content-type": "application/json"})),
                body: Some(r#"{"ok":true,"key":"sk-1234567890abcdef"}"#.to_string()),
            },
        );
        record.success = true;
        record.target_name = Some("Demo".to_string());
        record.latency_ms = Some(42);
        record
    }

    #[test]
    fn records_redact_credentials_and_mask_url_keys() {
        let sanitized = sample_record().sanitized();
        let line = serde_json::to_string(&sanitized).expect("json");
        assert!(!line.contains("AIza-secret"));
        assert!(!line.contains("super-secret"));
        assert!(!line.contains("sk-1234567890abcdef"));
        assert!(sanitized.request.url.contains("key=***"));
        let headers = sanitized.request.headers.unwrap();
        assert_eq!(headers["authorization"], "***");
        let error = sanitize_text("failed at https://example.test?key=AIza-secret&x=1", 200);
        assert!(!error.contains("AIza-secret"));
        assert!(error.contains("key=***"));
    }

    #[test]
    fn records_mask_vendor_specific_headers_and_url_userinfo() {
        let mut record = sample_record();
        record.request.url =
            "https://dav-user:dav-pass@example.test/v1/chat?client_secret=dav-secret&x=1"
                .to_string();
        record.request.headers = Some(serde_json::json!({
            "subscription-key": "azure-secret-value",
            "x-custom-secret": "custom-secret-value",
            "client-secret": "client-secret-value",
            "x-foo-token": "foo-token-value",
            "idempotency-key": "keep-me",
        }));

        let sanitized = record.sanitized();
        let line = serde_json::to_string(&sanitized).expect("json");
        for secret in [
            "dav-user",
            "dav-pass",
            "dav-secret",
            "azure-secret-value",
            "custom-secret-value",
            "client-secret-value",
            "foo-token-value",
        ] {
            assert!(!line.contains(secret), "{secret} leaked in {line}");
        }
        assert!(sanitized.request.url.contains("https://***@example.test"));
        assert!(sanitized.request.url.contains("client_secret=***"));
        let headers = sanitized.request.headers.expect("headers");
        assert_eq!(headers["subscription-key"], "***");
        assert_eq!(headers["x-custom-secret"], "***");
        assert_eq!(headers["client-secret"], "***");
        assert_eq!(headers["x-foo-token"], "***");
        assert_eq!(headers["idempotency-key"], "keep-me");
    }

    #[test]
    fn embedded_url_query_credentials_are_masked() {
        let sanitized = sanitize_text(
            "request failed: https://example.test?subscription-key=abc&x-custom-secret=def&auth=ghi",
            512,
        );
        for secret in ["abc", "def", "ghi"] {
            assert!(!sanitized.contains(secret), "{secret} leaked in {sanitized}");
        }
        assert!(sanitized.contains("***"), "{sanitized}");
        assert!(sanitized.contains("subscription-key=***"), "{sanitized}");
        assert!(sanitized.contains("x-custom-secret=***"), "{sanitized}");
        // `redact_secrets` may consume the rest of the query after a
        // `secret=` pair, so prove the `auth` suffix on its own.
        let auth_only = sanitize_text("https://example.test?auth=ghi", 512);
        assert!(auth_only.contains("auth=***"), "{auth_only}");
        assert!(!auth_only.contains("ghi"), "{auth_only}");
    }

    #[test]
    fn long_bodies_are_truncated_at_the_limit() {
        let long = "a".repeat(BODY_LIMIT + 64);
        let sanitized = sanitize_text(&long, BODY_LIMIT);
        assert!(sanitized.ends_with("…[truncated]"));
        assert_eq!(
            sanitized.chars().count(),
            BODY_LIMIT + "\n…[truncated]".chars().count()
        );
    }

    #[test]
    fn list_returns_newest_first_and_filters() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = PluginPaths::new(temp.path());
        let first = sample_record();
        let mut second = sample_record();
        second.model_id = "other-model".to_string();
        second.success = false;
        append_test_run_inner(&paths, first).expect("first");
        append_test_run_inner(&paths, second).expect("second");

        let all = list_test_runs(&paths, ListTestRunsFilter::default()).expect("list");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].model_id, "other-model");

        let failed = list_test_runs(
            &paths,
            ListTestRunsFilter {
                success: Some(false),
                ..Default::default()
            },
        )
        .expect("list");
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].model_id, "other-model");
    }

    #[test]
    fn expired_files_are_pruned() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = PluginPaths::new(temp.path());
        let dir = paths.test_runs_dir();
        fs::create_dir_all(&dir).expect("dir");
        let old = Local::now().date_naive() - Duration::days(RETENTION_DAYS);
        let old_path = dir.join(format!("{old}.jsonl"));
        fs::write(&old_path, "{}\n").expect("old file");
        prune_old_files(&dir);
        assert!(!old_path.exists());
    }
}
