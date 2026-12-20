//! `/v1/plugins/search/*` routes for the plugin web search / page read hub.
//!
//! `search` is a reserved plugin namespace: it is dispatched before the
//! generic plugin `:id` arms so `GET /v1/plugins/search` is the search
//! listing, not a plugin lookup. Every handler calls the existing
//! `plugins_*` search Tauri command; this module only validates the HTTP
//! shape strictly (no silent clamping), gates writes through `approve_write`
//! and redacts the response boundary.
//!
//! All body validation runs before `approve_write`, so a malformed request is
//! a 400 instead of a desktop approval dialog. The config patch is validated by
//! a trial merge over the current config, then re-read and merged again after
//! approval so edits that landed while the dialog was open are never rolled
//! back.

use std::collections::HashSet;

use hyper::Method;
use serde_json::{Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::routes::{approve_write, redacted};
use super::ServerContext;
use crate::plugins::search_hub::types::{
    normalize_search_config, PluginSearchConfig, PluginSearchSourceConfig,
    PluginWebFetchRequest, PluginWebSearchRequest, MAX_SOURCE_ORDER, MAX_SOURCE_TIMEOUT_SECS,
    SEARCH_MODES,
};
use crate::plugins::{commands as plugin_commands, PluginManagerState};

const CONFIG_PATCH_FIELDS: [&str; 14] = [
    "defaultMode",
    "defaultLimit",
    "fastLimit",
    "fastTimeoutSecs",
    "cacheEnabled",
    "cacheTtlSecs",
    "cacheMaxEntries",
    "mcpMaxResponseChars",
    "mcpMaxContentChars",
    "mcpMaxFetchContentChars",
    "mcpMaxQueries",
    "mcpDefaultLimit",
    "fetchOrder",
    "sources",
];
const SOURCE_CONFIG_FIELDS: [&str; 6] = [
    "sourceKey",
    "enabled",
    "fallbackOnly",
    "order",
    "timeoutSecs",
    "modes",
];
const SOURCE_PATCH_FIELDS: [&str; 5] = [
    "enabled",
    "fallbackOnly",
    "order",
    "timeoutSecs",
    "modes",
];
const SEARCH_REQUEST_FIELDS: [&str; 5] = ["queries", "mode", "channels", "limit", "noCache"];
const FETCH_REQUEST_FIELDS: [&str; 2] = ["urls", "channels"];

const MAX_QUERY_COUNT: usize = 20;
const MAX_QUERY_CHARS: usize = 4_000;
const MAX_SEARCH_LIMIT: usize = 100;
const MAX_FETCH_URLS: usize = 10;

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_search_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("search")
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    let third = segments.get(2).map(String::as_str);
    let fourth = segments.get(3).map(String::as_str);
    match (method, segments.len(), third, fourth) {
        (&Method::GET, 2, _, _) => list_searches(context).await,
        (&Method::GET, 3, Some("config"), _) => get_config(context),
        (&Method::PUT, 3, Some("config"), _) => save_config(context, body).await,
        (&Method::PUT, 4, Some("sources"), Some(source_key)) => {
            set_source(context, source_key, body).await
        }
        (&Method::DELETE, 3, Some("cache"), _) => clear_cache(context, body).await,
        (&Method::POST, 3, Some("query"), _) => run_query(context, body).await,
        (&Method::POST, 3, Some("fetch"), _) => run_fetch(context, body).await,
        _ => Err(search_route_error(method, segments)),
    }
}

// ---- Handlers ---------------------------------------------------------------

async fn list_searches(context: &ServerContext) -> ApiResult<Value> {
    let listing = plugin_commands::plugins_list_searches(
        context.app.clone(),
        manager_state(context),
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(listing)?))
}

fn get_config(context: &ServerContext) -> ApiResult<Value> {
    let config = plugin_commands::plugins_get_search_config(manager_state(context))
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(config)?))
}

async fn save_config(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let patch = parse_search_config_patch(body)?;
    // Trial merge over the current config: nothing reaches the approval dialog
    // unless the merged result passes the shared normalizer.
    let current = plugin_commands::plugins_get_search_config(manager_state(context))
        .map_err(ApiError::from)?;
    let mut trial = current;
    patch.apply_to(&mut trial);
    normalize_search_config(&trial).map_err(ApiError::bad_request)?;

    approve_write(
        context,
        RiskLevel::L1,
        "plugin.search.save_config",
        "Update plugin web search aggregation config",
        None,
        false,
    )
    .await?;

    // Re-read after the dialog closes so a concurrent edit is merged instead of
    // being rolled back by the pre-approval snapshot.
    let latest = plugin_commands::plugins_get_search_config(manager_state(context))
        .map_err(ApiError::from)?;
    let mut merged = latest;
    patch.apply_to(&mut merged);
    let saved = plugin_commands::plugins_save_search_config(manager_state(context), merged)
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

async fn set_source(context: &ServerContext, raw_source_key: &str, body: &Value) -> ApiResult<Value> {
    let source_key = validate_source_key(raw_source_key)?;
    let patch = parse_search_source_patch(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.search.set_source",
        format!("Update search source '{source_key}'"),
        Some(source_key.clone()),
        false,
    )
    .await?;

    let mut config = plugin_commands::plugins_get_search_config(manager_state(context))
        .map_err(ApiError::from)?;
    let index = match find_source_index(&config.sources, &source_key) {
        Some(index) => index,
        None => {
            let discovered = discover_source_baseline(context, &config, &source_key).await;
            let baseline = new_source_config(&config, &source_key, discovered);
            config.sources.push(baseline);
            config.sources.len() - 1
        }
    };
    patch.apply_to(&mut config.sources[index]);
    config.sources[index].source_key = source_key.clone();

    let saved = plugin_commands::plugins_save_search_config(manager_state(context), config)
        .map_err(ApiError::from)?;
    let updated = saved
        .sources
        .iter()
        .find(|source| source.source_key == source_key)
        .ok_or_else(|| {
            ApiError::internal(format!("Saved search source '{source_key}' was not found"))
        })?;
    Ok(redacted(serde_json::to_value(updated)?))
}

async fn discover_source_baseline(
    context: &ServerContext,
    config: &PluginSearchConfig,
    source_key: &str,
) -> Option<PluginSearchSourceConfig> {
    let manager = manager_state(context).inner().clone();
    let discovered = crate::plugins::search_hub::discover_sources(&manager, config)
        .await
        .ok()?;
    discovered
        .into_iter()
        .find(|source| source.source_key == source_key)
        .map(|source| PluginSearchSourceConfig {
            source_key: source.source_key,
            enabled: source.enabled,
            fallback_only: source.fallback_only,
            order: source.order,
            timeout_secs: source.timeout_secs,
            modes: source.modes,
        })
}

async fn clear_cache(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    require_empty_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.search.clear_cache",
        "Clear the plugin web search query cache",
        None,
        false,
    )
    .await?;
    let result = plugin_commands::plugins_clear_search_cache(manager_state(context))
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

async fn run_query(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_web_search_request(body)?;
    let state = manager_state(context);
    let response = plugin_commands::plugins_run_web_search(state, request)
        .await
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(response)?))
}

async fn run_fetch(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_web_fetch_request(body)?;
    let state = manager_state(context);
    let response = plugin_commands::plugins_run_web_fetch(state, request)
        .await
        .map_err(fetch_command_error)?;
    Ok(redacted(serde_json::to_value(response)?))
}

/// `plugins_run_web_fetch` only returns `Err` for caller-supplied URLs that
/// fail validation, DNS resolution or the SSRF public-address guard; per-page
/// plugin failures live in the 200 payload. Surface those rejections as 400 so
/// an Agent sees `bad_request` instead of a retryable `internal_error`.
fn fetch_command_error(error: String) -> ApiError {
    const CALLER_ERROR_PREFIXES: [&str; 6] = [
        "Blocked URL '",
        "Host '",
        "Invalid URL '",
        "Unsupported URL '",
        "Could not resolve '",
        "DNS lookup for '",
    ];
    if error == "At least one URL is required"
        || error.starts_with("At most ")
        || CALLER_ERROR_PREFIXES
            .iter()
            .any(|prefix| error.starts_with(prefix))
    {
        ApiError::bad_request(error)
    } else {
        ApiError::from(error)
    }
}

// ---- Config / source patch parsing -----------------------------------------

#[derive(Clone, Debug, Default)]
struct SearchConfigPatch {
    default_mode: Option<String>,
    default_limit: Option<usize>,
    fast_limit: Option<usize>,
    fast_timeout_secs: Option<u64>,
    cache_enabled: Option<bool>,
    cache_ttl_secs: Option<u64>,
    cache_max_entries: Option<usize>,
    mcp_max_response_chars: Option<usize>,
    mcp_max_content_chars: Option<usize>,
    mcp_max_fetch_content_chars: Option<usize>,
    mcp_max_queries: Option<usize>,
    mcp_default_limit: Option<usize>,
    fetch_order: Option<Vec<String>>,
    sources: Option<Vec<PluginSearchSourceConfig>>,
}

impl SearchConfigPatch {
    fn apply_to(&self, config: &mut PluginSearchConfig) {
        if let Some(value) = &self.default_mode {
            config.default_mode = value.clone();
        }
        if let Some(value) = self.default_limit {
            config.default_limit = value;
        }
        if let Some(value) = self.fast_limit {
            config.fast_limit = value;
        }
        if let Some(value) = self.fast_timeout_secs {
            config.fast_timeout_secs = value;
        }
        if let Some(value) = self.cache_enabled {
            config.cache_enabled = value;
        }
        if let Some(value) = self.cache_ttl_secs {
            config.cache_ttl_secs = value;
        }
        if let Some(value) = self.cache_max_entries {
            config.cache_max_entries = value;
        }
        if let Some(value) = self.mcp_max_response_chars {
            config.mcp_max_response_chars = value;
        }
        if let Some(value) = self.mcp_max_content_chars {
            config.mcp_max_content_chars = value;
        }
        if let Some(value) = self.mcp_max_fetch_content_chars {
            config.mcp_max_fetch_content_chars = value;
        }
        if let Some(value) = self.mcp_max_queries {
            config.mcp_max_queries = value;
        }
        if let Some(value) = self.mcp_default_limit {
            config.mcp_default_limit = value;
        }
        if let Some(value) = &self.fetch_order {
            config.fetch_order = value.clone();
        }
        if let Some(value) = &self.sources {
            config.sources = value.clone();
        }
    }
}

#[derive(Clone, Debug, Default)]
struct SearchSourcePatch {
    enabled: Option<bool>,
    fallback_only: Option<bool>,
    order: Option<usize>,
    timeout_secs: Option<u64>,
    modes: Option<Vec<String>>,
}

impl SearchSourcePatch {
    fn apply_to(&self, source: &mut PluginSearchSourceConfig) {
        if let Some(value) = self.enabled {
            source.enabled = value;
        }
        if let Some(value) = self.fallback_only {
            source.fallback_only = value;
        }
        if let Some(value) = self.order {
            source.order = value;
        }
        if let Some(value) = self.timeout_secs {
            source.timeout_secs = value;
        }
        if let Some(value) = &self.modes {
            source.modes = value.clone();
        }
    }
}

fn parse_search_config_patch(body: &Value) -> ApiResult<SearchConfigPatch> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one search config field",
        ));
    }
    reject_unknown_fields(object, &CONFIG_PATCH_FIELDS, "search config")?;
    let mut patch = SearchConfigPatch::default();
    for (key, value) in object {
        match key.as_str() {
            "defaultMode" => {
                let raw = value
                    .as_str()
                    .ok_or_else(|| ApiError::bad_request("'defaultMode' must be a string"))?;
                patch.default_mode = Some(parse_search_mode(raw, "defaultMode")?);
            }
            "defaultLimit" => {
                patch.default_limit = Some(parse_usize_range(value, "defaultLimit", 1, 100)?);
            }
            "fastLimit" => {
                patch.fast_limit = Some(parse_usize_range(value, "fastLimit", 1, 100)?);
            }
            "fastTimeoutSecs" => {
                patch.fast_timeout_secs = Some(parse_u64_range(value, "fastTimeoutSecs", 1, 60)?);
            }
            "cacheEnabled" => {
                patch.cache_enabled = Some(parse_bool(value, "cacheEnabled")?);
            }
            "cacheTtlSecs" => {
                patch.cache_ttl_secs = Some(parse_u64_range(value, "cacheTtlSecs", 0, 86_400)?);
            }
            "cacheMaxEntries" => {
                patch.cache_max_entries =
                    Some(parse_usize_range(value, "cacheMaxEntries", 1, 10_000)?);
            }
            "mcpMaxResponseChars" => {
                patch.mcp_max_response_chars = Some(parse_usize_range(
                    value,
                    "mcpMaxResponseChars",
                    1_000,
                    500_000,
                )?);
            }
            "mcpMaxContentChars" => {
                patch.mcp_max_content_chars =
                    Some(parse_usize_range(value, "mcpMaxContentChars", 100, 100_000)?);
            }
            "mcpMaxFetchContentChars" => {
                patch.mcp_max_fetch_content_chars = Some(parse_usize_range(
                    value,
                    "mcpMaxFetchContentChars",
                    100,
                    100_000,
                )?);
            }
            "mcpMaxQueries" => {
                patch.mcp_max_queries = Some(parse_usize_range(value, "mcpMaxQueries", 1, 10)?);
            }
            "mcpDefaultLimit" => {
                patch.mcp_default_limit = Some(parse_usize_range(value, "mcpDefaultLimit", 1, 100)?);
            }
            "fetchOrder" => {
                patch.fetch_order = Some(parse_fetch_order(value)?);
            }
            "sources" => {
                patch.sources = Some(parse_search_sources(value)?);
            }
            _ => {}
        }
    }
    Ok(patch)
}

fn parse_search_sources(value: &Value) -> ApiResult<Vec<PluginSearchSourceConfig>> {
    let items = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request("'sources' must be an array of objects"))?;
    let mut sources = Vec::with_capacity(items.len());
    let mut seen = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let object = item
            .as_object()
            .ok_or_else(|| ApiError::bad_request(format!("'sources[{index}]' must be an object")))?;
        reject_unknown_fields(
            object,
            &SOURCE_CONFIG_FIELDS,
            &format!("search source (sources[{index}])"),
        )?;
        let raw_key = object
            .get("sourceKey")
            .ok_or_else(|| {
                ApiError::bad_request(format!("'sources[{index}].sourceKey' is required"))
            })?
            .as_str()
            .ok_or_else(|| {
                ApiError::bad_request(format!("'sources[{index}].sourceKey' must be a string"))
            })?;
        let source_key = validate_source_key(raw_key)?;
        let mut source = PluginSearchSourceConfig {
            source_key: source_key.clone(),
            ..PluginSearchSourceConfig::default()
        };
        if let Some(value) = object.get("enabled") {
            source.enabled = parse_bool(value, &format!("sources[{index}].enabled"))?;
        }
        if let Some(value) = object.get("fallbackOnly") {
            source.fallback_only = parse_bool(value, &format!("sources[{index}].fallbackOnly"))?;
        }
        if let Some(value) = object.get("order") {
            source.order = parse_usize_range(
                value,
                &format!("sources[{index}].order"),
                0,
                MAX_SOURCE_ORDER,
            )?;
        }
        if let Some(value) = object.get("timeoutSecs") {
            source.timeout_secs = parse_u64_range(
                value,
                &format!("sources[{index}].timeoutSecs"),
                1,
                MAX_SOURCE_TIMEOUT_SECS,
            )?;
        }
        if let Some(value) = object.get("modes") {
            source.modes = parse_source_modes(value, &format!("sources[{index}].modes"))?;
        }
        if !seen.insert(source_key.clone()) {
            return Err(ApiError::bad_request(format!(
                "Duplicate sourceKey '{source_key}'"
            )));
        }
        sources.push(source);
    }
    Ok(sources)
}

fn parse_search_source_patch(body: &Value) -> ApiResult<SearchSourcePatch> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'enabled', 'fallbackOnly', 'order', 'timeoutSecs' or 'modes'",
        ));
    }
    reject_unknown_fields(object, &SOURCE_PATCH_FIELDS, "search source")?;
    let mut patch = SearchSourcePatch::default();
    for (key, value) in object {
        match key.as_str() {
            "enabled" => patch.enabled = Some(parse_bool(value, "enabled")?),
            "fallbackOnly" => patch.fallback_only = Some(parse_bool(value, "fallbackOnly")?),
            "order" => patch.order = Some(parse_usize_range(value, "order", 0, MAX_SOURCE_ORDER)?),
            "timeoutSecs" => {
                patch.timeout_secs =
                    Some(parse_u64_range(value, "timeoutSecs", 1, MAX_SOURCE_TIMEOUT_SECS)?);
            }
            "modes" => patch.modes = Some(parse_source_modes(value, "modes")?),
            _ => {}
        }
    }
    Ok(patch)
}

fn parse_fetch_order(value: &Value) -> ApiResult<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request("'fetchOrder' must be an array of non-empty strings"))?;
    let mut order: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let raw = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'fetchOrder' entries must be non-empty strings"))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ApiError::bad_request(
                "'fetchOrder' entries must not be empty",
            ));
        }
        if !order.iter().any(|existing| existing == trimmed) {
            order.push(trimmed.to_string());
        }
    }
    Ok(order)
}

fn parse_source_modes(value: &Value, field: &str) -> ApiResult<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request(format!("'{field}' must be an array of strings")))?;
    let mut modes: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let raw = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request(format!("'{field}' entries must be strings")))?;
        let mode = raw.trim().to_ascii_lowercase();
        if !SEARCH_MODES.contains(&mode.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Invalid mode '{raw}' in '{field}': expected fast, balanced or full"
            )));
        }
        if !modes.contains(&mode) {
            modes.push(mode);
        }
    }
    Ok(modes)
}

fn parse_search_mode(raw: &str, field: &str) -> ApiResult<String> {
    let mode = raw.trim().to_ascii_lowercase();
    if SEARCH_MODES.contains(&mode.as_str()) {
        Ok(mode)
    } else {
        Err(ApiError::bad_request(format!(
            "Invalid '{field}' value '{raw}': expected fast, balanced or full"
        )))
    }
}

fn validate_source_key(raw: &str) -> ApiResult<String> {
    let trimmed = raw.trim();
    let valid = trimmed
        .split_once(':')
        .is_some_and(|(plugin_id, search_id)| {
            !plugin_id.trim().is_empty() && !search_id.trim().is_empty()
        });
    if !valid {
        return Err(ApiError::bad_request(format!(
            "Invalid sourceKey '{raw}': expected <pluginId>:<searchId>"
        )));
    }
    Ok(trimmed.to_string())
}

fn find_source_index(sources: &[PluginSearchSourceConfig], source_key: &str) -> Option<usize> {
    sources
        .iter()
        .position(|source| source.source_key.trim() == source_key)
}

/// Baseline for a source that has no persisted override yet: the discovered
/// source (when discovery succeeds) or defaults placed after the highest saved
/// order.
fn new_source_config(
    config: &PluginSearchConfig,
    source_key: &str,
    discovered: Option<PluginSearchSourceConfig>,
) -> PluginSearchSourceConfig {
    discovered.unwrap_or_else(|| {
        let next_new_order = config
            .sources
            .iter()
            .map(|source| source.order)
            .max()
            .map(|order| order.saturating_add(1))
            .unwrap_or(0);
        PluginSearchSourceConfig {
            source_key: source_key.to_string(),
            order: next_new_order,
            ..PluginSearchSourceConfig::default()
        }
    })
}

// ---- Web search / fetch request parsing ------------------------------------

fn parse_web_search_request(body: &Value) -> ApiResult<PluginWebSearchRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &SEARCH_REQUEST_FIELDS, "web search")?;
    let queries = parse_queries(object.get("queries"))?;
    let mode = match object.get("mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(parse_search_mode(raw, "mode")?),
        Some(_) => return Err(ApiError::bad_request("'mode' must be a string or null")),
    };
    let channels = parse_optional_channels(object.get("channels"))?;
    let limit = match object.get("limit") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_usize_range(value, "limit", 1, MAX_SEARCH_LIMIT)?),
    };
    let no_cache = match object.get("noCache") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(ApiError::bad_request("'noCache' must be a boolean or null")),
    };
    Ok(PluginWebSearchRequest {
        queries,
        mode,
        channels,
        limit,
        no_cache,
    })
}

fn parse_queries(value: Option<&Value>) -> ApiResult<Vec<String>> {
    let items = match value {
        Some(Value::Array(items)) => items,
        _ => {
            return Err(ApiError::bad_request(
                "'queries' must be a non-empty array of strings",
            ))
        }
    };
    if items.is_empty() || items.len() > MAX_QUERY_COUNT {
        return Err(ApiError::bad_request(format!(
            "'queries' must contain between 1 and {MAX_QUERY_COUNT} entries"
        )));
    }
    let mut queries = Vec::with_capacity(items.len());
    for item in items {
        let raw = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'queries' entries must be strings"))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ApiError::bad_request("'queries' entries must not be empty"));
        }
        if trimmed.chars().count() > MAX_QUERY_CHARS {
            return Err(ApiError::bad_request(format!(
                "'queries' entries must be at most {MAX_QUERY_CHARS} characters"
            )));
        }
        queries.push(trimmed.to_string());
    }
    Ok(queries)
}

fn parse_optional_channels(value: Option<&Value>) -> ApiResult<Option<Vec<String>>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut channels = Vec::with_capacity(items.len());
            for item in items {
                let raw = item.as_str().ok_or_else(|| {
                    ApiError::bad_request("'channels' entries must be non-empty strings")
                })?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(ApiError::bad_request(
                        "'channels' entries must not be empty",
                    ));
                }
                channels.push(trimmed.to_string());
            }
            Ok(Some(channels))
        }
        Some(_) => Err(ApiError::bad_request(
            "'channels' must be an array of strings or null",
        )),
    }
}

fn parse_web_fetch_request(body: &Value) -> ApiResult<PluginWebFetchRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &FETCH_REQUEST_FIELDS, "web fetch")?;
    let urls = parse_fetch_urls(object.get("urls"))?;
    let channels = parse_optional_channels(object.get("channels"))?;
    Ok(PluginWebFetchRequest { urls, channels })
}

fn parse_fetch_urls(value: Option<&Value>) -> ApiResult<Vec<String>> {
    let items = match value {
        Some(Value::Array(items)) => items,
        _ => {
            return Err(ApiError::bad_request(
                "'urls' must be a non-empty array of strings",
            ))
        }
    };
    if items.is_empty() || items.len() > MAX_FETCH_URLS {
        return Err(ApiError::bad_request(format!(
            "'urls' must contain between 1 and {MAX_FETCH_URLS} entries"
        )));
    }
    let mut urls = Vec::with_capacity(items.len());
    for item in items {
        let raw = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'urls' entries must be strings"))?;
        let trimmed = raw.trim();
        crate::plugins::search_hub::validate_fetch_url(trimmed).map_err(ApiError::bad_request)?;
        urls.push(trimmed.to_string());
    }
    Ok(urls)
}

// ---- Shared parsing helpers -------------------------------------------------

fn require_empty_body(body: &Value) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(object) if object.is_empty() => Ok(()),
        _ => Err(ApiError::bad_request(
            "Request body must be empty or an empty JSON object '{}'",
        )),
    }
}

fn require_object(body: &Value) -> ApiResult<&Map<String, Value>> {
    body.as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))
}

fn reject_unknown_fields(
    object: &Map<String, Value>,
    allowed: &[&str],
    what: &str,
) -> ApiResult<()> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown {what} field '{key}'"
            )));
        }
    }
    Ok(())
}

fn parse_bool(value: &Value, key: &str) -> ApiResult<bool> {
    value
        .as_bool()
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' must be a boolean")))
}

fn parse_u64_range(value: &Value, key: &str, min: u64, max: u64) -> ApiResult<u64> {
    let number = value.as_u64().ok_or_else(|| {
        ApiError::bad_request(format!("'{key}' must be an integer between {min} and {max}"))
    })?;
    if number < min || number > max {
        return Err(ApiError::bad_request(format!(
            "'{key}' must be between {min} and {max}"
        )));
    }
    Ok(number)
}

fn parse_usize_range(value: &Value, key: &str, min: usize, max: usize) -> ApiResult<usize> {
    let number = value.as_u64().ok_or_else(|| {
        ApiError::bad_request(format!("'{key}' must be an integer between {min} and {max}"))
    })?;
    if number < min as u64 || number > max as u64 {
        return Err(ApiError::bad_request(format!(
            "'{key}' must be between {min} and {max}"
        )));
    }
    Ok(number as usize)
}

fn is_known_search_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["plugins", "search"]
            | ["plugins", "search", "config"]
            | ["plugins", "search", "cache"]
            | ["plugins", "search", "query"]
            | ["plugins", "search", "fetch"]
            | ["plugins", "search", "sources", _]
    )
}

fn search_route_error(method: &Method, segments: &[String]) -> ApiError {
    if is_known_search_path(segments) {
        ApiError::new(
            405,
            "method_not_allowed",
            format!(
                "Method {method} is not allowed on '/{}'",
                segments.join("/")
            ),
        )
    } else {
        ApiError::not_found(format!("Unknown plugin route '/{}'", segments.join("/")))
    }
}

fn manager_state(context: &ServerContext) -> crate::host::State<'_, PluginManagerState> {
    context.app.state::<PluginManagerState>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use serde_json::json;

    use crate::control_api::approval::{decide, ApprovalDecision};
    use crate::control_api::settings::ControlApiApprovalMode;
    use crate::db::SqliteDbState;
    use crate::plugins::search_hub::types::{
        all_search_modes, PluginSearchListingView, PluginSearchSourceView,
        PluginWebSearchQueryResult,
    };
    use crate::plugins::{store, PluginManager};

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn the_search_namespace_is_reserved_before_plugin_ids() {
        for parts in [
            vec!["plugins", "search"],
            vec!["plugins", "search", "config"],
            vec!["plugins", "search", "cache"],
            vec!["plugins", "search", "query"],
            vec!["plugins", "search", "fetch"],
            vec!["plugins", "search", "sources", "demo:web"],
        ] {
            assert!(is_search_route(&segments(&parts)), "{parts:?}");
        }
        assert!(!is_search_route(&segments(&["plugins", "search-x"])));
        assert!(!is_search_route(&segments(&["plugins"])));
        assert!(!is_search_route(&segments(&["readers", "search"])));
    }

    #[test]
    fn known_search_paths_get_405_and_unknown_leaves_get_404() {
        let method = Method::PATCH;
        for parts in [
            vec!["plugins", "search"],
            vec!["plugins", "search", "config"],
            vec!["plugins", "search", "cache"],
            vec!["plugins", "search", "query"],
            vec!["plugins", "search", "fetch"],
            vec!["plugins", "search", "sources", "demo:web"],
        ] {
            let error = search_route_error(&method, &segments(&parts));
            assert_eq!(error.status, 405, "{parts:?}");
            assert_eq!(error.code, "method_not_allowed");
        }
        for parts in [
            vec!["plugins", "search", "sources"],
            vec!["plugins", "search", "unknown"],
            vec!["plugins", "search", "config", "extra"],
            vec!["plugins", "search", "cache", "extra"],
            vec!["plugins", "search", "sources", "demo:web", "extra"],
        ] {
            let error = search_route_error(&method, &segments(&parts));
            assert_eq!(error.status, 404, "{parts:?}");
            assert_eq!(error.code, "not_found");
        }
    }

    #[test]
    fn config_defaults_are_read_when_nothing_was_saved() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        assert_eq!(
            store::get_search_config(&db).unwrap(),
            PluginSearchConfig::default()
        );
        assert_eq!(PluginSearchConfig::default().default_mode, "balanced");
    }

    #[test]
    fn config_patch_accepts_partial_updates_and_full_array_replacements() {
        let base = PluginSearchConfig::default();
        let patch = parse_search_config_patch(&json!({
            "defaultMode": " Full ",
            "fastLimit": 25,
            "cacheEnabled": false,
        }))
        .unwrap();
        let mut merged = base.clone();
        patch.apply_to(&mut merged);
        assert_eq!(merged.default_mode, "full");
        assert_eq!(merged.fast_limit, 25);
        assert!(!merged.cache_enabled);
        // Fields omitted from the patch keep their stored values.
        assert_eq!(merged.default_limit, base.default_limit);
        assert_eq!(merged.mcp_max_queries, base.mcp_max_queries);
        normalize_search_config(&merged).unwrap();

        // `sources` and `fetchOrder` replace the whole arrays.
        let patch = parse_search_config_patch(&json!({
            "fetchOrder": [" demo:reader ", "demo:reader", "builtin:search-x:github"],
            "sources": [
                {
                    "sourceKey": "builtin:search-x:grok",
                    "enabled": false,
                    "fallbackOnly": true,
                    "order": 12,
                    "timeoutSecs": 30,
                    "modes": ["FAST", "fast", "balanced"]
                },
                { "sourceKey": " demo:web " }
            ]
        }))
        .unwrap();
        let mut merged = base.clone();
        patch.apply_to(&mut merged);
        assert_eq!(
            merged.fetch_order,
            vec!["demo:reader".to_string(), "builtin:search-x:github".to_string()]
        );
        assert_eq!(merged.sources.len(), 2);
        assert_eq!(merged.sources[0].source_key, "builtin:search-x:grok");
        assert!(!merged.sources[0].enabled);
        assert!(merged.sources[0].fallback_only);
        assert_eq!(merged.sources[0].order, 12);
        assert_eq!(merged.sources[0].timeout_secs, 30);
        assert_eq!(
            merged.sources[0].modes,
            vec!["fast".to_string(), "balanced".to_string()]
        );
        assert_eq!(
            merged.sources[1],
            PluginSearchSourceConfig {
                source_key: "demo:web".to_string(),
                ..PluginSearchSourceConfig::default()
            }
        );

        // Empty arrays clear both lists and remain valid.
        let patch = parse_search_config_patch(&json!({
            "fetchOrder": [],
            "sources": [{ "sourceKey": "demo:web", "modes": [] }]
        }))
        .unwrap();
        let mut merged = base;
        patch.apply_to(&mut merged);
        assert!(merged.fetch_order.is_empty());
        assert_eq!(merged.sources.len(), 1);
        assert!(merged.sources[0].modes.is_empty());
        normalize_search_config(&merged).unwrap();
    }

    #[test]
    fn config_patch_rejects_unknown_empty_and_mistyped_fields() {
        for body in [
            json!([]),
            json!("patch"),
            json!({}),
            json!({ "unknown": true }),
            json!({ "defaultMode": "turbo" }),
            json!({ "defaultMode": 1 }),
            json!({ "defaultMode": null }),
            json!({ "cacheEnabled": "yes" }),
            json!({ "cacheEnabled": 1 }),
            json!({ "cacheTtlSecs": null }),
            json!({ "fetchOrder": "demo:reader" }),
            json!({ "fetchOrder": [42] }),
            json!({ "fetchOrder": [""] }),
            json!({ "fetchOrder": ["   "] }),
            json!({ "sources": "demo:web" }),
            json!({ "sources": [42] }),
            json!({ "sources": [{}] }),
            json!({ "sources": [{ "sourceKey": 42 }] }),
        ] {
            let error = parse_search_config_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn config_patch_rejects_out_of_range_numbers_without_clamping() {
        for body in [
            json!({ "defaultLimit": 0 }),
            json!({ "defaultLimit": 101 }),
            json!({ "defaultLimit": -1 }),
            json!({ "defaultLimit": 1.5 }),
            json!({ "defaultLimit": "20" }),
            json!({ "fastLimit": 0 }),
            json!({ "fastLimit": 101 }),
            json!({ "fastTimeoutSecs": 0 }),
            json!({ "fastTimeoutSecs": 61 }),
            json!({ "cacheTtlSecs": 86_401 }),
            json!({ "cacheTtlSecs": -1 }),
            json!({ "cacheMaxEntries": 0 }),
            json!({ "cacheMaxEntries": 10_001 }),
            json!({ "mcpMaxResponseChars": 999 }),
            json!({ "mcpMaxResponseChars": 500_001 }),
            json!({ "mcpMaxContentChars": 99 }),
            json!({ "mcpMaxContentChars": 100_001 }),
            json!({ "mcpMaxFetchContentChars": 99 }),
            json!({ "mcpMaxFetchContentChars": 100_001 }),
            json!({ "mcpMaxQueries": 0 }),
            json!({ "mcpMaxQueries": 11 }),
            json!({ "mcpDefaultLimit": 0 }),
            json!({ "mcpDefaultLimit": 101 }),
        ] {
            let error = parse_search_config_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }

        // Boundary values are accepted.
        let patch = parse_search_config_patch(&json!({
            "defaultLimit": 1,
            "fastLimit": 100,
            "fastTimeoutSecs": 60,
            "cacheTtlSecs": 0,
            "cacheMaxEntries": 10_000,
            "mcpMaxResponseChars": 500_000,
            "mcpMaxContentChars": 100,
            "mcpMaxFetchContentChars": 100_000,
            "mcpMaxQueries": 10,
            "mcpDefaultLimit": 1,
        }))
        .unwrap();
        patch.apply_to(&mut PluginSearchConfig::default());
    }

    #[test]
    fn config_patch_rejects_bad_source_entries_and_duplicates() {
        for body in [
            json!({ "sources": [{ "sourceKey": "no-colon" }] }),
            json!({ "sources": [{ "sourceKey": "demo:" }] }),
            json!({ "sources": [{ "sourceKey": ":web" }] }),
            json!({ "sources": [{ "sourceKey": " : " }] }),
            json!({ "sources": [{ "sourceKey": "   " }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "unknown": 1 }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "enabled": "yes" }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "fallbackOnly": 1 }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "order": 100_001 }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "order": -1 }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "timeoutSecs": 0 }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "timeoutSecs": 121 }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "modes": "fast" }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "modes": ["warp"] }] }),
            json!({ "sources": [{ "sourceKey": "demo:web", "modes": [42] }] }),
            json!({ "sources": [
                { "sourceKey": "demo:web" },
                { "sourceKey": " demo:web " }
            ] }),
        ] {
            let error = parse_search_config_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn config_patch_applies_to_the_latest_config_after_approval_reread() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let base = PluginSearchConfig::default();
        store::save_search_config(&db, &base).unwrap();

        let patch = parse_search_config_patch(&json!({ "fastLimit": 7 })).unwrap();
        // Pre-approval trial merge validates.
        let mut trial = store::get_search_config(&db).unwrap();
        patch.apply_to(&mut trial);
        normalize_search_config(&trial).unwrap();

        // A concurrent edit lands while the approval dialog is open.
        let concurrent = PluginSearchConfig {
            default_limit: 42,
            ..PluginSearchConfig::default()
        };
        store::save_search_config(&db, &concurrent).unwrap();

        // The post-approval save re-reads and only applies the same patch.
        let mut latest = store::get_search_config(&db).unwrap();
        patch.apply_to(&mut latest);
        let saved = store::save_search_config(&db, &latest).unwrap();
        assert_eq!(saved.fast_limit, 7);
        assert_eq!(saved.default_limit, 42);
    }

    #[test]
    fn source_key_validation_accepts_multiple_colons() {
        assert_eq!(
            validate_source_key(" builtin:search-x:grok ").unwrap(),
            "builtin:search-x:grok"
        );
        assert_eq!(validate_source_key("demo:web").unwrap(), "demo:web");
        for raw in ["demo", "demo:", ":web", " : ", "", "   "] {
            let error = validate_source_key(raw).unwrap_err();
            assert_eq!(error.status, 400, "{raw:?}");
        }
    }

    #[test]
    fn source_patch_parses_documented_fields_and_rejects_bad_bodies() {
        let patch = parse_search_source_patch(&json!({
            "enabled": false,
            "fallbackOnly": true,
            "order": 5,
            "timeoutSecs": 20,
            "modes": [" FULL ", "full", "fast"],
        }))
        .unwrap();
        let mut source = PluginSearchSourceConfig::default();
        patch.apply_to(&mut source);
        assert!(!source.enabled);
        assert!(source.fallback_only);
        assert_eq!(source.order, 5);
        assert_eq!(source.timeout_secs, 20);
        assert_eq!(source.modes, vec!["full".to_string(), "fast".to_string()]);

        let patch = parse_search_source_patch(&json!({ "modes": [] })).unwrap();
        let mut source = PluginSearchSourceConfig::default();
        patch.apply_to(&mut source);
        assert!(source.modes.is_empty());

        for body in [
            json!([]),
            json!({}),
            json!({ "unknown": 1 }),
            json!({ "enabled": "yes" }),
            json!({ "fallbackOnly": 1 }),
            json!({ "order": 100_001 }),
            json!({ "timeoutSecs": 0 }),
            json!({ "timeoutSecs": 121 }),
            json!({ "modes": ["warp"] }),
            json!({ "modes": [1] }),
            json!({ "modes": "fast" }),
        ] {
            let error = parse_search_source_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn source_baseline_prefers_discovered_defaults_and_saturates_order() {
        let config = PluginSearchConfig {
            sources: vec![PluginSearchSourceConfig {
                source_key: "demo:a".to_string(),
                order: 7,
                ..PluginSearchSourceConfig::default()
            }],
            ..PluginSearchConfig::default()
        };
        let discovered = PluginSearchSourceConfig {
            source_key: "builtin:search-x:grok".to_string(),
            enabled: false,
            fallback_only: true,
            order: 4,
            timeout_secs: 30,
            modes: vec!["fast".to_string()],
        };
        assert_eq!(
            new_source_config(&config, "builtin:search-x:grok", Some(discovered.clone())),
            discovered
        );

        let fallback = new_source_config(&config, "builtin:search-x:grok", None);
        assert_eq!(
            fallback,
            PluginSearchSourceConfig {
                source_key: "builtin:search-x:grok".to_string(),
                order: 8,
                ..PluginSearchSourceConfig::default()
            }
        );

        let maxed = PluginSearchConfig {
            sources: vec![PluginSearchSourceConfig {
                source_key: "demo:a".to_string(),
                order: usize::MAX,
                ..PluginSearchSourceConfig::default()
            }],
            ..PluginSearchConfig::default()
        };
        assert_eq!(new_source_config(&maxed, "demo:b", None).order, usize::MAX);
    }

    #[test]
    fn clear_cache_body_must_be_empty_or_null() {
        assert!(require_empty_body(&Value::Null).is_ok());
        assert!(require_empty_body(&json!({})).is_ok());
        for body in [
            json!([]),
            json!({ "all": true }),
            json!("x"),
            json!(true),
            json!(1),
        ] {
            assert_eq!(require_empty_body(&body).unwrap_err().status, 400, "{body}");
        }
    }

    #[test]
    fn web_search_request_parsing_is_strict() {
        let request = parse_web_search_request(&json!({
            "queries": [" rust ", "tauri"],
            "mode": " FAST ",
            "channels": [" builtin:search-x:grok ", "demo:web"],
            "limit": 10,
            "noCache": true,
        }))
        .unwrap();
        assert_eq!(
            request,
            PluginWebSearchRequest {
                queries: vec!["rust".to_string(), "tauri".to_string()],
                mode: Some("fast".to_string()),
                channels: Some(vec![
                    "builtin:search-x:grok".to_string(),
                    "demo:web".to_string()
                ]),
                limit: Some(10),
                no_cache: Some(true),
            }
        );

        // Optional fields may be omitted or null.
        let minimal = parse_web_search_request(&json!({ "queries": ["rust"] })).unwrap();
        assert_eq!(minimal.queries, vec!["rust"]);
        assert!(minimal.mode.is_none());
        assert!(minimal.channels.is_none());
        assert!(minimal.limit.is_none());
        assert!(minimal.no_cache.is_none());

        let nulls = parse_web_search_request(&json!({
            "queries": ["rust"],
            "mode": null,
            "channels": null,
            "limit": null,
            "noCache": null,
        }))
        .unwrap();
        assert_eq!(nulls, PluginWebSearchRequest { queries: vec!["rust".to_string()], ..PluginWebSearchRequest::default() });

        let too_many: Vec<String> = (0..21).map(|index| format!("q{index}")).collect();
        let too_long = "a".repeat(MAX_QUERY_CHARS + 1);
        for body in [
            json!([]),
            json!({}),
            json!({ "queries": [] }),
            json!({ "queries": "rust" }),
            json!({ "queries": [42] }),
            json!({ "queries": ["   "] }),
            json!({ "queries": [too_long] }),
            json!({ "queries": too_many }),
            json!({ "queries": ["rust"], "unknown": true }),
            json!({ "queries": ["rust"], "mode": "turbo" }),
            json!({ "queries": ["rust"], "mode": 1 }),
            json!({ "queries": ["rust"], "channels": "grok" }),
            json!({ "queries": ["rust"], "channels": [""] }),
            json!({ "queries": ["rust"], "channels": [1] }),
            json!({ "queries": ["rust"], "limit": 0 }),
            json!({ "queries": ["rust"], "limit": 101 }),
            json!({ "queries": ["rust"], "limit": 1.5 }),
            json!({ "queries": ["rust"], "limit": "10" }),
            json!({ "queries": ["rust"], "noCache": "yes" }),
        ] {
            let error = parse_web_search_request(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn web_fetch_request_parsing_validates_urls_and_channels() {
        let request = parse_web_fetch_request(&json!({
            "urls": [" https://example.com/a ", "http://example.com/b"],
            "channels": [" builtin:search-x:github "],
        }))
        .unwrap();
        assert_eq!(
            request,
            PluginWebFetchRequest {
                urls: vec![
                    "https://example.com/a".to_string(),
                    "http://example.com/b".to_string()
                ],
                channels: Some(vec!["builtin:search-x:github".to_string()]),
            }
        );

        let minimal = parse_web_fetch_request(&json!({ "urls": ["https://example.com"] })).unwrap();
        assert!(minimal.channels.is_none());

        let too_many: Vec<String> = (0..11)
            .map(|index| format!("https://example.com/{index}"))
            .collect();
        for body in [
            json!([]),
            json!({}),
            json!({ "urls": [] }),
            json!({ "urls": "https://example.com" }),
            json!({ "urls": [42] }),
            json!({ "urls": ["ftp://example.com/a"] }),
            json!({ "urls": ["javascript:alert(1)"] }),
            json!({ "urls": ["not a url"] }),
            json!({ "urls": ["   "] }),
            json!({ "urls": too_many }),
            json!({ "urls": ["https://example.com"], "unknown": true }),
            json!({ "urls": ["https://example.com"], "channels": "grok" }),
            json!({ "urls": ["https://example.com"], "channels": [" "] }),
            json!({ "urls": ["https://example.com"], "channels": [1] }),
        ] {
            let error = parse_web_fetch_request(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn fetch_execution_rejections_map_to_bad_request() {
        for message in [
            "Blocked URL 'https://example.com': host 'example.com' resolves to non-public address 198.18.0.254",
            "Host 'missing.test' did not resolve to any address",
            "Invalid URL 'x': relative URL without a base",
            "Unsupported URL 'ftp://x': only http:// and https:// URLs are allowed",
            "Could not resolve 'x': dns error",
            "DNS lookup for 'x' timed out after 5s",
            "At least one URL is required",
            "At most 10 URLs can be fetched at once",
        ] {
            let error = fetch_command_error(message.to_string());
            assert_eq!(error.status, 400, "{message}");
            assert_eq!(error.code, "bad_request", "{message}");
        }
        let internal = fetch_command_error("Failed to load search config".to_string());
        assert_eq!(internal.status, 500);
        assert_eq!(internal.code, "internal_error");
    }

    #[test]
    fn read_only_policy_denies_l1_writes_and_invalid_patches_never_persist() {
        assert_eq!(
            decide(
                ControlApiApprovalMode::ReadOnly,
                RiskLevel::L1,
                false,
                false,
            ),
            ApprovalDecision::Deny
        );
        let denied = ApiError::read_only("The control API is in read-only mode");
        assert_eq!(denied.status, 403);
        assert_eq!(denied.code, "read_only");

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let seeded = PluginSearchConfig {
            default_limit: 42,
            ..PluginSearchConfig::default()
        };
        store::save_search_config(&db, &seeded).unwrap();
        // A rejected patch fails during parsing, before approval or persistence.
        assert_eq!(
            parse_search_config_patch(&json!({ "defaultLimit": 500 }))
                .unwrap_err()
                .status,
            400
        );
        assert_eq!(store::get_search_config(&db).unwrap(), seeded);
    }

    #[tokio::test]
    async fn saving_config_persists_the_merged_patch_and_clears_query_cache() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(manager.clone());

        let cache = manager.search_hub().cache();
        cache.put(
            "q1".to_string(),
            PluginWebSearchQueryResult::default(),
            Duration::from_secs(60),
            10,
        );
        cache.put(
            "q2".to_string(),
            PluginWebSearchQueryResult::default(),
            Duration::from_secs(60),
            10,
        );
        assert_eq!(manager.search_hub().cache_len(), 2);

        let patch = parse_search_config_patch(&json!({
            "fastLimit": 25,
            "fetchOrder": [" demo:reader ", "demo:reader", "builtin:search-x:github"],
            "sources": [
                {
                    "sourceKey": "builtin:search-x:grok",
                    "enabled": false,
                    "modes": ["FAST", "fast", "full"]
                },
                { "sourceKey": "demo:web" }
            ]
        }))
        .unwrap();
        let current =
            plugin_commands::plugins_get_search_config(app.state::<PluginManagerState>()).unwrap();
        assert_eq!(current, PluginSearchConfig::default());
        let mut merged = current;
        patch.apply_to(&mut merged);
        let saved = plugin_commands::plugins_save_search_config(
            app.state::<PluginManagerState>(),
            merged,
        )
        .unwrap();

        assert_eq!(saved.fast_limit, 25);
        assert_eq!(
            saved.fetch_order,
            vec!["demo:reader".to_string(), "builtin:search-x:github".to_string()]
        );
        assert_eq!(saved.sources.len(), 2);
        assert_eq!(saved.sources[0].source_key, "builtin:search-x:grok");
        assert!(!saved.sources[0].enabled);
        assert_eq!(
            saved.sources[0].modes,
            vec!["fast".to_string(), "full".to_string()]
        );
        assert_eq!(
            saved.sources[1],
            PluginSearchSourceConfig {
                source_key: "demo:web".to_string(),
                ..PluginSearchSourceConfig::default()
            }
        );
        assert_eq!(
            manager.search_hub().cache_len(),
            0,
            "saving search config clears cached query results"
        );
        assert_eq!(store::get_search_config(&db).unwrap(), saved);
    }

    #[tokio::test]
    async fn clearing_search_cache_reports_the_removed_entries() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db, dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(manager.clone());

        let cache = manager.search_hub().cache();
        cache.put(
            "q1".to_string(),
            PluginWebSearchQueryResult::default(),
            Duration::from_secs(60),
            10,
        );
        cache.put(
            "q2".to_string(),
            PluginWebSearchQueryResult::default(),
            Duration::from_secs(60),
            10,
        );

        let result =
            plugin_commands::plugins_clear_search_cache(app.state::<PluginManagerState>())
                .unwrap();
        assert_eq!(result.cleared, 2);
        assert_eq!(manager.search_hub().cache_len(), 0);
        let response = redacted(serde_json::to_value(result).unwrap());
        assert_eq!(response["cleared"], 2);

        let second =
            plugin_commands::plugins_clear_search_cache(app.state::<PluginManagerState>())
                .unwrap();
        assert_eq!(second.cleared, 0);
    }

    #[tokio::test]
    async fn source_updates_preserve_existing_fields_and_append_new_sources() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(manager);

        let existing = PluginSearchSourceConfig {
            source_key: "demo:web".to_string(),
            enabled: false,
            fallback_only: true,
            order: 3,
            timeout_secs: 30,
            modes: vec!["full".to_string()],
        };
        let seeded = PluginSearchConfig {
            sources: vec![existing.clone()],
            ..PluginSearchConfig::default()
        };
        store::save_search_config(&db, &seeded).unwrap();

        // Existing source: the partial patch preserves every other field.
        let mut config = store::get_search_config(&db).unwrap();
        let index = find_source_index(&config.sources, "demo:web").unwrap();
        let patch = parse_search_source_patch(&json!({ "timeoutSecs": 9 })).unwrap();
        patch.apply_to(&mut config.sources[index]);
        config.sources[index].source_key = "demo:web".to_string();
        let saved = plugin_commands::plugins_save_search_config(
            app.state::<PluginManagerState>(),
            config,
        )
        .unwrap();
        let updated = saved
            .sources
            .iter()
            .find(|source| source.source_key == "demo:web")
            .unwrap();
        assert_eq!(updated.timeout_secs, 9);
        assert!(!updated.enabled);
        assert!(updated.fallback_only);
        assert_eq!(updated.order, 3);
        assert_eq!(updated.modes, vec!["full".to_string()]);

        // New source with multiple colons: uses the discovered/default
        // baseline placed after the highest saved order.
        let mut config = store::get_search_config(&db).unwrap();
        let source_key = validate_source_key("builtin:search-x:grok").unwrap();
        assert_eq!(find_source_index(&config.sources, &source_key), None);
        let mut source = new_source_config(&config, &source_key, None);
        assert_eq!(source.order, 4);
        assert_eq!(source.timeout_secs, 15);
        let patch = parse_search_source_patch(&json!({
            "enabled": false,
            "modes": ["FAST", "balanced"],
        }))
        .unwrap();
        patch.apply_to(&mut source);
        config.sources.push(source);
        let saved = plugin_commands::plugins_save_search_config(
            app.state::<PluginManagerState>(),
            config,
        )
        .unwrap();
        let updated = saved
            .sources
            .iter()
            .find(|source| source.source_key == source_key)
            .unwrap();
        assert!(!updated.enabled);
        assert_eq!(updated.order, 4);
        assert_eq!(
            updated.modes,
            vec!["fast".to_string(), "balanced".to_string()]
        );
        assert_eq!(updated.timeout_secs, 15);
    }

    #[test]
    fn redacted_search_responses_keep_source_keys_readable() {
        let long_key = "builtin:search-x:firecrawl";
        let config = PluginSearchConfig {
            sources: vec![PluginSearchSourceConfig {
                source_key: long_key.to_string(),
                ..PluginSearchSourceConfig::default()
            }],
            ..PluginSearchConfig::default()
        };

        // `sourceKey` is exempted in `redact.rs::is_secret_key`, so every
        // search response goes through the plain `redacted` boundary.
        let value = redacted(serde_json::to_value(&config).unwrap());
        assert_eq!(value["sources"][0]["sourceKey"], long_key);
        let value = redacted(serde_json::to_value(&config.sources[0]).unwrap());
        assert_eq!(value["sourceKey"], long_key);

        let listing = PluginSearchListingView {
            sources: vec![PluginSearchSourceView {
                source_key: long_key.to_string(),
                plugin_id: "builtin:search-x".to_string(),
                plugin_name: "SearchX".to_string(),
                search_id: "firecrawl".to_string(),
                name: "Firecrawl".to_string(),
                description: String::new(),
                reads: true,
                searches: true,
                read_priority: false,
                key_optional: false,
                need_url: false,
                keys_url: String::new(),
                provider_id: String::new(),
                enabled: true,
                fallback_only: false,
                order: 0,
                timeout_secs: 15,
                modes: all_search_modes(),
            }],
            cache_entries: 0,
            endpoint_url: String::new(),
            gateway_running: false,
            mcp_server_id: String::new(),
            mcp_synced: false,
        };
        let value = redacted(serde_json::to_value(&listing).unwrap());
        assert_eq!(value["sources"][0]["sourceKey"], long_key);
    }
}
