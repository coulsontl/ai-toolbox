//! Query Antigravity quota for any stored account through the official `agy`
//! binary running in an isolated temporary home.
//!
//! Zero impersonation: this module never calls Google, never holds an OAuth
//! client id/secret and never forges a client identity. It copies the target
//! account's credential into a private `0700` temp home, lets the official CLI
//! use it (`AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`), and parses the CLI's own
//! `usage` output. If `agy` renews the token while doing so, the renewed
//! snapshot is returned to the caller.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{Mutex, Semaphore};

use super::cli_locator;
use super::identity;

const OUTPUT_LIMIT: u64 = 256 * 1024;
const VERSION_TIMEOUT: Duration = Duration::from_secs(4);
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);
const QUOTA_CACHE_TTL: Duration = Duration::from_secs(20);
pub const MINIMUM_MODERN_VERSION: (u32, u32, u32) = (1, 5, 22);
const REGION_REJECTION: &str = "your current account is not eligible for antigravity, because it is not currently available in your location";
const ANTIGRAVITY_CLI_DIR: [&str; 2] = [".gemini", "antigravity-cli"];

static CLI_SLOTS: Semaphore = Semaphore::const_new(3);
static OAUTH_SECRET_PATTERN: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"ya29\.[A-Za-z0-9._-]+|1//[A-Za-z0-9._/-]+|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+",
    )
    .expect("valid OAuth diagnostic redaction pattern")
});

type CachedQuota = (Instant, Result<QuotaFetchResult, String>);
static QUOTA_CACHE: LazyLock<Mutex<HashMap<String, CachedQuota>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, PartialEq, Eq)]
struct VersionCacheEntry {
    modified: Option<SystemTime>,
    len: u64,
    version: Option<(String, (u32, u32, u32))>,
}

static VERSION_CACHE: LazyLock<std::sync::Mutex<HashMap<PathBuf, VersionCacheEntry>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// One quota window exposed to the account card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityQuotaBucket {
    pub id: String,
    pub label: String,
    pub family: String,
    /// `"5h"`, `"weekly"` or `"other"`.
    pub window: String,
    pub remaining_percent: i32,
    pub reset_at: Option<String>,
}

/// Result of one isolated `agy` quota query.
#[derive(Debug, Clone)]
pub struct QuotaFetchResult {
    pub buckets: Vec<AntigravityQuotaBucket>,
    pub limit_5h_text: Option<String>,
    pub limit_5h_reset_at: Option<i64>,
    pub limit_weekly_text: Option<String>,
    pub limit_weekly_reset_at: Option<i64>,
    pub limit_short_label: Option<String>,
    pub last_limits_fetched_at: String,
    /// Present when the official CLI refreshed the credential while querying.
    pub renewed_snapshot: Option<String>,
    /// Email observed in the isolated `cli.log` or renewed credential, if any.
    pub discovered_email: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuotaErrorKind {
    CliRequired,
    InvalidGrant,
    VerificationRequired,
    SubscriptionRequired,
    RegionIneligible,
    AuthRequired,
    IdentityMismatch,
    Io,
    Timeout,
    UnsupportedResponse,
    Failed,
}

impl QuotaErrorKind {
    fn code(self) -> &'static str {
        match self {
            Self::CliRequired => "ANTIGRAVITY_QUOTA_CLI_REQUIRED",
            Self::InvalidGrant => "invalid_grant",
            Self::VerificationRequired => "VALIDATION_REQUIRED",
            Self::SubscriptionRequired => "SUBSCRIPTION_REQUIRED",
            Self::RegionIneligible => "ANTIGRAVITY_QUOTA_CLI_REGION_INELIGIBLE",
            Self::AuthRequired => "ANTIGRAVITY_QUOTA_AUTH_REQUIRED",
            Self::IdentityMismatch => "ANTIGRAVITY_QUOTA_CLI_IDENTITY_MISMATCH",
            Self::Io => "ANTIGRAVITY_QUOTA_CLI_IO",
            Self::Timeout => "ANTIGRAVITY_QUOTA_CLI_TIMEOUT",
            Self::UnsupportedResponse => "ANTIGRAVITY_QUOTA_CLI_INVALID_RESPONSE",
            Self::Failed => "ANTIGRAVITY_QUOTA_CLI_FAILED",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::CliRequired => {
                "Antigravity CLI (agy) was not found. Install it to query quota"
            }
            Self::InvalidGrant => {
                "The saved Antigravity sign-in is no longer valid. Sign in again"
            }
            Self::VerificationRequired => {
                "Antigravity requires account verification before quota can be read"
            }
            Self::SubscriptionRequired => "This account needs an Antigravity subscription",
            Self::RegionIneligible => {
                "Antigravity is not available for this account's region"
            }
            Self::AuthRequired => "Sign in with Antigravity before checking quota",
            Self::IdentityMismatch => {
                "The Antigravity CLI queried a different account than requested; the quota was discarded"
            }
            Self::Io => "Failed to run the Antigravity CLI to query quota",
            Self::Timeout => "Antigravity quota query timed out",
            Self::UnsupportedResponse => {
                "The Antigravity CLI returned an unrecognized quota response"
            }
            Self::Failed => "Antigravity quota query failed",
        }
    }

    fn error(self, detail: Option<&str>) -> String {
        match detail.map(str::trim).filter(|detail| !detail.is_empty()) {
            Some(detail) => format!("{}: {detail} ({})", self.message(), self.code()),
            None => format!("{} ({})", self.message(), self.code()),
        }
    }
}

#[derive(Debug, Deserialize)]
struct CliOutput<T> {
    status: Option<String>,
    command: Option<CliCommand<T>>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CliCommand<T> {
    #[serde(default)]
    name: String,
    data: T,
}

#[derive(Debug, Deserialize)]
struct UsageData {
    #[serde(default)]
    groups: Vec<UsageGroup>,
}

#[derive(Debug, Deserialize)]
struct UsageGroup {
    #[serde(default)]
    buckets: Vec<UsageBucket>,
}

#[derive(Debug, Deserialize)]
struct UsageBucket {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    remaining_fraction: Option<f64>,
    #[serde(default)]
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

#[derive(Debug)]
enum ExecError {
    Io(String),
    Timeout,
}

/// Fetch quota for one account, reusing a 20-second in-memory cache unless
/// `force` is set.
pub async fn fetch_quota(
    account_key: &str,
    snapshot: &str,
    email: Option<&str>,
    proxy_url: Option<&str>,
    force: bool,
) -> Result<QuotaFetchResult, String> {
    // Bind the cache to the credential, not just the row id: the virtual
    // `__local__` row changes identity whenever the live login changes.
    let cache_key = quota_cache_key(account_key, snapshot);
    if !force {
        let cache = QUOTA_CACHE.lock().await;
        if let Some((at, result)) = cache.get(&cache_key) {
            if at.elapsed() < QUOTA_CACHE_TTL {
                return result.clone();
            }
        }
    }
    let result = fetch_quota_uncached(snapshot, email, proxy_url).await;
    let mut cache = QUOTA_CACHE.lock().await;
    cache.retain(|_, (at, _)| at.elapsed() < QUOTA_CACHE_TTL);
    cache.insert(cache_key, (Instant::now(), result.clone()));
    result
}

fn quota_cache_key(account_key: &str, snapshot: &str) -> String {
    let fingerprint = serde_json::from_str::<Value>(snapshot).ok().and_then(|value| {
        identity::refresh_token(&value)
            .or_else(|| identity::access_token(&value))
            .map(str::to_string)
    });
    match fingerprint {
        Some(fingerprint) => format!("{account_key}\u{1f}{fingerprint}"),
        None => format!("{account_key}\u{1f}{snapshot}"),
    }
}

async fn fetch_quota_uncached(
    snapshot: &str,
    email: Option<&str>,
    proxy_url: Option<&str>,
) -> Result<QuotaFetchResult, String> {
    let _permit = CLI_SLOTS
        .acquire()
        .await
        .map_err(|_| QuotaErrorKind::Io.error(None))?;
    let bin = cli_locator::find_agy_bin().ok_or_else(|| QuotaErrorKind::CliRequired.error(None))?;
    let temp_home = create_temp_home().map_err(|error| QuotaErrorKind::Io.error(Some(&error)))?;
    let home = temp_home.path();

    let snapshot_value: Value = serde_json::from_str(snapshot).map_err(|error| {
        format!(
            "The saved Antigravity sign-in is not valid JSON: {error} ({})",
            QuotaErrorKind::UnsupportedResponse.code()
        )
    })?;
    if !snapshot_value.is_object() {
        return Err(format!(
            "The saved Antigravity sign-in is not a JSON object ({})",
            QuotaErrorKind::UnsupportedResponse.code()
        ));
    }

    let version = probe_cli_version(&bin, home, proxy_url).await;
    let modern = version
        .as_ref()
        .is_some_and(|(_, version)| version >= &MINIMUM_MODERN_VERSION);

    write_account_profile(home, &snapshot_value, email)?;

    let mut command = build_isolated_command(&bin, home, proxy_url);
    if modern {
        command.args(["usage", "--json"]);
    } else {
        command.args(["--print", "/usage", "--output-format", "json"]);
    }
    let (status, stdout, stderr) = match run_command(command, USAGE_TIMEOUT).await {
        Ok(output) => output,
        Err(ExecError::Timeout) => return Err(QuotaErrorKind::Timeout.error(None)),
        Err(ExecError::Io(error)) => return Err(QuotaErrorKind::Io.error(Some(&error))),
    };

    let buckets = normalize_usage(&stdout, &stderr, status.success()).map_err(|kind| {
        let detail = redact_detail(&failure_detail(&stdout, &stderr), snapshot, proxy_url);
        kind.error(detail.as_deref())
    })?;

    let cli_dir = cli_dir(home);
    let log_email = verify_profile(&cli_dir, email)?;
    let renewed_snapshot = read_renewed_snapshot(&cli_dir.join("antigravity-oauth-token"), snapshot);
    let discovered_email = renewed_snapshot
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|value| identity::live_email(&value))
        .or(log_email);

    let (limit_5h_text, limit_5h_reset_at, limit_weekly_text, limit_weekly_reset_at) =
        build_quota_texts(&buckets);
    let limit_short_label =
        compose_short_label(limit_5h_text.as_deref(), limit_weekly_text.as_deref());

    Ok(QuotaFetchResult {
        buckets,
        limit_5h_text,
        limit_5h_reset_at,
        limit_weekly_text,
        limit_weekly_reset_at,
        limit_short_label,
        last_limits_fetched_at: chrono::Local::now().to_rfc3339(),
        renewed_snapshot,
        discovered_email,
    })
}

fn create_temp_home() -> Result<tempfile::TempDir, String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("aitoolbox-agy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder
        .tempdir()
        .map_err(|error| format!("Failed to create an Antigravity quota sandbox: {error}"))
}

fn cli_dir(home: &Path) -> PathBuf {
    ANTIGRAVITY_CLI_DIR
        .iter()
        .fold(home.to_path_buf(), |path, segment| path.join(segment))
}

fn build_isolated_command(
    bin: &Path,
    home: &Path,
    proxy_url: Option<&str>,
) -> tokio::process::Command {
    let mut command = cli_locator::build_background_agy_command(bin, proxy_url);
    command
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("TMPDIR", home)
        .env("TMP", home)
        .env("TEMP", home)
        .env("GEMINI_HOME", home.join(".gemini"))
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("AGY_CLI_NONINTERACTIVE_HEADLESS", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

fn write_account_profile(home: &Path, snapshot: &Value, email: Option<&str>) -> Result<(), String> {
    let profile = cli_dir(home);
    std::fs::create_dir_all(&profile).map_err(|error| {
        format!(
            "Failed to create the Antigravity quota profile '{}': {error}",
            profile.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700));
    }
    let mut payload = snapshot.clone();
    if let Some(object) = payload.as_object_mut() {
        let has_email = object
            .get("id_token_email")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty());
        if !has_email {
            if let Some(email) = email.map(str::trim).filter(|email| !email.is_empty()) {
                object.insert(
                    "id_token_email".to_string(),
                    Value::String(email.to_string()),
                );
            }
        }
    }
    let contents = payload.to_string();
    let mut temporary =
        tempfile::NamedTempFile::new_in(&profile).map_err(|error| {
            format!("Failed to create an Antigravity quota token file: {error}")
        })?;
    use std::io::Write as _;
    temporary.write_all(contents.as_bytes()).map_err(|error| {
        format!("Failed to write the Antigravity quota token file: {error}")
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    temporary
        .persist(profile.join("antigravity-oauth-token"))
        .map_err(|error| {
            format!(
                "Failed to install the Antigravity quota token file: {}",
                error.error
            )
        })?;
    Ok(())
}

async fn probe_cli_version(
    bin: &Path,
    home: &Path,
    proxy_url: Option<&str>,
) -> Option<(String, (u32, u32, u32))> {
    let fingerprint = std::fs::metadata(bin)
        .ok()
        .map(|metadata| (metadata.modified().ok(), metadata.len()));
    if let Some((modified, len)) = fingerprint {
        let cache = VERSION_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = cache.get(bin) {
            if entry.modified == modified && entry.len == len {
                return entry.version.clone();
            }
        }
    }

    let mut command = build_isolated_command(bin, home, proxy_url);
    command.arg("--version");
    let version = match run_command(command, VERSION_TIMEOUT).await {
        Ok((status, stdout, _)) if status.success() => parse_cli_version(&stdout),
        _ => None,
    };

    if let Some((modified, len)) = fingerprint {
        let mut cache = VERSION_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.insert(
            bin.to_path_buf(),
            VersionCacheEntry {
                modified,
                len,
                version: version.clone(),
            },
        );
    }
    version
}

/// Parse the first non-empty `agy --version` line into a semantic version.
pub fn parse_cli_version(bytes: &[u8]) -> Option<(String, (u32, u32, u32))> {
    let raw = std::str::from_utf8(bytes).ok()?;
    let trimmed = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .trim_start_matches("agy ")
        .trim_start_matches('v')
        .trim();
    let core = trimmed.split(['-', '+', ' ']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((format!("{major}.{minor}.{patch}"), (major, minor, patch)))
}

async fn run_command(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), ExecError> {
    let mut child = command
        .spawn()
        .map_err(|error| ExecError::Io(error.to_string()))?;
    let stdout = child.stdout.take().ok_or_else(|| {
        ExecError::Io("failed to capture Antigravity CLI stdout".to_string())
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        ExecError::Io("failed to capture Antigravity CLI stderr".to_string())
    })?;
    let outcome = tokio::time::timeout(timeout, async {
        tokio::try_join!(child.wait(), read_output(stdout), read_output(stderr))
    })
    .await;
    match outcome {
        Ok(Ok((status, stdout, stderr))) => Ok((status, stdout, stderr)),
        Ok(Err(error)) => Err(ExecError::Io(error.to_string())),
        Err(_) => Err(ExecError::Timeout),
    }
}

async fn read_output(pipe: impl AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.take(OUTPUT_LIMIT + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > OUTPUT_LIMIT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Antigravity CLI output is too large",
        ));
    }
    Ok(bytes)
}

fn command_data<T: DeserializeOwned>(
    bytes: &[u8],
    success: bool,
    expected: &str,
) -> Result<T, QuotaErrorKind> {
    let payload = serde_json::from_slice::<CliOutput<T>>(bytes).ok();
    match payload {
        Some(payload) if success && payload.status.as_deref() == Some("SUCCESS") => payload
            .command
            .filter(|command| command.name.trim_start_matches('/') == expected)
            .map(|command| command.data)
            .ok_or(QuotaErrorKind::UnsupportedResponse),
        _ => Err(QuotaErrorKind::UnsupportedResponse),
    }
}

fn normalize_usage(
    stdout: &[u8],
    stderr: &[u8],
    success: bool,
) -> Result<Vec<AntigravityQuotaBucket>, QuotaErrorKind> {
    let data: UsageData = match command_data(stdout, success, "usage") {
        Ok(data) => data,
        Err(_) => return Err(classify_failure(stdout, stderr, success)),
    };
    let mut buckets = Vec::new();
    for group in data.groups {
        for bucket in group.buckets {
            let id = bucket.id.trim();
            if id.is_empty() || bucket.disabled {
                continue;
            }
            let Some(fraction) = bucket
                .remaining_fraction
                .filter(|value| (0.0..=1.0).contains(value))
            else {
                continue;
            };
            let label = known_bucket_label(id)
                .map(str::to_string)
                .or_else(|| {
                    bucket
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| id.to_string());
            buckets.push(AntigravityQuotaBucket {
                id: id.to_string(),
                label,
                family: family_from_bucket_id(id),
                window: normalize_window(bucket.window.as_deref(), id).to_string(),
                remaining_percent: (fraction * 100.0).round().clamp(0.0, 100.0) as i32,
                reset_at: normalize_reset_time(bucket.reset_time),
            });
        }
    }
    if buckets.is_empty() {
        return Err(QuotaErrorKind::UnsupportedResponse);
    }
    Ok(buckets)
}

fn classify_failure(stdout: &[u8], stderr: &[u8], success: bool) -> QuotaErrorKind {
    let error = serde_json::from_slice::<CliOutput<Value>>(stdout)
        .ok()
        .and_then(|payload| payload.error)
        .unwrap_or_default();
    let message = format!("{error}\n{}", String::from_utf8_lossy(stderr)).to_ascii_lowercase();
    if message.contains("invalid_grant") {
        QuotaErrorKind::InvalidGrant
    } else if message.contains("validation_required") || message.contains("verify your account") {
        QuotaErrorKind::VerificationRequired
    } else if message.contains("subscription_required")
        || message.contains("subscription required")
    {
        QuotaErrorKind::SubscriptionRequired
    } else if message.contains(REGION_REJECTION) {
        QuotaErrorKind::RegionIneligible
    } else if message.contains("authentication required")
        || message.contains("not authenticated")
        || message.contains("not logged into antigravity")
    {
        QuotaErrorKind::AuthRequired
    } else if success {
        QuotaErrorKind::UnsupportedResponse
    } else {
        QuotaErrorKind::Failed
    }
}

fn failure_detail(stdout: &[u8], stderr: &[u8]) -> Option<String> {
    if let Some(error) = serde_json::from_slice::<CliOutput<Value>>(stdout)
        .ok()
        .and_then(|payload| payload.error)
        .filter(|error| !error.trim().is_empty())
    {
        return Some(error);
    }
    let stderr = String::from_utf8_lossy(stderr);
    let mut lines = stderr.lines().rev().map(str::trim).filter(|line| !line.is_empty());
    let region = lines.clone().find(|line| {
        line.to_ascii_lowercase().contains(REGION_REJECTION)
    });
    region
        .or_else(|| {
            lines.clone().find(|line| {
                line.starts_with("Error:") || line.starts_with("AGY_ERROR:")
            })
        })
        .or_else(|| lines.next())
        .map(str::to_string)
}

fn redact_detail(detail: &Option<String>, snapshot: &str, proxy_url: Option<&str>) -> Option<String> {
    let detail = detail.as_deref()?;
    let mut safe = detail.to_string();
    if let Ok(credential) = serde_json::from_str::<Value>(snapshot) {
        for secret in [
            credential.pointer("/token/access_token"),
            credential.pointer("/token/refresh_token"),
            credential.get("id_token"),
            credential.get("id_token_email"),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|secret| !secret.is_empty())
        {
            safe = safe.replace(secret, "[REDACTED]");
        }
    }
    if let Some(proxy) = proxy_url.filter(|proxy| !proxy.is_empty()) {
        safe = safe.replace(proxy, "[REDACTED]");
    }
    safe = OAUTH_SECRET_PATTERN.replace_all(&safe, "[REDACTED]").into_owned();
    Some(safe.chars().take(1200).collect())
}

fn known_bucket_label(id: &str) -> Option<&'static str> {
    let lower = id.trim().to_ascii_lowercase();
    if lower.starts_with("gemini") {
        if lower.contains("argon") {
            return Some("Argon");
        }
        if lower.contains("carbon") {
            return Some("Carbon");
        }
        return Some("Gemini");
    }
    if lower.starts_with("3p") || lower.starts_with("claude") || lower.starts_with("gpt") {
        return Some("Claude");
    }
    None
}

fn parse_positive_reset_timestamp(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let ts = chrono::DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|value| value.timestamp())
        .or_else(|| trimmed.parse::<i64>().ok())?;
    (ts > 0).then_some(ts)
}

fn normalize_reset_time(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    // Official `agy usage --json` emits `1970-01-01T00:00:00Z` for untouched 100% buckets.
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(&trimmed) {
        if parsed.timestamp() <= 0 {
            return None;
        }
    } else if trimmed.parse::<i64>().is_ok_and(|ts| ts <= 0) {
        return None;
    }
    Some(trimmed)
}

fn family_from_bucket_id(id: &str) -> String {
    let lower = id.trim().to_ascii_lowercase();
    if lower.starts_with("gemini") {
        return "gemini".to_string();
    }
    if lower.starts_with("3p") || lower.starts_with("claude") || lower.starts_with("gpt") {
        return "claude".to_string();
    }
    lower
        .split('-')
        .next()
        .filter(|value| !value.is_empty())
        .unwrap_or("other")
        .to_string()
}

fn normalize_window<'a>(window: Option<&'a str>, id: &'a str) -> &'static str {
    let raw = window
        .map(str::trim)
        .filter(|window| !window.is_empty())
        .unwrap_or(id);
    let lower = raw.to_ascii_lowercase();
    if lower.contains("5h") || lower.contains("5-hour") {
        "5h"
    } else if lower.contains("week") || lower.contains("wtu") {
        "weekly"
    } else {
        "other"
    }
}

fn build_quota_texts(
    buckets: &[AntigravityQuotaBucket],
) -> (Option<String>, Option<i64>, Option<String>, Option<i64>) {
    let mut labels_5h = Vec::new();
    let mut reset_5h = None;
    let mut labels_weekly = Vec::new();
    let mut reset_weekly = None;
    for bucket in buckets {
        let label = format!("{} {}%", bucket.label, bucket.remaining_percent);
        let reset = bucket
            .reset_at
            .as_deref()
            .and_then(parse_positive_reset_timestamp);
        match bucket.window.as_str() {
            "5h" => {
                labels_5h.push(label);
                if let Some(ts) = reset {
                    reset_5h = Some(reset_5h.map_or(ts, |previous: i64| previous.min(ts)));
                }
            }
            "weekly" => {
                labels_weekly.push(label);
                if let Some(ts) = reset {
                    reset_weekly = Some(reset_weekly.map_or(ts, |previous: i64| previous.min(ts)));
                }
            }
            _ => {}
        }
    }
    (
        (!labels_5h.is_empty()).then(|| labels_5h.join(" · ")),
        reset_5h,
        (!labels_weekly.is_empty()).then(|| labels_weekly.join(" · ")),
        reset_weekly,
    )
}

fn compose_short_label(
    limit_5h_text: Option<&str>,
    limit_weekly_text: Option<&str>,
) -> Option<String> {
    match (limit_5h_text, limit_weekly_text) {
        (Some(h5), Some(weekly)) => Some(format!("5h: {h5} | Weekly: {weekly}")),
        (Some(h5), None) => Some(format!("5h: {h5}")),
        (None, Some(weekly)) => Some(format!("Weekly: {weekly}")),
        (None, None) => None,
    }
}

/// Parse the CLI log identity markers. Returns `(email, uses_file_storage)`
/// only when a usable `email=` value was found.
fn parse_log_identity(log: &str) -> Option<(String, bool)> {
    let uses_file = log
        .lines()
        .any(|line| line.contains("Using file-based token storage"));
    let email = log.lines().rev().find_map(|line| {
        let (_, tail) = line.split_once("email=")?;
        let candidate = tail
            .split_whitespace()
            .next()?
            .trim_matches(['"', ',', ';']);
        candidate.contains('@').then(|| candidate.to_string())
    })?;
    Some((email, uses_file))
}

/// Guard against cross-account leakage: when `agy` reports file-based storage
/// and a concrete email, it must match the account whose credential we wrote.
fn verify_profile(profile: &Path, expected_email: Option<&str>) -> Result<Option<String>, String> {
    let log_path = profile.join("cli.log");
    let file = match File::open(&log_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(QuotaErrorKind::IdentityMismatch.error(Some(&format!(
                "failed to read {}: {error}",
                log_path.display()
            ))))
        }
    };
    let mut bytes = Vec::new();
    file.take(OUTPUT_LIMIT)
        .read_to_end(&mut bytes)
        .map_err(|error| QuotaErrorKind::IdentityMismatch.error(Some(&error.to_string())))?;
    let text = String::from_utf8_lossy(&bytes);
    let Some((email, uses_file)) = parse_log_identity(&text) else {
        return Ok(None);
    };
    if !uses_file {
        return Ok(None);
    }
    let Some(expected) = expected_email
        .map(str::trim)
        .filter(|email| !email.is_empty())
    else {
        return Ok(Some(email));
    };
    if email.eq_ignore_ascii_case(expected) {
        Ok(Some(email))
    } else {
        Err(QuotaErrorKind::IdentityMismatch.error(Some(&format!(
            "the CLI authenticated as {email}, expected {expected}"
        ))))
    }
}

/// Read the token file after a usage query and merge any official renewal back
/// into the original snapshot, preserving unknown fields.
fn read_renewed_snapshot(token_path: &Path, original_snapshot: &str) -> Option<String> {
    let file = File::open(token_path).ok()?;
    let mut bytes = Vec::new();
    file.take(OUTPUT_LIMIT).read_to_end(&mut bytes).ok()?;
    let payload: Value = serde_json::from_slice(&bytes).ok()?;
    let token = payload.get("token")?;
    let expiry_text = token.get("expiry")?.as_str()?.trim();
    let expiry = chrono::DateTime::parse_from_rfc3339(expiry_text).ok()?.timestamp();
    let now = chrono::Utc::now().timestamp();
    if expiry <= now {
        return None;
    }
    let access = token.get("access_token")?.as_str()?.trim();
    let refresh = token.get("refresh_token")?.as_str()?.trim();
    if access.is_empty() || refresh.is_empty() {
        return None;
    }

    let mut original: Value = serde_json::from_str(original_snapshot).ok()?;
    if !original.is_object() {
        return None;
    }
    let before = original.clone();
    if !original.get("token").is_some_and(Value::is_object) {
        original["token"] = json!({});
    }
    original["token"]["access_token"] = json!(access);
    original["token"]["refresh_token"] = json!(refresh);
    original["token"]["expiry"] = json!(expiry_text);
    if let Some(token_type) = token
        .get("token_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        original["token"]["token_type"] = json!(token_type);
    }
    if let Some(id_token) = payload
        .get("id_token")
        .or_else(|| token.get("id_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        original["id_token"] = json!(id_token);
    }
    (original != before).then(|| original.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_versions_and_compares_against_the_modern_cutoff() {
        assert_eq!(
            parse_cli_version(b"agy 1.5.22\n"),
            Some(("1.5.22".to_string(), (1, 5, 22)))
        );
        assert_eq!(
            parse_cli_version(b"v2.0.0-beta.1"),
            Some(("2.0.0".to_string(), (2, 0, 0)))
        );
        assert_eq!(parse_cli_version(b"1.5"), None);
        assert_eq!(parse_cli_version(b"not a version"), None);
        assert!((1, 5, 22) >= MINIMUM_MODERN_VERSION);
        assert!((1, 5, 21) < MINIMUM_MODERN_VERSION);
    }

    #[test]
    fn parses_groups_buckets_windows_and_skips_unknown_entries() {
        let payload = json!({
            "status": "SUCCESS",
            "command": {"name": "usage", "data": {"groups": [
                {"name": "Gemini", "buckets": [
                    {"id": "gemini-5h", "name": "Gemini 5h", "window": "5h", "remaining_fraction": 0.724,
                     "reset_time": "2026-12-03T20:00:00Z"},
                    {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.0},
                    {"id": "gemini-argon-wtu-weekly", "window": "weekly", "remaining_fraction": 0.8},
                    {"id": "unavailable-5h", "window": "5h", "disabled": true, "remaining_fraction": 0.0},
                    {"id": "unknown-5h", "window": "5h"}
                ]},
                {"name": "Claude and GPT", "buckets": [
                    {"id": "3p-5h", "window": "5h", "remaining_fraction": 0.25},
                    {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.5,
                     "reset_time": "2026-12-06T00:00:00Z"}
                ]}
            ]}}
        });
        let buckets =
            normalize_usage(payload.to_string().as_bytes(), b"", true).unwrap();
        assert_eq!(buckets.len(), 5);
        assert_eq!(buckets[0].id, "gemini-5h");
        assert_eq!(buckets[0].label, "Gemini");
        assert_eq!(buckets[0].family, "gemini");
        assert_eq!(buckets[0].window, "5h");
        assert_eq!(buckets[0].remaining_percent, 72);
        assert_eq!(
            buckets[0].reset_at.as_deref(),
            Some("2026-12-03T20:00:00Z")
        );
        assert_eq!(buckets[1].remaining_percent, 0);
        assert_eq!(buckets[2].family, "gemini");
        assert_eq!(buckets[3].id, "3p-5h");
        assert_eq!(buckets[3].family, "claude");
        assert_eq!(buckets[3].label, "Claude");

        let (h5, h5_reset, weekly, weekly_reset) = build_quota_texts(&buckets);
        assert_eq!(h5.as_deref(), Some("Gemini 72% · Claude 25%"));
        assert_eq!(
            weekly.as_deref(),
            Some("Gemini 0% · Argon 80% · Claude 50%")
        );
        assert!(h5_reset.is_some());
        assert!(weekly_reset.is_some());
        assert_eq!(
            compose_short_label(h5.as_deref(), weekly.as_deref()).as_deref(),
            Some("5h: Gemini 72% · Claude 25% | Weekly: Gemini 0% · Argon 80% · Claude 50%")
        );
    }

    #[test]
    fn prefers_family_labels_over_generic_names_and_drops_epoch_zero_resets() {
        let payload = json!({
            "status": "SUCCESS",
            "command": {"name": "usage", "data": {"groups": [
                {"name": "Gemini", "buckets": [
                    {"id": "gemini-weekly", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 0.59,
                     "reset_time": "2026-12-12T23:00:35Z"},
                    {"id": "gemini-5h", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 0.55,
                     "reset_time": "2026-12-07T18:08:41Z"}
                ]},
                {"name": "Claude", "buckets": [
                    {"id": "3p-weekly", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 1.0,
                     "reset_time": "1970-01-01T00:00:00Z"},
                    {"id": "3p-5h", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 1.0,
                     "reset_time": "1970-01-01T00:00:00Z"}
                ]},
                {"name": "Other", "buckets": [
                    {"id": "custom-5h", "name": "Custom Pool", "window": "5h", "remaining_fraction": 0.8}
                ]}
            ]}}
        });
        let buckets = normalize_usage(payload.to_string().as_bytes(), b"", true).unwrap();
        assert_eq!(buckets[0].label, "Gemini");
        assert_eq!(buckets[1].label, "Gemini");
        assert_eq!(buckets[2].label, "Claude");
        assert_eq!(buckets[2].reset_at, None);
        assert_eq!(buckets[3].label, "Claude");
        assert_eq!(buckets[3].reset_at, None);
        assert_eq!(buckets[4].label, "Custom Pool");

        let (h5, h5_reset, weekly, weekly_reset) = build_quota_texts(&buckets);
        assert_eq!(h5.as_deref(), Some("Gemini 55% · Claude 100% · Custom Pool 80%"));
        assert_eq!(weekly.as_deref(), Some("Gemini 59% · Claude 100%"));
        assert_eq!(
            h5_reset,
            Some(chrono::DateTime::parse_from_rfc3339("2026-12-07T18:08:41Z").unwrap().timestamp())
        );
        assert_eq!(
            weekly_reset,
            Some(chrono::DateTime::parse_from_rfc3339("2026-12-12T23:00:35Z").unwrap().timestamp())
        );
    }

    #[test]
    fn rejects_missing_or_malformed_usage_and_classifies_failures() {
        assert_eq!(
            normalize_usage(br#"{"status":"SUCCESS","response":"text"}"#, b"", true),
            Err(QuotaErrorKind::UnsupportedResponse)
        );
        assert_eq!(
            normalize_usage(b"", b"authentication required", false),
            Err(QuotaErrorKind::AuthRequired)
        );
        assert_eq!(
            normalize_usage(b"", b"Error: invalid_grant: expired", false),
            Err(QuotaErrorKind::InvalidGrant)
        );
        assert_eq!(
            normalize_usage(b"", b"VALIDATION_REQUIRED", false),
            Err(QuotaErrorKind::VerificationRequired)
        );
        assert_eq!(
            normalize_usage(b"", b"SUBSCRIPTION_REQUIRED", false),
            Err(QuotaErrorKind::SubscriptionRequired)
        );
        assert_eq!(
            normalize_usage(
                b"",
                format!("Error: {REGION_REJECTION}").as_bytes(),
                false
            ),
            Err(QuotaErrorKind::RegionIneligible)
        );
        assert_eq!(
            normalize_usage(b"", b"Error: something else", false),
            Err(QuotaErrorKind::Failed)
        );
    }

    #[test]
    fn redacts_account_tokens_and_oauth_shaped_values() {
        let snapshot = json!({
            "token": {"access_token": "secret-access", "refresh_token": "secret-refresh"},
            "id_token": "header.payload.signature",
            "id_token_email": "alice@example.com"
        })
        .to_string();
        let detail = Some(
            "Error: access=secret-access refresh=secret-refresh renewed=ya29.new-access-credential email=alice@example.com jwt=eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln"
                .to_string(),
        );
        let redacted = redact_detail(&detail, &snapshot, Some("http://user:pass@127.0.0.1:7890"))
            .unwrap();
        assert!(!redacted.contains("secret-access"));
        assert!(!redacted.contains("secret-refresh"));
        assert!(!redacted.contains("alice@example.com"));
        assert!(!redacted.contains("ya29.new-access-credential"));
        assert!(!redacted.contains("eyJhbGciOiJSUzI1NiJ9"));
        assert!(redacted.contains("[REDACTED]"));
    }

    #[test]
    fn only_accepts_the_expected_identity_for_file_storage_logs() {
        let profile = tempfile::tempdir().unwrap();
        let log_path = profile.path().join("cli.log");
        std::fs::write(
            &log_path,
            "server_oauth.go:42 applyAuthResult: email=quota@example.invalid\n",
        )
        .unwrap();
        // No file-storage marker: the check is skipped.
        assert!(verify_profile(profile.path(), Some("other@example.invalid")).is_ok());

        std::fs::write(
            &log_path,
            "composite_token_storage.go:42 Using file-based token storage\nserver_oauth.go:42 applyAuthResult: email=quota@example.invalid\n",
        )
        .unwrap();
        assert!(verify_profile(profile.path(), Some("QUOTA@example.invalid")).is_ok());
        assert!(verify_profile(profile.path(), Some("other@example.invalid")).is_err());
        assert!(verify_profile(profile.path(), None).is_ok());

        // A missing log is not a mismatch.
        std::fs::remove_file(&log_path).unwrap();
        assert!(verify_profile(profile.path(), Some("other@example.invalid")).is_ok());
    }

    #[test]
    fn renews_only_complete_unexpired_tokens_and_preserves_unknown_fields() {
        let root = tempfile::tempdir().unwrap();
        let token_path = root.path().join("antigravity-oauth-token");
        let original = json!({
            "auth_method": "consumer",
            "future_field": {"keep": true},
            "token": {
                "access_token": "old-access",
                "refresh_token": "old-refresh",
                "expiry": "2000-01-01T00:00:00Z",
                "unknown_token_field": 7
            }
        })
        .to_string();
        std::fs::write(
            &token_path,
            json!({
                "token": {
                    "access_token": "new-access",
                    "refresh_token": "new-refresh",
                    "expiry": "2099-01-01T00:00:00Z",
                    "token_type": "Bearer",
                    "unknown_token_field": 7
                },
                "id_token": "new-id-token"
            })
            .to_string(),
        )
        .unwrap();
        let renewed = read_renewed_snapshot(&token_path, &original).unwrap();
        let parsed: Value = serde_json::from_str(&renewed).unwrap();
        assert_eq!(parsed["future_field"]["keep"], true);
        assert_eq!(parsed["token"]["access_token"], "new-access");
        assert_eq!(parsed["token"]["refresh_token"], "new-refresh");
        assert_eq!(parsed["token"]["unknown_token_field"], 7);
        assert_eq!(parsed["id_token"], "new-id-token");

        // Unchanged data returns None.
        let same = json!({
            "token": {"access_token": "new-access", "refresh_token": "new-refresh", "expiry": "2099-01-01T00:00:00Z"}
        })
        .to_string();
        std::fs::write(
            &token_path,
            json!({
                "token": {"access_token": "new-access", "refresh_token": "new-refresh", "expiry": "2099-01-01T00:00:00Z"}
            })
            .to_string(),
        )
        .unwrap();
        assert!(read_renewed_snapshot(&token_path, &same).is_none());

        // Expired tokens are discarded.
        std::fs::write(
            &token_path,
            json!({
                "token": {"access_token": "new-access", "refresh_token": "new-refresh", "expiry": "2000-01-01T00:00:00Z"}
            })
            .to_string(),
        )
        .unwrap();
        assert!(read_renewed_snapshot(&token_path, &original).is_none());

        // Missing refresh tokens are discarded.
        std::fs::write(
            &token_path,
            json!({
                "token": {"access_token": "new-access", "refresh_token": "", "expiry": "2099-01-01T00:00:00Z"}
            })
            .to_string(),
        )
        .unwrap();
        assert!(read_renewed_snapshot(&token_path, &original).is_none());
    }

    #[test]
    fn profile_writes_the_target_snapshot_with_its_email() {
        let home = tempfile::tempdir().unwrap();
        write_account_profile(
            home.path(),
            &json!({"token": {"refresh_token": "r"}, "writer_id": "x"}),
            Some("alice@example.com"),
        )
        .unwrap();
        let profile = cli_dir(home.path());
        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(profile.join("antigravity-oauth-token")).unwrap())
                .unwrap();
        assert_eq!(parsed["token"]["refresh_token"], "r");
        assert_eq!(parsed["writer_id"], "x");
        assert_eq!(parsed["id_token_email"], "alice@example.com");
    }
}
