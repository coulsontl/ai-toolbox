//! `/v1/plugins/rate-limits/*` routes for per-channel rate limiting.
//!
//! `rate-limits` is a reserved plugin namespace: it is dispatched before the
//! generic plugin `:id` arms so `GET /v1/plugins/rate-limits` is the live
//! status listing, not a plugin lookup. Every handler calls the existing
//! `plugins_*_channel_rate_limit*` Tauri command; this module only validates
//! the HTTP shape strictly (no silent clamping), gates writes through
//! `approve_write` and redacts the response boundary.
//!
//! All body and channel-existence validation runs before `approve_write`, so a
//! malformed request is a 400/404 instead of a desktop approval dialog.

use hyper::Method;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::routes::{approve_write, redacted, reject_unknown_fields};
use super::routes_plugins_routing::command_error;
use super::ServerContext;
use crate::plugins::channel_rate_limit::{
    normalize_rate_limit_config, ChannelModelRateLimitRule, ChannelRateLimitConfig, RateLimitScope,
    RateLimitWindowMode,
};
use crate::plugins::{commands as plugin_commands, PluginManagerState};

const RATE_LIMIT_FIELDS: [&str; 10] = [
    "scope",
    "windowMode",
    "rpm",
    "rph",
    "rpd",
    "tpm",
    "maxConcurrent",
    "queueSize",
    "queueTimeoutMs",
    "modelRules",
];

const MODEL_RATE_LIMIT_RULE_FIELDS: [&str; 10] = [
    "modelIds",
    "scope",
    "windowMode",
    "rpm",
    "rph",
    "rpd",
    "tpm",
    "maxConcurrent",
    "queueSize",
    "queueTimeoutMs",
];

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_rate_limit_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("rate-limits")
}

#[derive(Debug)]
enum RateLimitRoute<'a> {
    List,
    Get(&'a str),
    Set(&'a str),
    Reset(&'a str),
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    match resolve_rate_limit_route(method, segments)? {
        RateLimitRoute::List => list_statuses(context),
        RateLimitRoute::Get(channel_id) => get_status(context, channel_id),
        RateLimitRoute::Set(channel_id) => set_rate_limit(context, channel_id, body).await,
        RateLimitRoute::Reset(channel_id) => reset_rate_limit(context, channel_id, body).await,
    }
}

fn resolve_rate_limit_route<'a>(
    method: &Method,
    segments: &'a [String],
) -> ApiResult<RateLimitRoute<'a>> {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["plugins", "rate-limits"] if method == Method::GET => Ok(RateLimitRoute::List),
        ["plugins", "rate-limits", channel_id] if method == Method::GET => {
            Ok(RateLimitRoute::Get(channel_id))
        }
        ["plugins", "rate-limits", channel_id] if method == Method::PUT => {
            Ok(RateLimitRoute::Set(channel_id))
        }
        ["plugins", "rate-limits", channel_id, "reset"] if method == Method::POST => {
            Ok(RateLimitRoute::Reset(channel_id))
        }
        _ => Err(rate_limit_route_error(method, segments)),
    }
}

fn is_known_rate_limit_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["plugins", "rate-limits"]
            | ["plugins", "rate-limits", _]
            | ["plugins", "rate-limits", _, "reset"]
    )
}

fn rate_limit_route_error(method: &Method, segments: &[String]) -> ApiError {
    if is_known_rate_limit_path(segments) {
        ApiError::new(
            405,
            "method_not_allowed",
            format!(
                "Method {method} is not allowed on '/{}'",
                segments.join("/")
            ),
        )
    } else {
        ApiError::not_found(format!(
            "Unknown plugin rate limit path '/{}'",
            segments.join("/")
        ))
    }
}

// ---- Handlers ---------------------------------------------------------------

fn list_statuses(context: &ServerContext) -> ApiResult<Value> {
    let statuses = plugin_commands::plugins_list_channel_rate_limit_statuses(
        db_state(context),
        manager_state(context),
    )
    .map_err(command_error)?;
    Ok(redacted(json!({ "statuses": statuses })))
}

fn get_status(context: &ServerContext, raw_channel_id: &str) -> ApiResult<Value> {
    let channel_id = normalize_channel_id(raw_channel_id)?;
    let status = plugin_commands::plugins_get_channel_rate_limit_status(
        db_state(context),
        manager_state(context),
        channel_id,
    )
    .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(status)?))
}

async fn set_rate_limit(
    context: &ServerContext,
    raw_channel_id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let channel_id = normalize_channel_id(raw_channel_id)?;
    let rate_limit = parse_rate_limit_body(body)?;
    if crate::plugins::custom_channels::is_custom_provider(&channel_id, None) {
        require_custom_channel(context, &channel_id)?;
    }
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.channel.set_rate_limit",
        format!("Update rate limit for channel '{channel_id}'"),
        Some(channel_id.clone()),
        false,
    )
    .await?;
    let saved = plugin_commands::plugins_set_channel_rate_limit(
        context.app.clone(),
        db_state(context),
        manager_state(context),
        channel_id.clone(),
        rate_limit,
    )
    .map_err(command_error)?;
    Ok(redacted(json!({
        "channelId": channel_id,
        "rateLimit": saved,
    })))
}

async fn reset_rate_limit(
    context: &ServerContext,
    raw_channel_id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let channel_id = normalize_channel_id(raw_channel_id)?;
    let subject_key = parse_reset_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.channel.reset_rate_limit",
        format!("Reset rate limit counters for channel '{channel_id}'"),
        Some(channel_id.clone()),
        false,
    )
    .await?;
    plugin_commands::plugins_reset_channel_rate_limit(
        manager_state(context),
        channel_id.clone(),
        subject_key,
    )
    .map_err(command_error)?;
    Ok(redacted(json!({
        "channelId": channel_id,
        "reset": true,
    })))
}

fn require_custom_channel(context: &ServerContext, channel_id: &str) -> ApiResult<()> {
    crate::plugins::custom_channels::get_custom_channel_record(&context.db, channel_id)
        .map_err(ApiError::from)?
        .ok_or_else(|| {
            ApiError::not_found(format!("Custom channel '{channel_id}' was not found"))
        })?;
    Ok(())
}

fn normalize_channel_id(raw: &str) -> ApiResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("Channel id cannot be empty"));
    }
    Ok(trimmed.to_string())
}

// ---- Request parsing --------------------------------------------------------

fn parse_rate_limit_body(body: &Value) -> ApiResult<Option<ChannelRateLimitConfig>> {
    match body {
        Value::Null => Ok(None),
        Value::Object(object) => parse_rate_limit_config_object(object),
        _ => Err(ApiError::bad_request(
            "Request body must be null or a JSON object",
        )),
    }
}

/// Parses and normalizes one rate limit configuration object. `{}` and an
/// all-zero/all-null object normalize to `None` (clear). Shared with the
/// custom-channel create/update routes so `rateLimit` validation cannot drift.
pub(crate) fn parse_rate_limit_config_object(
    object: &Map<String, Value>,
) -> ApiResult<Option<ChannelRateLimitConfig>> {
    reject_unknown_fields(object, &RATE_LIMIT_FIELDS, "rate limit")?;
    let scope = parse_scope_field(object.get("scope"), "scope")?;
    let window_mode = parse_window_mode_field(object.get("windowMode"), "windowMode")?;
    let model_rules = parse_model_rules_field(object)?;
    let config = ChannelRateLimitConfig {
        scope,
        window_mode,
        rpm: parse_optional_u64(object, "rpm")?,
        rph: parse_optional_u64(object, "rph")?,
        rpd: parse_optional_u64(object, "rpd")?,
        tpm: parse_optional_u64(object, "tpm")?,
        max_concurrent: parse_optional_u32(object, "maxConcurrent")?,
        queue_size: parse_optional_u32(object, "queueSize")?,
        queue_timeout_ms: parse_optional_u64(object, "queueTimeoutMs")?,
        model_rules,
    };
    normalize_rate_limit_config(Some(config)).map_err(ApiError::bad_request)
}

fn parse_scope_field(value: Option<&Value>, field: &str) -> ApiResult<RateLimitScope> {
    match value {
        None => Ok(RateLimitScope::Channel),
        Some(Value::String(raw)) => match raw.trim() {
            "channel" => Ok(RateLimitScope::Channel),
            "per_credential" => Ok(RateLimitScope::PerCredential),
            _ => Err(ApiError::bad_request(format!(
                "'{field}' must be 'channel' or 'per_credential'"
            ))),
        },
        Some(_) => Err(ApiError::bad_request(format!(
            "'{field}' must be 'channel' or 'per_credential'"
        ))),
    }
}

pub(crate) fn parse_window_mode_field(
    value: Option<&Value>,
    field: &str,
) -> ApiResult<RateLimitWindowMode> {
    match value {
        None => Ok(RateLimitWindowMode::Fixed),
        Some(Value::String(raw)) => match raw.trim() {
            "fixed" => Ok(RateLimitWindowMode::Fixed),
            "sliding" => Ok(RateLimitWindowMode::Sliding),
            _ => Err(ApiError::bad_request(format!(
                "'{field}' must be 'fixed' or 'sliding'"
            ))),
        },
        Some(_) => Err(ApiError::bad_request(format!(
            "'{field}' must be 'fixed' or 'sliding'"
        ))),
    }
}

fn parse_model_rules_field(
    object: &Map<String, Value>,
) -> ApiResult<Vec<ChannelModelRateLimitRule>> {
    match object.get("modelRules") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| parse_model_rule_item(item, index))
            .collect(),
        Some(_) => Err(ApiError::bad_request("'modelRules' must be an array")),
    }
}

fn parse_model_rule_item(value: &Value, index: usize) -> ApiResult<ChannelModelRateLimitRule> {
    let Some(object) = value.as_object() else {
        return Err(ApiError::bad_request(format!(
            "'modelRules[{index}]' must be a JSON object"
        )));
    };
    reject_unknown_fields(object, &MODEL_RATE_LIMIT_RULE_FIELDS, "rate limit model rule")?;
    let model_ids = match object.get("modelIds") {
        Some(Value::Array(items)) if !items.is_empty() => {
            let mut model_ids = Vec::with_capacity(items.len());
            for item in items {
                let Some(raw) = item.as_str() else {
                    return Err(ApiError::bad_request(format!(
                        "'modelRules[{index}].modelIds' must be an array of strings"
                    )));
                };
                model_ids.push(raw.to_string());
            }
            model_ids
        }
        Some(Value::Array(_)) => {
            return Err(ApiError::bad_request(format!(
                "'modelRules[{index}].modelIds' must not be empty"
            )));
        }
        Some(_) => {
            return Err(ApiError::bad_request(format!(
                "'modelRules[{index}].modelIds' must be a non-empty array of strings"
            )));
        }
        None => {
            return Err(ApiError::bad_request(format!(
                "'modelRules[{index}].modelIds' is required"
            )));
        }
    };
    let scope = parse_scope_field(object.get("scope"), &format!("modelRules[{index}].scope"))?;
    let window_mode = parse_window_mode_field(
        object.get("windowMode"),
        &format!("modelRules[{index}].windowMode"),
    )?;
    Ok(ChannelModelRateLimitRule {
        model_ids,
        scope,
        window_mode,
        rpm: parse_optional_u64(object, "rpm")?,
        rph: parse_optional_u64(object, "rph")?,
        rpd: parse_optional_u64(object, "rpd")?,
        tpm: parse_optional_u64(object, "tpm")?,
        max_concurrent: parse_optional_u32(object, "maxConcurrent")?,
        queue_size: parse_optional_u32(object, "queueSize")?,
        queue_timeout_ms: parse_optional_u64(object, "queueTimeoutMs")?,
    })
}

pub(crate) fn parse_optional_u64(object: &Map<String, Value>, key: &str) -> ApiResult<Option<u64>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| {
            ApiError::bad_request(format!("'{key}' must be a non-negative integer"))
        }),
    }
}

pub(crate) fn parse_optional_u32(object: &Map<String, Value>, key: &str) -> ApiResult<Option<u32>> {
    match parse_optional_u64(object, key)? {
        None => Ok(None),
        Some(value) => u32::try_from(value).map(Some).map_err(|_| {
            ApiError::bad_request(format!("'{key}' must be an integer between 0 and {}", u32::MAX))
        }),
    }
}

fn parse_reset_body(body: &Value) -> ApiResult<Option<String>> {
    match body {
        Value::Null => Ok(None),
        Value::Object(object) => {
            if object.is_empty() {
                return Ok(None);
            }
            reject_unknown_fields(object, &["subjectKey"], "rate limit reset")?;
            match object.get("subjectKey") {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(raw)) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err(ApiError::bad_request("'subjectKey' must not be empty"));
                    }
                    Ok(Some(trimmed.to_string()))
                }
                Some(_) => Err(ApiError::bad_request(
                    "'subjectKey' must be a string or null",
                )),
            }
        }
        _ => Err(ApiError::bad_request(
            "Request body must be empty, null or a JSON object",
        )),
    }
}

fn manager_state(context: &ServerContext) -> crate::host::State<'_, PluginManagerState> {
    context.app.state::<PluginManagerState>()
}

fn db_state(context: &ServerContext) -> crate::host::State<'_, crate::db::SqliteDbState> {
    context.app.state::<crate::db::SqliteDbState>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn the_rate_limit_namespace_is_reserved_before_plugin_ids() {
        for parts in [
            vec!["plugins", "rate-limits"],
            vec!["plugins", "rate-limits", "custom-1"],
            vec!["plugins", "rate-limits", "custom-1", "reset"],
            vec!["plugins", "rate-limits", "custom-1", "extra"],
        ] {
            assert!(is_rate_limit_route(&segments(&parts)), "{parts:?}");
        }
        for parts in [
            vec!["plugins", "rate-limits-x"],
            vec!["plugins", "rate-limit"],
            vec!["plugins"],
            vec!["rate-limits", "plugins"],
        ] {
            assert!(!is_rate_limit_route(&segments(&parts)), "{parts:?}");
        }
    }

    #[test]
    fn route_resolution_returns_405_for_known_paths_and_404_for_unknown_shapes() {
        assert!(matches!(
            resolve_rate_limit_route(&Method::GET, &segments(&["plugins", "rate-limits"])).unwrap(),
            RateLimitRoute::List
        ));
        assert!(matches!(
            resolve_rate_limit_route(
                &Method::GET,
                &segments(&["plugins", "rate-limits", "custom-1"])
            )
            .unwrap(),
            RateLimitRoute::Get("custom-1")
        ));
        assert!(matches!(
            resolve_rate_limit_route(
                &Method::PUT,
                &segments(&["plugins", "rate-limits", "custom-1"])
            )
            .unwrap(),
            RateLimitRoute::Set("custom-1")
        ));
        assert!(matches!(
            resolve_rate_limit_route(
                &Method::POST,
                &segments(&["plugins", "rate-limits", "custom-1", "reset"])
            )
            .unwrap(),
            RateLimitRoute::Reset("custom-1")
        ));

        for (method, parts) in [
            (Method::POST, vec!["plugins", "rate-limits"]),
            (Method::DELETE, vec!["plugins", "rate-limits"]),
            (Method::POST, vec!["plugins", "rate-limits", "custom-1"]),
            (Method::PATCH, vec!["plugins", "rate-limits", "custom-1"]),
            (Method::GET, vec!["plugins", "rate-limits", "custom-1", "reset"]),
            (Method::PUT, vec!["plugins", "rate-limits", "custom-1", "reset"]),
        ] {
            let error = resolve_rate_limit_route(&method, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 405, "{method} {parts:?}");
            assert_eq!(error.code, "method_not_allowed");
        }

        for parts in [
            vec!["plugins", "rate-limits", "custom-1", "bogus"],
            vec!["plugins", "rate-limits", "custom-1", "reset", "extra"],
            vec!["plugins", "rate-limits", "custom-1", "extra", "deep"],
        ] {
            let error = resolve_rate_limit_route(&Method::GET, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 404, "{parts:?}");
            assert_eq!(error.code, "not_found");
        }
    }

    #[test]
    fn rate_limit_body_accepts_null_empty_and_full_configs() {
        assert_eq!(parse_rate_limit_body(&Value::Null).unwrap(), None);
        assert_eq!(parse_rate_limit_body(&json!({})).unwrap(), None);
        assert_eq!(
            parse_rate_limit_body(&json!({
                "scope": "channel",
                "windowMode": "fixed",
                "rpm": 0,
                "rph": null,
                "maxConcurrent": 0,
            }))
            .unwrap(),
            None
        );

        let parsed = parse_rate_limit_body(&json!({
            "scope": "per_credential",
            "windowMode": "sliding",
            "rpm": 60,
            "rph": 1000,
            "rpd": 10000,
            "tpm": 200000,
            "maxConcurrent": 4,
            "queueSize": 8,
            "queueTimeoutMs": 30000,
        }))
        .unwrap()
        .expect("active config");
        assert_eq!(
            parsed,
            ChannelRateLimitConfig {
                scope: RateLimitScope::PerCredential,
                window_mode: RateLimitWindowMode::Sliding,
                rpm: Some(60),
                rph: Some(1000),
                rpd: Some(10000),
                tpm: Some(200000),
                max_concurrent: Some(4),
                queue_size: Some(8),
                queue_timeout_ms: Some(30000),
                model_rules: Vec::new(),
            }
        );

        // Omitted enum fields default; zeros collapse to None.
        let parsed = parse_rate_limit_body(&json!({
            "rpm": 5,
            "maxConcurrent": 2,
            "queueSize": 0,
            "queueTimeoutMs": 0,
        }))
        .unwrap()
        .expect("active config");
        assert_eq!(parsed.scope, RateLimitScope::Channel);
        assert_eq!(parsed.window_mode, RateLimitWindowMode::Fixed);
        assert_eq!(parsed.rpm, Some(5));
        assert_eq!(parsed.max_concurrent, Some(2));
        assert_eq!(parsed.queue_size, None);
        assert_eq!(parsed.queue_timeout_ms, None);
    }

    #[test]
    fn rate_limit_body_rejects_unknown_non_integer_and_inconsistent_values() {
        for body in [
            json!([]),
            json!("rate"),
            json!(1),
            json!({ "rps": 10 }),
            json!({ "unknown": 1 }),
            json!({ "scope": "global" }),
            json!({ "scope": null }),
            json!({ "scope": 1 }),
            json!({ "windowMode": "rolling" }),
            json!({ "windowMode": null }),
            json!({ "rpm": -1 }),
            json!({ "rpm": 1.5 }),
            json!({ "rpm": "10" }),
            json!({ "rpm": true }),
            json!({ "rph": -5 }),
            json!({ "rpd": 2.0 }),
            json!({ "tpm": "100" }),
            json!({ "maxConcurrent": -1 }),
            json!({ "maxConcurrent": 1.5 }),
            json!({ "maxConcurrent": 4294967296_u64 }),
            json!({ "queueSize": -1 }),
            json!({ "queueTimeoutMs": 1.5 }),
            json!({ "queueSize": 5 }),
            json!({ "queueTimeoutMs": 5000 }),
            json!({ "maxConcurrent": 0, "queueSize": 5 }),
            json!({ "rpm": 10, "rps": 5 }),
        ] {
            let error = parse_rate_limit_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn rate_limit_body_accepts_and_normalizes_model_rules() {
        let parsed = parse_rate_limit_body(&json!({
            "modelRules": [
                {
                    "modelIds": ["  gpt-4  ", "claude-opus", "GPT-4"],
                    "scope": "per_credential",
                    "windowMode": "sliding",
                    "rpm": 5,
                    "rph": 0,
                    "maxConcurrent": 2,
                    "queueSize": 1,
                    "queueTimeoutMs": 3000,
                },
                {
                    "modelIds": ["claude"],
                    "rpd": 100,
                },
            ],
        }))
        .unwrap()
        .expect("model-rule-only config stays active");
        assert_eq!(parsed.scope, RateLimitScope::Channel);
        assert_eq!(parsed.rpm, None);
        assert_eq!(parsed.model_rules.len(), 2);
        assert_eq!(
            parsed.model_rules[0],
            ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string(), "claude-opus".to_string()],
                scope: RateLimitScope::PerCredential,
                window_mode: RateLimitWindowMode::Sliding,
                rpm: Some(5),
                rph: None,
                rpd: None,
                tpm: None,
                max_concurrent: Some(2),
                queue_size: Some(1),
                queue_timeout_ms: Some(3000),
            }
        );
        assert_eq!(
            parsed.model_rules[1],
            ChannelModelRateLimitRule {
                model_ids: vec!["claude".to_string()],
                scope: RateLimitScope::Channel,
                window_mode: RateLimitWindowMode::Fixed,
                rpm: None,
                rph: None,
                rpd: Some(100),
                tpm: None,
                max_concurrent: None,
                queue_size: None,
                queue_timeout_ms: None,
            }
        );

        // Explicit null / empty arrays are accepted.
        assert_eq!(
            parse_rate_limit_body(&json!({"modelRules": null})).unwrap(),
            None
        );
        assert_eq!(
            parse_rate_limit_body(&json!({"modelRules": []})).unwrap(),
            None
        );
        assert_eq!(
            parse_rate_limit_body(&json!({"rpm": 5, "modelRules": []}))
                .unwrap()
                .expect("channel default still active")
                .model_rules,
            Vec::new()
        );
    }

    #[test]
    fn rate_limit_body_rejects_invalid_model_rules() {
        for body in [
            json!({ "modelRules": {} }),
            json!({ "modelRules": "gpt-4" }),
            json!({ "modelRules": 1 }),
            json!({ "modelRules": [1] }),
            json!({ "modelRules": ["gpt-4"] }),
            json!({ "modelRules": [null] }),
            json!({ "modelRules": [{"modelId": "gpt-4", "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": [], "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": "gpt-4", "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": null, "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4", 1], "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "rps": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "unknown": 1}] }),
            json!({ "modelRules": [{"modelIds": 1, "rpm": 5}] }),
            json!({ "modelRules": [{"rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": [""], "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["   "], "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4", "  "], "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt\n4"], "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["GPT-4"], "rpm": 1}, {"modelIds": ["gpt-4"], "rpm": 2}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "scope": "global", "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "scope": null, "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "windowMode": "rolling", "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "windowMode": 1, "rpm": 5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "rpm": -1}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "rpm": 1.5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "rpm": "5"}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "rph": -1}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "rpd": 2.0}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "tpm": "100"}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "maxConcurrent": -1}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "maxConcurrent": 1.5}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "maxConcurrent": 4294967296_u64}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "queueSize": -1, "maxConcurrent": 1}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "queueTimeoutMs": 1.5, "maxConcurrent": 1}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "queueSize": 2}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "queueTimeoutMs": 1000}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "queueSize": 2, "maxConcurrent": 0}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"]}] }),
            json!({ "modelRules": [{"modelIds": ["gpt-4"], "rpm": 0, "tpm": 0}] }),
        ] {
            let error = parse_rate_limit_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
            assert_eq!(error.code, "bad_request", "{body}");
        }
    }

    #[test]
    fn reset_body_accepts_empty_null_and_subject_key_only() {
        assert_eq!(parse_reset_body(&Value::Null).unwrap(), None);
        assert_eq!(parse_reset_body(&json!({})).unwrap(), None);
        assert_eq!(
            parse_reset_body(&json!({ "subjectKey": null })).unwrap(),
            None
        );
        assert_eq!(
            parse_reset_body(&json!({ "subjectKey": " acct:demo " })).unwrap(),
            Some("acct:demo".to_string())
        );
        assert_eq!(
            parse_reset_body(&json!({ "subjectKey": "key:0123456789abcdef" })).unwrap(),
            Some("key:0123456789abcdef".to_string())
        );

        for body in [
            json!([]),
            json!("subject"),
            json!(1),
            json!(true),
            json!({ "subjectKey": 1 }),
            json!({ "subjectKey": ["acct:demo"] }),
            json!({ "subjectKey": "" }),
            json!({ "subjectKey": "   " }),
            json!({ "subjectKey": "acct:demo", "unknown": true }),
            json!({ "unknown": true }),
        ] {
            let error = parse_reset_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn channel_id_must_not_be_blank() {
        assert_eq!(normalize_channel_id(" custom-1 ").unwrap(), "custom-1");
        for raw in ["", "   ", "\t"] {
            assert_eq!(normalize_channel_id(raw).unwrap_err().status, 400);
        }
    }

    #[test]
    fn missing_custom_channels_map_to_404_before_approval() {
        let error = command_error("Custom channel 'custom-missing' was not found".to_string());
        assert_eq!(error.status, 404);
        assert_eq!(error.code, "not_found");
    }
}
