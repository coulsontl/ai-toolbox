//! Public data shapes for custom-channel usage / balance queries.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::super::custom_channels::api_key_preview;
use crate::control_api::redact::is_secret_header_name;

pub const USAGE_MODE_BUILTIN: &str = "builtin";
pub const USAGE_MODE_PATH: &str = "path";
pub const ACCOUNT_KEY_REF: &str = "__account__";
pub const DEFAULT_USAGE_TIMEOUT_SECS: u64 = 10;
pub const MIN_USAGE_TIMEOUT_SECS: u64 = 2;
pub const MAX_USAGE_TIMEOUT_SECS: u64 = 30;
pub const MAX_AUTO_REFRESH_MINUTES: u32 = 1440;

fn default_usage_mode() -> String {
    USAGE_MODE_BUILTIN.to_string()
}

pub(crate) fn default_usage_timeout_secs() -> u64 {
    DEFAULT_USAGE_TIMEOUT_SECS
}

fn default_http_method() -> String {
    "GET".to_string()
}

pub(crate) fn clamp_timeout_secs(value: u64) -> u64 {
    if value == 0 {
        return DEFAULT_USAGE_TIMEOUT_SECS;
    }
    value.clamp(MIN_USAGE_TIMEOUT_SECS, MAX_USAGE_TIMEOUT_SECS)
}

pub(crate) fn clamp_auto_refresh_minutes(value: u32) -> u32 {
    value.min(MAX_AUTO_REFRESH_MINUTES)
}

/// Stable, non-reversible reference for one API key inside a channel.
pub fn key_ref_for_api_key(api_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(api_key.as_bytes());
    let digest = hex::encode(hasher.finalize());
    digest[..16].to_string()
}

/// Stored usage-query configuration on a custom channel.
///
/// `mode` only permits `"builtin"` (a curated adapter in `builtins.rs`) or
/// `"path"` (a declarative JSON-path expression in `path_expr.rs`). Arbitrary
/// user JavaScript is intentionally not a supported mode.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelUsageQueryConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_usage_mode")]
    pub mode: String,
    #[serde(default)]
    pub template_id: String,
    /// Optional override for the channel's own base URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Optional per-channel API key override (falls back to the channel's keys).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Optional account-level credential, e.g. New API access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    /// Optional account identifier, e.g. New API `New-Api-User`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_config: Option<CustomChannelUsagePathConfig>,
    #[serde(default = "default_usage_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub auto_refresh_minutes: u32,
}

impl Default for CustomChannelUsageQueryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: default_usage_mode(),
            template_id: String::new(),
            base_url: None,
            api_key: None,
            access_token: None,
            user_id: None,
            path_config: None,
            timeout_secs: DEFAULT_USAGE_TIMEOUT_SECS,
            auto_refresh_minutes: 0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelUsagePathConfig {
    #[serde(default)]
    pub url: String,
    #[serde(default = "default_http_method")]
    pub method: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default)]
    pub extract_expr: String,
}

/// Sanitized configuration returned to the frontend. Secrets are reduced to
/// booleans and masked previews.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelUsageQueryView {
    pub enabled: bool,
    pub mode: String,
    pub template_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub has_override_api_key: bool,
    pub override_api_key_preview: String,
    pub has_access_token: bool,
    pub access_token_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_config: Option<CustomChannelUsagePathConfig>,
    pub timeout_secs: u64,
    pub auto_refresh_minutes: u32,
}

impl CustomChannelUsageQueryView {
    pub fn from_config(config: &CustomChannelUsageQueryConfig) -> Self {
        let override_api_key = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let access_token = config
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        Self {
            enabled: config.enabled,
            mode: config.mode.clone(),
            template_id: config.template_id.clone(),
            base_url: config.base_url.clone(),
            has_override_api_key: override_api_key.is_some(),
            override_api_key_preview: override_api_key
                .map(api_key_preview)
                .unwrap_or_default(),
            has_access_token: access_token.is_some(),
            access_token_preview: access_token.map(api_key_preview).unwrap_or_default(),
            user_id: config.user_id.clone(),
            path_config: config
                .path_config
                .clone()
                .map(redact_path_config_headers_for_view),
            timeout_secs: clamp_timeout_secs(config.timeout_secs),
            auto_refresh_minutes: clamp_auto_refresh_minutes(config.auto_refresh_minutes),
        }
    }
}

/// Whether a header value is a placeholder template that carries no literal
/// credential material, such as `{{apiKey}}`, `{{accessToken}}` or
/// `Bearer {{apiKey}}`. Such values stay readable in the sanitized view.
pub(crate) fn is_placeholder_template_value(value: &str) -> bool {
    let mut remainder = String::new();
    let mut rest = value;
    let mut saw_placeholder = false;
    while let Some(start) = rest.find("{{") {
        remainder.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            remainder.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let name = after_open[..end].trim();
        let valid_name = !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
        if valid_name {
            saw_placeholder = true;
        } else {
            remainder.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after_open[end + 2..];
    }
    remainder.push_str(rest);
    if !saw_placeholder {
        return false;
    }
    // Only auth scheme prefixes (and whitespace/punctuation) may remain around
    // placeholders; any other literal text could be real secret material.
    remainder
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .all(|word| {
            matches!(
                word.to_ascii_lowercase().as_str(),
                "bearer" | "basic" | "token"
            )
        })
}

fn redact_path_config_headers_for_view(
    mut path_config: CustomChannelUsagePathConfig,
) -> CustomChannelUsagePathConfig {
    for (name, value) in path_config.headers.iter_mut() {
        if is_secret_header_name(name)
            && !value.trim().is_empty()
            && !is_placeholder_template_value(value)
        {
            *value = "***".to_string();
        }
    }
    path_config
}

/// One normalized row displayed in the UI.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChannelQuotaItem {
    /// `"balance"`, `"window"` or `"text"`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub remaining: Option<f64>,
    #[serde(default)]
    pub used: Option<f64>,
    #[serde(default)]
    pub total: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub percent: Option<f64>,
    #[serde(default)]
    pub resets_at: Option<String>,
    #[serde(default)]
    pub display: Option<String>,
    #[serde(default)]
    pub is_valid: Option<bool>,
    #[serde(default)]
    pub invalid_message: Option<String>,
    #[serde(default)]
    pub extra: Option<String>,
}

impl ChannelQuotaItem {
    pub fn balance(
        label: Option<String>,
        remaining: f64,
        unit: &str,
        used: Option<f64>,
        total: Option<f64>,
    ) -> Self {
        let display = Some(format_currency_value(remaining, unit));
        Self {
            kind: "balance".to_string(),
            label,
            remaining: Some(remaining),
            used,
            total,
            unit: Some(unit.to_string()),
            percent: None,
            resets_at: None,
            display,
            is_valid: None,
            invalid_message: None,
            extra: None,
        }
    }

    pub fn window(
        label: Option<String>,
        percent_used: f64,
        resets_at: Option<String>,
        used: Option<f64>,
        total: Option<f64>,
        unit: Option<String>,
    ) -> Self {
        let percent_used = percent_used.clamp(0.0, 100.0);
        let display = Some(format_percent(percent_used));
        Self {
            kind: "window".to_string(),
            label,
            remaining: None,
            used,
            total,
            unit,
            percent: Some(percent_used),
            resets_at,
            display,
            is_valid: None,
            invalid_message: None,
            extra: None,
        }
    }

    pub fn text(label: Option<String>, display: String) -> Self {
        Self {
            kind: "text".to_string(),
            label,
            display: Some(display),
            ..Default::default()
        }
    }

    pub fn invalid_text(label: Option<String>, message: String) -> Self {
        Self {
            kind: "text".to_string(),
            label,
            display: Some("—".to_string()),
            is_valid: Some(false),
            invalid_message: Some(message),
            ..Default::default()
        }
    }
}

pub fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return "—".to_string();
    }
    if (value.fract()).abs() < 1e-9 {
        return format!("{}", value.round() as i64);
    }
    let text = format!("{value:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_string()
}

pub fn format_percent(value: f64) -> String {
    format!("{}%", format_number(value))
}

pub fn format_currency_value(value: f64, unit: &str) -> String {
    let symbol = match unit {
        "USD" => Some("$"),
        "CNY" => Some("¥"),
        "EUR" => Some("€"),
        "GBP" => Some("£"),
        _ => None,
    };
    if !value.is_finite() {
        return "—".to_string();
    }
    match symbol {
        Some(symbol) => format!("{symbol}{value:.2}"),
        None => format!("{value:.2} {unit}"),
    }
}

pub fn format_amount(value: f64) -> String {
    if !value.is_finite() {
        return "—".to_string();
    }
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// One query result for a single API key or for the channel account.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChannelKeyQuotaSnapshot {
    /// `sha256(key)[..16]`, or `"__account__"` for account-level snapshots.
    #[serde(default)]
    pub key_ref: String,
    #[serde(default)]
    pub key_preview: String,
    /// `"builtin"`, `"path"` or `"plugin"`.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_plugin_id: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub items: Vec<ChannelQuotaItem>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub last_attempt_at: String,
}

/// Cached snapshots for one custom channel.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChannelQuotaRecord {
    #[serde(default)]
    pub channel_id: String,
    #[serde(default)]
    pub account_scope: bool,
    #[serde(default)]
    pub entries: Vec<ChannelKeyQuotaSnapshot>,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinUsageTemplateMeta {
    pub id: String,
    /// `"balance"`, `"plan"` or `"relay"`.
    pub category: String,
    pub label: String,
    pub zh_label: String,
    pub description: String,
    pub zh_description: String,
    pub account_scope: bool,
    pub requires_access_token: bool,
    pub requires_user_id: bool,
    pub default_hosts: Vec<String>,
}

impl ChannelQuotaItem {
    pub fn percent_value(&self) -> Option<f64> {
        self.percent.filter(|value| value.is_finite())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_serializes_camel_case_and_omits_empty_secrets() {
        let config = CustomChannelUsageQueryConfig {
            enabled: true,
            template_id: "deepseek".to_string(),
            ..Default::default()
        };
        let value = serde_json::to_value(&config).expect("serialize config");
        assert_eq!(value["templateId"], "deepseek");
        assert_eq!(value["timeoutSecs"], 10);
        assert!(value.get("apiKey").is_none());
        assert!(value.get("accessToken").is_none());
    }

    #[test]
    fn config_view_never_contains_plaintext_secrets() {
        let config = CustomChannelUsageQueryConfig {
            enabled: true,
            mode: USAGE_MODE_BUILTIN.to_string(),
            template_id: "newapi_token".to_string(),
            api_key: Some("sk-1234567890abcdef".to_string()),
            access_token: Some("tok-9876543210fedcba".to_string()),
            user_id: Some("42".to_string()),
            ..Default::default()
        };
        let view = CustomChannelUsageQueryView::from_config(&config);
        let json = serde_json::to_string(&view).expect("serialize view");
        assert!(!json.contains("sk-1234567890abcdef"));
        assert!(!json.contains("tok-9876543210fedcba"));
        assert!(view.has_override_api_key);
        assert_eq!(view.override_api_key_preview, "sk-1...cdef");
        assert!(view.has_access_token);
        assert_eq!(view.access_token_preview, "tok-...dcba");
    }

    #[test]
    fn clamps_timeout_and_auto_refresh() {
        assert_eq!(clamp_timeout_secs(0), 10);
        assert_eq!(clamp_timeout_secs(1), 2);
        assert_eq!(clamp_timeout_secs(99), 30);
        assert_eq!(clamp_auto_refresh_minutes(9999), 1440);
    }

    #[test]
    fn config_view_masks_secret_headers_but_keeps_placeholder_templates() {
        let config = CustomChannelUsageQueryConfig {
            enabled: true,
            mode: USAGE_MODE_PATH.to_string(),
            path_config: Some(CustomChannelUsagePathConfig {
                url: "{{baseUrl}}/usage".to_string(),
                method: "GET".to_string(),
                headers: HashMap::from([
                    (
                        "Authorization".to_string(),
                        "Bearer sk-live-secret-1234".to_string(),
                    ),
                    ("X-Api-Key".to_string(), "my-secret".to_string()),
                    (
                        "X-Auth-Token".to_string(),
                        "Bearer {{apiKey}}".to_string(),
                    ),
                    (
                        "Proxy-Authorization".to_string(),
                        "{{accessToken}}".to_string(),
                    ),
                    ("X-Trace".to_string(), "visible".to_string()),
                ]),
                body: None,
                extract_expr: "data.remaining".to_string(),
            }),
            ..Default::default()
        };
        let view = CustomChannelUsageQueryView::from_config(&config);
        let headers = &view.path_config.as_ref().expect("path config").headers;
        assert_eq!(headers.get("Authorization").map(String::as_str), Some("***"));
        assert_eq!(headers.get("X-Api-Key").map(String::as_str), Some("***"));
        assert_eq!(
            headers.get("X-Auth-Token").map(String::as_str),
            Some("Bearer {{apiKey}}")
        );
        assert_eq!(
            headers.get("Proxy-Authorization").map(String::as_str),
            Some("{{accessToken}}")
        );
        assert_eq!(headers.get("X-Trace").map(String::as_str), Some("visible"));
        let serialized = serde_json::to_string(&view).expect("serialize view");
        assert!(!serialized.contains("sk-live-secret-1234"));
        assert!(!serialized.contains("my-secret"));
        assert!(serialized.contains("Bearer {{apiKey}}"));
    }

    #[test]
    fn key_ref_is_stable_sha256_prefix() {
        let first = key_ref_for_api_key("sk-test-key");
        let second = key_ref_for_api_key("sk-test-key");
        assert_eq!(first, second);
        assert_eq!(first.len(), 16);
        assert_ne!(first, key_ref_for_api_key("sk-other-key"));
    }

    #[test]
    fn formats_numbers_and_currency() {
        assert_eq!(format_number(37.5), "37.5");
        assert_eq!(format_number(42.0), "42");
        assert_eq!(format_percent(37.5), "37.5%");
        assert_eq!(format_currency_value(12.5, "USD"), "$12.50");
        assert_eq!(format_currency_value(3.0, "CNY"), "¥3.00");
    }
}
