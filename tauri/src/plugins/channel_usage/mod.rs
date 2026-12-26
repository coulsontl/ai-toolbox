//! Custom-channel usage / balance querying.
//!
//! Phase-1 backend: curated built-in adapters, a declarative JSON-path
//! expression mode (never arbitrary JavaScript), persistent sanitized quota
//! snapshots, manual probing, and plugin bridge capabilities
//! (`channels:quota:read` / `channels:quota:write`).

pub mod builtins;
pub mod cache;
pub mod http;
pub mod path_expr;
pub mod probe;
pub mod types;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::Instant;

use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::coding::proxy_gateway::self_loop;
use crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state;
use crate::db::SqliteDbState;
use crate::host::{AppHandle, Emitter, State};

use super::custom_channels::{
    self, api_key_preview, CustomChannelRecord, CustomChannelView,
};
use super::paths::PluginPaths;
use super::PluginManagerState;

use self::builtins::{ParsedUsage, ResolvedUsageTarget};
use self::cache::KeyQueryOutcome;
use self::http::{
    truncate_utf8_bytes, url_origin, KnownSecrets, UsageError, UsageHttpClient, UsageRequestSpec,
    MAX_TEST_RAW_RESPONSE_BYTES,
};
use self::path_expr::{evaluate_extract_expr, render_placeholders, validate_extract_expr, PlaceholderValues};
use self::types::{
    clamp_auto_refresh_minutes, clamp_timeout_secs, is_placeholder_template_value,
    key_ref_for_api_key, BuiltinUsageTemplateMeta, ChannelQuotaItem, ChannelQuotaRecord,
    CustomChannelUsagePathConfig, CustomChannelUsageQueryConfig, ACCOUNT_KEY_REF,
    USAGE_MODE_BUILTIN, USAGE_MODE_PATH,
};

pub const MAX_USAGE_REFRESH_CONCURRENCY: usize = 4;
const MAX_PATH_HEADERS: usize = 64;
const MAX_PATH_BODY_BYTES: usize = 64 * 1024;
const MAX_HEADER_NAME_CHARS: usize = 128;
const MAX_HEADER_VALUE_CHARS: usize = 4096;
const MIN_CUSTOM_HEADER_SECRET_CHARS: usize = 6;
const ALLOWED_PATH_METHODS: [&str; 6] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];

// ---- configuration validation / patching -----------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageConfigPatchInput {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub path_config: Option<CustomChannelUsagePathConfig>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub auto_refresh_minutes: Option<u32>,
}

fn secret_patch_value(value: &str) -> Result<Option<String>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed == "***" || trimmed.chars().all(|ch| ch == '*') {
        return Err(
            "Refusing to store a masked credential placeholder ('***'); omit the field to keep \
             the stored value, or send an empty string to clear it"
                .to_string(),
        );
    }
    Ok(Some(trimmed.to_string()))
}

fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn is_masked_header_value(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && trimmed.chars().all(|ch| ch == '*')
}

fn apply_config_patch(
    stored: CustomChannelUsageQueryConfig,
    patch: UsageConfigPatchInput,
) -> Result<CustomChannelUsageQueryConfig, String> {
    let mut config = stored;
    if let Some(enabled) = patch.enabled {
        config.enabled = enabled;
    }
    if let Some(mode) = patch.mode {
        config.mode = mode.trim().to_string();
    }
    if let Some(template_id) = patch.template_id {
        config.template_id = template_id.trim().to_string();
    }
    if let Some(base_url) = patch.base_url {
        config.base_url = non_empty_trimmed(Some(&base_url));
    }
    if let Some(api_key) = patch.api_key {
        config.api_key = secret_patch_value(&api_key)?;
    }
    if let Some(access_token) = patch.access_token {
        config.access_token = secret_patch_value(&access_token)?;
    }
    if let Some(user_id) = patch.user_id {
        config.user_id = non_empty_trimmed(Some(&user_id));
    }
    if let Some(mut path_config) = patch.path_config {
        let resolved_headers = {
            let stored_headers = config.path_config.as_ref().map(|stored| &stored.headers);
            let mut resolved_headers =
                std::collections::HashMap::with_capacity(path_config.headers.len());
            for (name, value) in path_config.headers {
                if is_masked_header_value(&value) {
                    let stored_entry = stored_headers.and_then(|headers| {
                        headers.iter().find(|(stored_name, _)| {
                            stored_name.eq_ignore_ascii_case(name.trim())
                        })
                    });
                    match stored_entry {
                        Some((stored_name, stored_value)) => {
                            resolved_headers.insert(stored_name.clone(), stored_value.clone());
                        }
                        None => {
                            return Err(format!(
                                "Path header '{}' cannot contain the masked credential \
                                 placeholder ('***'); enter the real value or remove the header",
                                name.trim()
                            ));
                        }
                    }
                } else {
                    resolved_headers.insert(name, value);
                }
            }
            resolved_headers
        };
        path_config.headers = resolved_headers;
        config.path_config = Some(path_config);
    }
    if let Some(timeout_secs) = patch.timeout_secs {
        config.timeout_secs = timeout_secs;
    }
    if let Some(auto_refresh_minutes) = patch.auto_refresh_minutes {
        config.auto_refresh_minutes = auto_refresh_minutes;
    }
    Ok(config)
}

fn normalize_usage_base_url(
    gateway_addrs: &[SocketAddr],
    value: &str,
) -> Result<Option<String>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| "Invalid usage base URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Usage base URL must start with http:// or https://".to_string());
    }
    if parsed.host_str().unwrap_or_default().trim().is_empty() {
        return Err("Usage base URL must include a host".to_string());
    }
    for &addr in gateway_addrs {
        self_loop::ensure_url_not_self_loopback(&parsed, addr)
            .map_err(|_| "Usage base URL cannot target the local proxy gateway port".to_string())?;
    }
    Ok(Some(trimmed.to_string()))
}

fn ensure_path_url_not_gateway_self_loop(
    gateway_addrs: &[SocketAddr],
    parsed: &reqwest::Url,
) -> Result<(), String> {
    for &addr in gateway_addrs {
        self_loop::ensure_url_not_self_loopback(parsed, addr).map_err(|_| {
            "Path query URL cannot target the local proxy gateway port".to_string()
        })?;
    }
    Ok(())
}

fn normalize_path_config(
    gateway_addrs: &[SocketAddr],
    channel_base_url: Option<&str>,
    mut config: CustomChannelUsagePathConfig,
) -> Result<CustomChannelUsagePathConfig, String> {
    config.url = config.url.trim().to_string();
    if config.url.is_empty() {
        return Err("Path query URL cannot be empty".to_string());
    }
    if !config.url.contains("{{") {
        let parsed = reqwest::Url::parse(&config.url)
            .map_err(|_| "Invalid path query URL".to_string())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("Path query URL must start with http:// or https://".to_string());
        }
        if parsed.host_str().unwrap_or_default().trim().is_empty() {
            return Err("Path query URL must include a host".to_string());
        }
    } else if !(config.url.starts_with("http://")
        || config.url.starts_with("https://")
        || config.url.starts_with("{{baseUrl}}"))
    {
        return Err(
            "Path query URL with placeholders must start with http://, https:// or {{baseUrl}}"
                .to_string(),
        );
    }
    // Validate the self-loop guard on the resolved URL too so `{{baseUrl}}`
    // templates are checked with the channel's actual base URL at save time.
    let resolved_url = render_placeholders(
        &config.url,
        &PlaceholderValues {
            api_key: Some("placeholder-key"),
            base_url: channel_base_url,
            access_token: Some("placeholder-token"),
            user_id: Some("0"),
        },
    );
    if let Ok(parsed) = reqwest::Url::parse(&resolved_url) {
        if matches!(parsed.scheme(), "http" | "https")
            && !parsed.host_str().unwrap_or_default().trim().is_empty()
        {
            ensure_path_url_not_gateway_self_loop(gateway_addrs, &parsed)?;
        }
    }
    config.method = config.method.trim().to_ascii_uppercase();
    if config.method.is_empty() {
        config.method = "GET".to_string();
    }
    if !ALLOWED_PATH_METHODS.contains(&config.method.as_str()) {
        return Err("Path query method must be one of GET, POST, PUT, PATCH, DELETE, HEAD".to_string());
    }
    if config.headers.len() > MAX_PATH_HEADERS {
        return Err(format!(
            "Path query headers exceed the {MAX_PATH_HEADERS}-header limit"
        ));
    }
    let mut normalized_headers = std::collections::HashMap::new();
    for (raw_name, raw_value) in config.headers {
        let name = raw_name.trim().to_string();
        let value = raw_value.trim().to_string();
        if name.is_empty() {
            return Err("Path query header name cannot be empty".to_string());
        }
        if name.chars().count() > MAX_HEADER_NAME_CHARS {
            return Err("Path query header name is too long".to_string());
        }
        if value.chars().count() > MAX_HEADER_VALUE_CHARS {
            return Err("Path query header value is too long".to_string());
        }
        reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("Invalid path query header name '{name}'"))?;
        reqwest::header::HeaderValue::from_str(&value)
            .map_err(|_| format!("Invalid path query header value for '{name}'"))?;
        normalized_headers.insert(name, value);
    }
    config.headers = normalized_headers;
    config.body = config
        .body
        .map(|body| {
            if body.trim().is_empty() {
                String::new()
            } else {
                body
            }
        })
        .filter(|body| !body.is_empty());
    if let Some(body) = &config.body {
        if body.len() > MAX_PATH_BODY_BYTES {
            return Err(format!(
                "Path query body exceeds the {} KiB limit",
                MAX_PATH_BODY_BYTES / 1024
            ));
        }
    }
    config.extract_expr = config.extract_expr.trim().to_string();
    if config.extract_expr.is_empty() {
        return Err("Path query extract expression cannot be empty".to_string());
    }
    validate_extract_expr(&config.extract_expr)?;
    Ok(config)
}

/// Validate and normalize a usage-query config before storing or running it.
pub fn normalize_usage_config(
    db: &SqliteDbState,
    config: CustomChannelUsageQueryConfig,
) -> Result<CustomChannelUsageQueryConfig, String> {
    normalize_usage_config_for_channel(db, None, config)
}

/// Same as [`normalize_usage_config`], with the owning channel's base URL so
/// `{{baseUrl}}` path templates can be resolved for self-loop validation.
pub(crate) fn normalize_usage_config_for_channel(
    db: &SqliteDbState,
    channel_base_url: Option<&str>,
    mut config: CustomChannelUsageQueryConfig,
) -> Result<CustomChannelUsageQueryConfig, String> {
    config.mode = config.mode.trim().to_ascii_lowercase();
    if config.mode.is_empty() {
        config.mode = USAGE_MODE_BUILTIN.to_string();
    }
    if config.mode != USAGE_MODE_BUILTIN && config.mode != USAGE_MODE_PATH {
        return Err("Usage query mode must be 'builtin' or 'path'".to_string());
    }
    config.template_id = config.template_id.trim().to_string();
    let settings = load_settings_from_sqlite_state(db)?;
    let gateway_addrs = self_loop::gateway_addrs_from_status_and_settings(None, Some(&settings));
    config.base_url = match config.base_url.as_deref() {
        Some(raw) => normalize_usage_base_url(&gateway_addrs, raw)?,
        None => None,
    };
    config.api_key = match config.api_key.as_deref() {
        Some(raw) => secret_patch_value(raw)?,
        None => None,
    };
    config.access_token = match config.access_token.as_deref() {
        Some(raw) => secret_patch_value(raw)?,
        None => None,
    };
    config.user_id = match config.user_id.as_deref() {
        Some(raw) => non_empty_trimmed(Some(raw)),
        None => None,
    };
    let effective_base_url = config
        .base_url
        .clone()
        .or_else(|| non_empty_trimmed(channel_base_url));
    config.path_config = match config.path_config.take() {
        Some(path_config) => Some(normalize_path_config(
            &gateway_addrs,
            effective_base_url.as_deref(),
            path_config,
        )?),
        None => None,
    };
    config.timeout_secs = clamp_timeout_secs(config.timeout_secs);
    config.auto_refresh_minutes = clamp_auto_refresh_minutes(config.auto_refresh_minutes);
    if config.mode == USAGE_MODE_BUILTIN {
        if config.template_id.is_empty() {
            return Err("Select a built-in usage template".to_string());
        }
        if builtins::template_meta_by_id(&config.template_id).is_none() {
            return Err(format!("Unknown usage template '{}'", config.template_id));
        }
    } else if config.path_config.is_none() {
        return Err("Path query mode requires a path configuration".to_string());
    }
    Ok(config)
}

// ---- request execution ------------------------------------------------------

#[derive(Clone)]
struct QueryJob {
    channel_id: String,
    mode: String,
    template_id: String,
    path_config: Option<CustomChannelUsagePathConfig>,
    base_url: String,
    api_key: Option<String>,
    access_token: Option<String>,
    user_id: Option<String>,
    timeout_secs: u64,
    key_ref: String,
    key_preview: String,
    capture_raw: bool,
}

struct QueryJobResult {
    key_ref: String,
    key_preview: String,
    source: String,
    outcome: Result<ParsedUsage, UsageError>,
    raw_status: Option<u16>,
    raw_response: Option<String>,
    origin: Option<String>,
    duration_ms: u64,
}

fn build_path_request(job: &QueryJob) -> Result<UsageRequestSpec, UsageError> {
    let path_config = job
        .path_config
        .as_ref()
        .ok_or_else(|| UsageError::definitive("Path query mode requires a path configuration"))?;
    let values = PlaceholderValues {
        api_key: job.api_key.as_deref(),
        base_url: Some(&job.base_url),
        access_token: job.access_token.as_deref(),
        user_id: job.user_id.as_deref(),
    };
    let url = render_placeholders(&path_config.url, &values);
    let method = path_config.method.trim().to_ascii_uppercase();
    let method = if method.is_empty() {
        "GET".to_string()
    } else {
        method
    };
    if !ALLOWED_PATH_METHODS.contains(&method.as_str()) {
        return Err(UsageError::definitive(
            "Path query method must be one of GET, POST, PUT, PATCH, DELETE, HEAD",
        ));
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut has_accept = false;
    for (name, value) in &path_config.headers {
        let rendered_name = render_placeholders(name, &values);
        let rendered_value = render_placeholders(value, &values);
        if rendered_name.eq_ignore_ascii_case("accept") {
            has_accept = true;
        }
        headers.push((rendered_name, rendered_value));
    }
    if !has_accept {
        headers.push(("Accept".to_string(), "application/json".to_string()));
    }
    let body = path_config
        .body
        .as_ref()
        .map(|body| render_placeholders(body, &values).into_bytes());
    Ok(UsageRequestSpec {
        method,
        url,
        headers,
        body,
    })
}

fn collect_path_header_secrets(
    path_config: &CustomChannelUsagePathConfig,
    values: &PlaceholderValues<'_>,
    secrets: &mut KnownSecrets,
) {
    for (name, value) in &path_config.headers {
        let rendered_name = render_placeholders(name, values);
        let rendered_value = render_placeholders(value, values);
        let trimmed = rendered_value.trim();
        if trimmed.is_empty() {
            continue;
        }
        let looks_like_secret_value = !is_placeholder_template_value(value)
            && !rendered_value.contains("{{")
            && !rendered_value.contains("}}")
            && trimmed.chars().count() >= MIN_CUSTOM_HEADER_SECRET_CHARS;
        if crate::control_api::redact::is_secret_header_name(&rendered_name)
            || looks_like_secret_value
        {
            secrets.push(Some(trimmed));
        }
    }
}

async fn execute_query_job(client: &UsageHttpClient, job: QueryJob) -> QueryJobResult {
    let started = Instant::now();
    let mut secrets = KnownSecrets::default();
    secrets.push(job.api_key.as_deref());
    secrets.push(job.access_token.as_deref());
    if job.mode == USAGE_MODE_PATH {
        if let Some(path_config) = job.path_config.as_ref() {
            let values = PlaceholderValues {
                api_key: job.api_key.as_deref(),
                base_url: Some(&job.base_url),
                access_token: job.access_token.as_deref(),
                user_id: job.user_id.as_deref(),
            };
            collect_path_header_secrets(path_config, &values, &mut secrets);
        }
    }
    let target = ResolvedUsageTarget {
        base_url: &job.base_url,
        api_key: job.api_key.as_deref(),
        access_token: job.access_token.as_deref(),
        user_id: job.user_id.as_deref(),
    };
    let mut raw_status = None;
    let mut raw_response = None;
    let origin = if job.mode == USAGE_MODE_PATH {
        build_path_request(&job)
            .ok()
            .map(|spec| url_origin(&spec.url))
            .filter(|origin| !origin.is_empty())
    } else {
        builtins::build_request(&job.template_id, &target)
            .ok()
            .map(|plan| url_origin(&plan.spec.url))
            .filter(|origin| !origin.is_empty())
    };

    let outcome = async {
        let spec = if job.mode == USAGE_MODE_PATH {
            build_path_request(&job)?
        } else {
            builtins::build_request(&job.template_id, &target)?.spec
        };
        let reply = client.send(&spec, job.timeout_secs).await?;
        raw_status = Some(reply.status);
        if job.capture_raw {
            raw_response = Some(truncate_utf8_bytes(
                &secrets.redact_for_preview(&reply.body),
                MAX_TEST_RAW_RESPONSE_BYTES,
            ));
        }
        if job.mode == USAGE_MODE_PATH {
            if !(200..=299).contains(&reply.status) {
                return Err(reply.ensure_success().unwrap_err());
            }
            let body = reply.parse_json()?;
            let path_config = job
                .path_config
                .as_ref()
                .ok_or_else(|| UsageError::definitive("Path query mode requires a path configuration"))?;
            let items = evaluate_extract_expr(&path_config.extract_expr, &body)
                .map_err(UsageError::definitive)?;
            Ok(ParsedUsage { plan: None, items })
        } else {
            builtins::check_reply_status(&job.template_id, &reply)?;
            let body = reply.parse_json()?;
            builtins::parse_reply(&job.template_id, &body, &target)
        }
    }
    .await
    .map_err(|error: UsageError| {
        let transient = error.transient;
        let message = secrets.redact(&error.message);
        UsageError { transient, message }
    });

    match &outcome {
        Ok(_) => log::debug!(
            "channel usage query channel={} mode={} template={} origin={} ok",
            job.channel_id,
            job.mode,
            job.template_id,
            origin.as_deref().unwrap_or("")
        ),
        Err(error) => log::debug!(
            "channel usage query channel={} mode={} template={} origin={} ok=false transient={}",
            job.channel_id,
            job.mode,
            job.template_id,
            origin.as_deref().unwrap_or(""),
            error.transient
        ),
    }

    QueryJobResult {
        key_ref: job.key_ref,
        key_preview: job.key_preview,
        source: if job.mode == USAGE_MODE_PATH {
            "path".to_string()
        } else {
            "builtin".to_string()
        },
        outcome,
        raw_status,
        raw_response,
        origin,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

fn resolved_base_url(record: &CustomChannelRecord, config: &CustomChannelUsageQueryConfig) -> String {
    config
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(record.base_url.trim())
        .trim_end_matches('/')
        .to_string()
}

enum KeyTarget {
    Account { api_key: Option<String> },
    Key { key: String },
}

impl KeyTarget {
    fn key_ref(&self) -> String {
        match self {
            KeyTarget::Account { .. } => ACCOUNT_KEY_REF.to_string(),
            KeyTarget::Key { key } => key_ref_for_api_key(key),
        }
    }

    fn key_preview(&self) -> String {
        match self {
            KeyTarget::Account { .. } => String::new(),
            KeyTarget::Key { key } => api_key_preview(key),
        }
    }

    fn api_key(&self) -> Option<String> {
        match self {
            KeyTarget::Account { api_key } => api_key.clone(),
            KeyTarget::Key { key } => Some(key.clone()),
        }
    }
}

fn build_job(
    record: &CustomChannelRecord,
    config: &CustomChannelUsageQueryConfig,
    base_url: &str,
    target: &KeyTarget,
    capture_raw: bool,
) -> QueryJob {
    QueryJob {
        channel_id: record.id.clone(),
        mode: config.mode.clone(),
        template_id: config.template_id.clone(),
        path_config: config.path_config.clone(),
        base_url: base_url.to_string(),
        api_key: target.api_key(),
        access_token: config.access_token.clone(),
        user_id: config.user_id.clone(),
        timeout_secs: clamp_timeout_secs(config.timeout_secs),
        key_ref: target.key_ref(),
        key_preview: target.key_preview(),
        capture_raw,
    }
}

async fn run_jobs_bounded(
    client: &UsageHttpClient,
    jobs: Vec<QueryJob>,
) -> Vec<QueryJobResult> {
    futures_util::stream::iter(jobs)
        .map(|job| {
            let client = client.clone();
            async move { execute_query_job(&client, job).await }
        })
        .buffered(MAX_USAGE_REFRESH_CONCURRENCY)
        .collect()
        .await
}

/// Query one channel's configured usage endpoint and update the persistent
/// snapshot cache. When `key_ref` is `Some`, only that key/account entry is
/// refreshed; otherwise every active key (or the account snapshot) is
/// refreshed with bounded concurrency.
pub async fn refresh_channel_usage_with_client(
    db: &SqliteDbState,
    paths: &PluginPaths,
    client: &UsageHttpClient,
    record: &CustomChannelRecord,
    key_ref: Option<&str>,
) -> Result<ChannelQuotaRecord, String> {
    let stored_config = record
        .usage_query
        .clone()
        .ok_or_else(|| "Channel has no usage query configuration".to_string())?;
    let config =
        normalize_usage_config_for_channel(db, Some(&record.base_url), stored_config)?;
    let account_scope = if config.mode == USAGE_MODE_BUILTIN {
        builtins::account_scope_for(&config.template_id, config.access_token.as_deref())
    } else {
        false
    };
    let base_url = resolved_base_url(record, &config);
    if base_url.is_empty() {
        return Err("Channel base URL is empty".to_string());
    }
    let override_key = non_empty_trimmed(config.api_key.as_deref());
    let candidate_keys: Vec<String> = match override_key.clone() {
        Some(override_key) => vec![override_key],
        None => record.active_api_keys(),
    };
    let requested_key_ref = key_ref.map(str::trim).filter(|value| !value.is_empty());
    let replace_all_entries = requested_key_ref.is_none();

    let targets: Vec<KeyTarget> = if account_scope {
        if let Some(requested) = requested_key_ref {
            if requested != ACCOUNT_KEY_REF {
                return Err("Key reference not found for this channel".to_string());
            }
        }
        let api_key = override_key
            .clone()
            .or_else(|| candidate_keys.first().cloned());
        vec![KeyTarget::Account { api_key }]
    } else if let Some(requested) = requested_key_ref {
        let matched = candidate_keys
            .iter()
            .find(|key| key_ref_for_api_key(key) == requested)
            .cloned()
            .ok_or_else(|| "Key reference not found for this channel".to_string())?;
        vec![KeyTarget::Key { key: matched }]
    } else {
        if candidate_keys.is_empty() {
            return Err("Channel has no active API key for usage query".to_string());
        }
        candidate_keys
            .into_iter()
            .map(|key| KeyTarget::Key { key })
            .collect()
    };

    let jobs: Vec<QueryJob> = targets
        .iter()
        .map(|target| build_job(record, &config, &base_url, target, false))
        .collect();
    let results = run_jobs_bounded(client, jobs).await;
    let outcomes: Vec<KeyQueryOutcome> = results
        .into_iter()
        .map(|result| {
            let (plan, items, error) = match result.outcome {
                Ok(parsed) => (parsed.plan, parsed.items, None),
                Err(error) => (None, Vec::new(), Some(error)),
            };
            KeyQueryOutcome {
                key_ref: result.key_ref,
                key_preview: result.key_preview,
                source: result.source,
                source_plugin_id: None,
                plan,
                items,
                error,
            }
        })
        .collect();
    cache::record_query_outcomes(
        paths,
        &record.id,
        account_scope,
        outcomes,
        replace_all_entries || account_scope,
        Utc::now(),
    )
}

// ---- test / detect ----------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelUsageTestResult {
    pub ok: bool,
    pub mode: String,
    pub template_id: String,
    pub key_ref: String,
    pub key_preview: String,
    pub account_scope: bool,
    pub plan: Option<String>,
    pub items: Vec<ChannelQuotaItem>,
    pub error: Option<String>,
    pub raw_status: Option<u16>,
    pub raw_response: Option<String>,
    pub origin: Option<String>,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestCustomChannelUsageInput {
    pub channel_id: String,
    #[serde(default)]
    pub config: UsageConfigPatchInput,
    #[serde(default)]
    pub key_ref: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

async fn test_custom_channel_usage_with_client(
    db: &SqliteDbState,
    client: &UsageHttpClient,
    input: TestCustomChannelUsageInput,
) -> Result<CustomChannelUsageTestResult, String> {
    let channel_id = input.channel_id.trim().to_string();
    if channel_id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let record = custom_channels::get_custom_channel_record(db, &channel_id)?
        .ok_or_else(|| format!("Custom channel '{channel_id}' was not found"))?;
    let stored = record.usage_query.clone().unwrap_or_default();
    let merged = apply_config_patch(stored, input.config)?;
    let config = normalize_usage_config_for_channel(db, Some(&record.base_url), merged)?;
    let temporary_key = match input.api_key.as_deref() {
        Some(raw) => secret_patch_value(raw)?,
        None => None,
    };
    let account_scope = if config.mode == USAGE_MODE_BUILTIN {
        builtins::account_scope_for(&config.template_id, config.access_token.as_deref())
    } else {
        false
    };
    let base_url = resolved_base_url(&record, &config);
    if base_url.is_empty() {
        return Err("Channel base URL is empty".to_string());
    }
    let requested_key_ref = input
        .key_ref
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let override_key = non_empty_trimmed(config.api_key.as_deref());
    let candidate_keys: Vec<String> = if let Some(key) = temporary_key.clone() {
        vec![key]
    } else if let Some(key) = override_key.clone() {
        vec![key]
    } else {
        record.active_api_keys()
    };
    let target = if account_scope {
        if let Some(requested) = requested_key_ref {
            if requested != ACCOUNT_KEY_REF {
                return Err("Key reference not found for this channel".to_string());
            }
        }
        let api_key = temporary_key
            .clone()
            .or(override_key)
            .or_else(|| candidate_keys.first().cloned());
        KeyTarget::Account { api_key }
    } else {
        let key = match requested_key_ref {
            Some(requested) => candidate_keys
                .iter()
                .find(|key| key_ref_for_api_key(key) == requested)
                .cloned()
                .ok_or_else(|| "Key reference not found for this channel".to_string())?,
            None => candidate_keys
                .into_iter()
                .next()
                .ok_or_else(|| "Channel has no active API key for usage test".to_string())?,
        };
        KeyTarget::Key { key }
    };
    let job = build_job(&record, &config, &base_url, &target, true);
    let result = execute_query_job(client, job).await;
    let (ok, plan, items, error) = match result.outcome {
        Ok(parsed) => (true, parsed.plan, parsed.items, None),
        Err(error) => (false, None, Vec::new(), Some(error.message)),
    };
    Ok(CustomChannelUsageTestResult {
        ok,
        mode: config.mode,
        template_id: config.template_id,
        key_ref: result.key_ref,
        key_preview: result.key_preview,
        account_scope,
        plan,
        items,
        error,
        raw_status: result.raw_status,
        raw_response: result.raw_response,
        origin: result.origin,
        duration_ms: result.duration_ms,
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectCustomChannelUsageInput {
    pub channel_id: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

async fn detect_custom_channel_usage_with_client(
    db: &SqliteDbState,
    client: &UsageHttpClient,
    input: DetectCustomChannelUsageInput,
) -> Result<probe::DetectUsageTemplateResult, String> {
    let channel_id = input.channel_id.trim().to_string();
    if channel_id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let record = custom_channels::get_custom_channel_record(db, &channel_id)?
        .ok_or_else(|| format!("Custom channel '{channel_id}' was not found"))?;
    let stored_config = record.usage_query.clone().unwrap_or_default();
    let base_url = non_empty_trimmed(input.base_url.as_deref())
        .or_else(|| non_empty_trimmed(stored_config.base_url.as_deref()))
        .unwrap_or_else(|| record.base_url.clone());
    let temporary_key = match input.api_key.as_deref() {
        Some(raw) => secret_patch_value(raw)?,
        None => None,
    };
    let api_key = temporary_key
        .or_else(|| non_empty_trimmed(stored_config.api_key.as_deref()))
        .or_else(|| record.active_api_keys().into_iter().next());
    Ok(probe::detect_usage_template_with_client(&base_url, api_key.as_deref(), client).await)
}

// ---- save config ------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveCustomChannelUsageConfigInput {
    pub channel_id: String,
    #[serde(flatten)]
    pub patch: UsageConfigPatchInput,
}

fn save_custom_channel_usage_config(
    db: &SqliteDbState,
    input: SaveCustomChannelUsageConfigInput,
) -> Result<CustomChannelView, String> {
    let channel_id = input.channel_id.trim().to_string();
    if channel_id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let record = custom_channels::get_custom_channel_record(db, &channel_id)?
        .ok_or_else(|| format!("Custom channel '{channel_id}' was not found"))?;
    let stored = record.usage_query.clone().unwrap_or_default();
    let merged = apply_config_patch(stored, input.patch)?;
    let normalized = normalize_usage_config_for_channel(db, Some(&record.base_url), merged)?;
    custom_channels::set_custom_channel_usage_query(db, &channel_id, Some(normalized))
}

// ---- Tauri / headless commands ---------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_custom_channel_usage_templates(
) -> Result<Vec<BuiltinUsageTemplateMeta>, String> {
    Ok(builtins::list_templates())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_custom_channel_quotas(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<ChannelQuotaRecord>, String> {
    cache::list_channel_quotas(manager.paths())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_save_custom_channel_usage_config<R: crate::host::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManagerState>,
    db: State<'_, SqliteDbState>,
    input: SaveCustomChannelUsageConfigInput,
) -> Result<CustomChannelView, String> {
    let channel_id = input.channel_id.trim().to_string();
    let view = save_custom_channel_usage_config(db.inner(), input)?;
    if let Ok(Some(record)) = custom_channels::get_custom_channel_record(db.inner(), &channel_id) {
        let mut valid_keys = record.effective_api_keys();
        if let Some(extra_key) = record
            .usage_query
            .as_ref()
            .and_then(|config| config.api_key.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            valid_keys.push(extra_key.to_string());
        }
        if let Err(error) = cache::prune_channel_keys(manager.paths(), &channel_id, &valid_keys) {
            log::warn!("failed to prune custom channel quota keys: {error}");
        }
    }
    let _ = app.emit("config-changed", "custom-channels");
    let _ = app.emit("config-changed", "custom-channel-quotas");
    Ok(view)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshCustomChannelUsageInput {
    pub channel_id: String,
    #[serde(default)]
    pub key_ref: Option<String>,
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_refresh_custom_channel_usage<R: crate::host::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManagerState>,
    db: State<'_, SqliteDbState>,
    input: RefreshCustomChannelUsageInput,
) -> Result<ChannelQuotaRecord, String> {
    let channel_id = input.channel_id.trim().to_string();
    if channel_id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let record = custom_channels::get_custom_channel_record(db.inner(), &channel_id)?
        .ok_or_else(|| format!("Custom channel '{channel_id}' was not found"))?;
    let client = UsageHttpClient::from_db_with_selection(db.inner(), record.proxy.as_ref()).await?;
    let updated = refresh_channel_usage_with_client(
        db.inner(),
        manager.paths(),
        &client,
        &record,
        input.key_ref.as_deref(),
    )
    .await?;
    let _ = app.emit("config-changed", "custom-channel-quotas");
    Ok(updated)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_test_custom_channel_usage(
    manager: State<'_, PluginManagerState>,
    db: State<'_, SqliteDbState>,
    input: TestCustomChannelUsageInput,
) -> Result<CustomChannelUsageTestResult, String> {
    let channel_id = input.channel_id.trim().to_string();
    if channel_id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let record = custom_channels::get_custom_channel_record(db.inner(), &channel_id)?
        .ok_or_else(|| format!("Custom channel '{channel_id}' was not found"))?;
    let client = UsageHttpClient::from_db_with_selection(db.inner(), record.proxy.as_ref()).await?;
    let result = test_custom_channel_usage_with_client(db.inner(), &client, input).await?;
    log::debug!(
        "channel usage test channel={} template={} ok={} origin={}",
        channel_id,
        result.template_id,
        result.ok,
        result.origin.as_deref().unwrap_or("")
    );
    let _ = manager;
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_detect_custom_channel_usage(
    db: State<'_, SqliteDbState>,
    input: DetectCustomChannelUsageInput,
) -> Result<probe::DetectUsageTemplateResult, String> {
    let channel_id = input.channel_id.trim().to_string();
    if channel_id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let record = custom_channels::get_custom_channel_record(db.inner(), &channel_id)?
        .ok_or_else(|| format!("Custom channel '{channel_id}' was not found"))?;
    let client = UsageHttpClient::from_db_with_selection(db.inner(), record.proxy.as_ref()).await?;
    detect_custom_channel_usage_with_client(db.inner(), &client, input).await
}

/// Return cached snapshots filtered to channels that still exist. Used by the
/// page bridge; the desktop list command returns the cache as stored.
pub(crate) fn list_quotas_for_existing_channels(
    manager: &PluginManagerState,
) -> Result<Vec<ChannelQuotaRecord>, String> {
    let existing: HashSet<String> = custom_channels::list_custom_channel_records(manager.db())?
        .into_iter()
        .map(|record| record.id)
        .collect();
    Ok(cache::list_channel_quotas(manager.paths())?
        .into_iter()
        .filter(|record| existing.contains(&record.channel_id))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::channel_usage::types::CustomChannelUsageQueryView;
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    #[test]
    fn patch_preserves_omitted_secrets_and_supports_tri_state() {
        let stored = CustomChannelUsageQueryConfig {
            enabled: true,
            template_id: "newapi_token".to_string(),
            api_key: Some("saved-key".to_string()),
            access_token: Some("saved-token".to_string()),
            user_id: Some("7".to_string()),
            ..Default::default()
        };
        let kept = apply_config_patch(stored.clone(), UsageConfigPatchInput::default()).unwrap();
        assert_eq!(kept, stored);

        let cleared = apply_config_patch(
            stored.clone(),
            UsageConfigPatchInput {
                api_key: Some("".to_string()),
                access_token: Some("   ".to_string()),
                user_id: Some("".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(cleared.api_key.is_none());
        assert!(cleared.access_token.is_none());
        assert!(cleared.user_id.is_none());

        let replaced = apply_config_patch(
            stored.clone(),
            UsageConfigPatchInput {
                api_key: Some(" new-key ".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(replaced.api_key.as_deref(), Some("new-key"));

        let masked = apply_config_patch(
            stored,
            UsageConfigPatchInput {
                api_key: Some("***".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(masked.contains("masked credential"));
    }

    #[test]
    fn normalize_rejects_unknown_modes_templates_and_bad_path_configs() {
        let db = test_db();
        let mut config = CustomChannelUsageQueryConfig {
            mode: "script".to_string(),
            ..Default::default()
        };
        assert!(normalize_usage_config(&db, config.clone()).is_err());

        config.mode = USAGE_MODE_BUILTIN.to_string();
        config.template_id = "does-not-exist".to_string();
        assert!(normalize_usage_config(&db, config.clone()).is_err());

        config.template_id = "deepseek".to_string();
        config.timeout_secs = 1;
        config.auto_refresh_minutes = 99999;
        let normalized = normalize_usage_config(&db, config).unwrap();
        assert_eq!(normalized.timeout_secs, 2);
        assert_eq!(normalized.auto_refresh_minutes, 1440);

        let path_config = CustomChannelUsagePathConfig {
            url: "https://relay.example.com/usage/{{apiKey}}".to_string(),
            method: "FETCH".to_string(),
            headers: Default::default(),
            body: None,
            extract_expr: "data.remaining".to_string(),
        };
        let path_normalized = normalize_usage_config(
            &db,
            CustomChannelUsageQueryConfig {
                mode: USAGE_MODE_PATH.to_string(),
                path_config: Some(path_config),
                ..Default::default()
            },
        );
        assert!(path_normalized.is_err());

        let good_path = normalize_usage_config(
            &db,
            CustomChannelUsageQueryConfig {
                mode: USAGE_MODE_PATH.to_string(),
                path_config: Some(CustomChannelUsagePathConfig {
                    url: "{{baseUrl}}/usage".to_string(),
                    method: "get".to_string(),
                    headers: Default::default(),
                    body: Some("[truncated]".to_string()),
                    extract_expr: "used: data.used / data.limit %".to_string(),
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let path = good_path.path_config.unwrap();
        assert_eq!(path.method, "GET");
        assert!(good_path.enabled == false);

        let bad_expr = normalize_usage_config(
            &db,
            CustomChannelUsageQueryConfig {
                mode: USAGE_MODE_PATH.to_string(),
                path_config: Some(CustomChannelUsagePathConfig {
                    url: "{{baseUrl}}/usage".to_string(),
                    method: "GET".to_string(),
                    headers: Default::default(),
                    body: None,
                    extract_expr: "data.used /".to_string(),
                }),
                ..Default::default()
            },
        );
        assert!(bad_expr.is_err());
    }

    #[test]
    fn normalize_rejects_self_loop_and_invalid_base_url() {
        let db = test_db();
        let config = CustomChannelUsageQueryConfig {
            template_id: "deepseek".to_string(),
            base_url: Some("ftp://example.com".to_string()),
            ..Default::default()
        };
        assert!(normalize_usage_config(&db, config).is_err());
    }

    #[test]
    fn path_request_replaces_placeholders_in_url_headers_and_body() {
        let job = QueryJob {
            channel_id: "ch-1".to_string(),
            mode: USAGE_MODE_PATH.to_string(),
            template_id: String::new(),
            path_config: Some(CustomChannelUsagePathConfig {
                url: "{{baseUrl}}/usage?key={{apiKey}}&user={{userId}}".to_string(),
                method: "POST".to_string(),
                headers: std::collections::HashMap::from([
                    ("Authorization".to_string(), "Bearer {{accessToken}}".to_string()),
                    ("X-Key".to_string(), "{{apiKey}}".to_string()),
                ]),
                body: Some(r#"{"key":"{{apiKey}}","base":"{{baseUrl}}"}"#.to_string()),
                extract_expr: "data.remaining".to_string(),
            }),
            base_url: "https://relay.example.com/v1".to_string(),
            api_key: Some("sk-demo".to_string()),
            access_token: Some("tok-demo".to_string()),
            user_id: Some("42".to_string()),
            timeout_secs: 10,
            key_ref: "ref".to_string(),
            key_preview: "sk-d...emo".to_string(),
            capture_raw: false,
        };
        let spec = build_path_request(&job).unwrap();
        assert_eq!(
            spec.url,
            "https://relay.example.com/v1/usage?key=sk-demo&user=42"
        );
        assert_eq!(spec.method, "POST");
        assert!(spec
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer tok-demo"));
        assert!(spec
            .headers
            .iter()
            .any(|(name, value)| name == "X-Key" && value == "sk-demo"));
        assert!(spec
            .headers
            .iter()
            .any(|(name, value)| name == "Accept" && value == "application/json"));
        let body = String::from_utf8(spec.body.unwrap()).unwrap();
        assert!(body.contains("\"key\":\"sk-demo\""));
        assert!(body.contains("\"base\":\"https://relay.example.com/v1\""));
    }

    #[test]
    fn key_target_refs_and_previews_are_sanitized() {
        let target = KeyTarget::Key {
            key: "sk-super-secret-key-1234".to_string(),
        };
        assert_eq!(target.key_ref().len(), 16);
        assert_eq!(target.key_preview(), "sk-s...1234");
        assert!(!target.key_preview().contains("secret"));
        let account = KeyTarget::Account { api_key: None };
        assert_eq!(account.key_ref(), ACCOUNT_KEY_REF);
        assert_eq!(account.key_preview(), "");
    }

    #[test]
    fn view_serialization_never_leaks_config_secrets() {
        let config = CustomChannelUsageQueryConfig {
            enabled: true,
            template_id: "newapi_token".to_string(),
            api_key: Some("sk-override-secret-9999".to_string()),
            access_token: Some("access-token-secret-8888".to_string()),
            user_id: Some("9".to_string()),
            ..Default::default()
        };
        let view = CustomChannelUsageQueryView::from_config(&config);
        let json = serde_json::to_value(&view).unwrap();
        let text = json.to_string();
        assert!(!text.contains("sk-override-secret-9999"));
        assert!(!text.contains("access-token-secret-8888"));
        assert_eq!(json["hasOverrideApiKey"], true);
        assert_eq!(json["hasAccessToken"], true);
    }

    #[test]
    fn test_result_shape_is_camel_case_and_contains_no_secrets_by_construction() {
        let result = CustomChannelUsageTestResult {
            ok: true,
            mode: USAGE_MODE_BUILTIN.to_string(),
            template_id: "deepseek".to_string(),
            key_ref: "0123456789abcdef".to_string(),
            key_preview: "sk-d...cdef".to_string(),
            account_scope: false,
            plan: None,
            items: vec![ChannelQuotaItem::balance(
                Some("Balance".to_string()),
                1.25,
                "USD",
                None,
                None,
            )],
            error: None,
            raw_status: Some(200),
            raw_response: Some(json!({"balance_infos": []}).to_string()),
            origin: Some("https://api.deepseek.com".to_string()),
            duration_ms: 12,
        };
        let value: Value = serde_json::to_value(&result).unwrap();
        assert_eq!(value["templateId"], "deepseek");
        assert_eq!(value["rawStatus"], 200);
        assert_eq!(value["items"][0]["display"], "$1.25");
    }

    #[test]
    fn patch_preserves_stored_secret_headers_and_rejects_new_masked_headers() {
        let stored = CustomChannelUsageQueryConfig {
            mode: USAGE_MODE_PATH.to_string(),
            path_config: Some(CustomChannelUsagePathConfig {
                url: "https://relay.example.com/usage".to_string(),
                method: "GET".to_string(),
                headers: HashMap::from([
                    (
                        "Authorization".to_string(),
                        "Bearer sk-stored-secret".to_string(),
                    ),
                    ("X-Trace".to_string(), "old-trace".to_string()),
                    ("X-Remove".to_string(), "remove-me".to_string()),
                ]),
                body: None,
                extract_expr: "data.remaining".to_string(),
            }),
            ..Default::default()
        };
        let patched = apply_config_patch(
            stored.clone(),
            UsageConfigPatchInput {
                path_config: Some(CustomChannelUsagePathConfig {
                    url: "https://relay.example.com/usage".to_string(),
                    method: "GET".to_string(),
                    headers: HashMap::from([
                        // Case-insensitive match against the stored header name.
                        ("authorization".to_string(), "***".to_string()),
                        ("X-Trace".to_string(), "new-trace".to_string()),
                        ("X-Client-Key".to_string(), "new-secret".to_string()),
                    ]),
                    body: None,
                    extract_expr: "data.remaining".to_string(),
                }),
                ..Default::default()
            },
        )
        .expect("patch resolves masked stored header");
        let headers = &patched.path_config.as_ref().unwrap().headers;
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Bearer sk-stored-secret")
        );
        assert!(!headers.contains_key("authorization"));
        assert_eq!(headers.get("X-Trace").map(String::as_str), Some("new-trace"));
        assert_eq!(
            headers.get("X-Client-Key").map(String::as_str),
            Some("new-secret")
        );
        assert!(!headers.contains_key("X-Remove"));

        let new_masked = apply_config_patch(
            stored,
            UsageConfigPatchInput {
                path_config: Some(CustomChannelUsagePathConfig {
                    url: "https://relay.example.com/usage".to_string(),
                    method: "GET".to_string(),
                    headers: HashMap::from([(
                        "X-Brand-New-Key".to_string(),
                        "***".to_string(),
                    )]),
                    body: None,
                    extract_expr: "data.remaining".to_string(),
                }),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(new_masked.contains("masked credential"), "{new_masked}");
        assert!(new_masked.contains("X-Brand-New-Key"), "{new_masked}");
    }

    async fn spawn_json_server(body: &'static str, status_line: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 4096];
                    let _ = socket.read(&mut buffer).await;
                    let response = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn path_query_job(
        base_url: &str,
        headers: HashMap<String, String>,
        capture_raw: bool,
    ) -> QueryJob {
        QueryJob {
            channel_id: "ch-test".to_string(),
            mode: USAGE_MODE_PATH.to_string(),
            template_id: String::new(),
            path_config: Some(CustomChannelUsagePathConfig {
                url: format!("{base_url}/usage"),
                method: "GET".to_string(),
                headers,
                body: None,
                extract_expr: "data.total".to_string(),
            }),
            base_url: base_url.to_string(),
            api_key: Some("sk-test-key".to_string()),
            access_token: None,
            user_id: None,
            timeout_secs: 10,
            key_ref: "ref".to_string(),
            key_preview: "sk-t...key".to_string(),
            capture_raw,
        }
    }

    fn usage_test_client() -> UsageHttpClient {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client");
        UsageHttpClient::with_client_and_gateway_addrs(client, Vec::new())
    }

    #[tokio::test]
    async fn path_test_preview_redacts_echoed_custom_secret_headers() {
        let base = spawn_json_server(
            r#"{"data":{"total":5},"echo":"my-custom-hidden-value","signature":"signature-echo-value"}"#,
            "200 OK",
        )
        .await;
        let headers = HashMap::from([
            (
                "X-Client-Key".to_string(),
                "my-custom-hidden-value".to_string(),
            ),
            (
                "X-Signature".to_string(),
                "signature-echo-value".to_string(),
            ),
        ]);
        let client = usage_test_client();
        let result = execute_query_job(
            &client,
            path_query_job(&base, headers, true),
        )
        .await;
        assert!(result.outcome.is_ok(), "{:?}", result.outcome);
        let raw = result.raw_response.expect("raw response captured");
        assert!(!raw.contains("my-custom-hidden-value"), "{raw}");
        assert!(!raw.contains("signature-echo-value"), "{raw}");
        assert!(raw.contains("***"), "{raw}");
    }

    #[tokio::test]
    async fn path_error_redacts_echoed_custom_secret_headers() {
        let base = spawn_json_server(
            r#"{"error":"my-custom-hidden-value"}"#,
            "401 Unauthorized",
        )
        .await;
        let headers = HashMap::from([(
            "X-Client-Key".to_string(),
            "my-custom-hidden-value".to_string(),
        )]);
        let client = usage_test_client();
        let result = execute_query_job(
            &client,
            path_query_job(&base, headers, true),
        )
        .await;
        let error = result.outcome.expect_err("401 must fail");
        assert!(!error.message.contains("my-custom-hidden-value"), "{}", error.message);
        let raw = result.raw_response.expect("raw response captured");
        assert!(!raw.contains("my-custom-hidden-value"), "{raw}");
        assert!(raw.contains("***"), "{raw}");
    }

    #[test]
    fn normalize_rejects_path_url_targeting_gateway_self_loop() {
        use crate::coding::proxy_gateway::settings::save_settings_to_sqlite_state;
        use crate::coding::proxy_gateway::types::ProxyGatewaySettings;

        let db = test_db();
        let saved = save_settings_to_sqlite_state(
            &db,
            ProxyGatewaySettings {
                listen_host: "127.0.0.1".to_string(),
                listen_port: 41237,
                ..Default::default()
            },
        )
        .expect("save gateway settings");
        let gateway_base = format!("http://127.0.0.1:{}", saved.listen_port);
        let path_config = |url: &str| {
            Some(CustomChannelUsagePathConfig {
                url: url.to_string(),
                method: "GET".to_string(),
                headers: Default::default(),
                body: None,
                extract_expr: "data.remaining".to_string(),
            })
        };

        let direct = normalize_usage_config(
            &db,
            CustomChannelUsageQueryConfig {
                mode: USAGE_MODE_PATH.to_string(),
                path_config: path_config(&format!("{gateway_base}/usage")),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(direct.contains("cannot target"), "{direct}");

        let templated = normalize_usage_config_for_channel(
            &db,
            Some(&format!("{gateway_base}/v1")),
            CustomChannelUsageQueryConfig {
                mode: USAGE_MODE_PATH.to_string(),
                path_config: path_config("{{baseUrl}}/usage?key={{apiKey}}"),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(templated.contains("cannot target"), "{templated}");

        let external = normalize_usage_config_for_channel(
            &db,
            Some("https://relay.example.com/v1"),
            CustomChannelUsageQueryConfig {
                mode: USAGE_MODE_PATH.to_string(),
                path_config: path_config("{{baseUrl}}/usage?key={{apiKey}}"),
                ..Default::default()
            },
        );
        assert!(external.is_ok(), "{:?}", external.err());
    }
}
