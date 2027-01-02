//! Serializable shapes for the plugin gateway API keys.
//!
//! The stored record is only ever read by the backend; every command and every
//! Control API response returns a [`PluginApiKeyView`] that carries the masked
//! preview instead of the plaintext secret. The plaintext key leaves the
//! backend only from creation, rotation and the explicit reveal command.

use std::str::FromStr;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::plugins::channel_rate_limit::{
    normalize_rate_limit_config, ChannelRateLimitConfig, ChannelRateLimitStatus, RateLimitScope,
    RateLimitWindowMode,
};

/// Prefix shared by every generated key.
pub const API_KEY_PREFIX: &str = "sk-atb-";
/// Number of random alphabet characters after the prefix.
pub const API_KEY_RANDOM_LENGTH: usize = 48;

fn default_true() -> bool {
    true
}

/// Which channels or MCP tools an API key may touch.
///
/// Serialized as `"all"`, `"selected"` or `"none"`. Legacy records that omit
/// the field resolve through [`PluginApiKeyRecord::effective_channel_scope`]
/// and [`PluginApiKeyRecord::effective_tool_scope`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyAccessScope {
    All,
    Selected,
    None,
}

/// Rate limit settings for one gateway API key.
///
/// Every key is its own rate-limit bucket (`RateLimitScope::Channel` in the
/// shared runtime), so this shape deliberately omits `scope`, `rps` and
/// per-model rules.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyRateLimitConfig {
    #[serde(default)]
    pub window_mode: RateLimitWindowMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpm: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rph: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_size: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_timeout_ms: Option<u64>,
}

impl ApiKeyRateLimitConfig {
    /// Project this key-scoped config onto the shared channel rate limit shape.
    pub fn to_channel_rate_limit_config(&self) -> ChannelRateLimitConfig {
        ChannelRateLimitConfig {
            scope: RateLimitScope::Channel,
            window_mode: self.window_mode,
            rpm: self.rpm,
            rph: self.rph,
            rpd: self.rpd,
            tpm: self.tpm,
            max_concurrent: self.max_concurrent,
            queue_size: self.queue_size,
            queue_timeout_ms: self.queue_timeout_ms,
            model_rules: Vec::new(),
        }
    }

    /// Whether at least one limit dimension is configured.
    pub fn is_active(&self) -> bool {
        self.to_channel_rate_limit_config().is_active()
    }
}

/// Normalize an API key rate limit config with the same rules as channel rate
/// limits: `0` values become `None`, queue options require `maxConcurrent`,
/// and a config with no active dimension collapses to `None` (clear).
pub fn normalize_api_key_rate_limit_config(
    input: Option<ApiKeyRateLimitConfig>,
) -> Result<Option<ApiKeyRateLimitConfig>, String> {
    let Some(config) = input else {
        return Ok(None);
    };
    let Some(normalized) = normalize_rate_limit_config(Some(config.to_channel_rate_limit_config()))?
    else {
        return Ok(None);
    };
    Ok(Some(ApiKeyRateLimitConfig {
        window_mode: normalized.window_mode,
        rpm: normalized.rpm,
        rph: normalized.rph,
        rpd: normalized.rpd,
        tpm: normalized.tpm,
        max_concurrent: normalized.max_concurrent,
        queue_size: normalized.queue_size,
        queue_timeout_ms: normalized.queue_timeout_ms,
    }))
}

/// Normalize a total cost quota input.
///
/// `None`, blank strings and zero clear the quota. Negative or non-numeric
/// values are rejected. Positive values are stored without trailing zeros
/// (`"10.00"` -> `"10"`, `"2.50"` -> `"2.5"`, `"0.0500"` -> `"0.05"`).
pub fn normalize_max_total_cost_usd(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value = Decimal::from_str(trimmed)
        .map_err(|_| format!("maxTotalCostUsd must be a valid decimal number: '{trimmed}'"))?;
    if value < Decimal::ZERO {
        return Err("maxTotalCostUsd must be greater than or equal to 0".to_string());
    }
    if value == Decimal::ZERO {
        return Ok(None);
    }
    Ok(Some(value.normalize().to_string()))
}

/// Parse a stored total cost quota for runtime checks. Missing, invalid or
/// non-positive values mean no quota.
pub fn parse_max_total_cost_usd(value: Option<&str>) -> Option<Decimal> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Decimal::from_str(trimmed)
        .ok()
        .filter(|value| *value > Decimal::ZERO)
}

/// Normalize an optional expiration time.
///
/// `None` or a blank string clears the expiration. Otherwise the value must be
/// an RFC3339 timestamp and is stored as a UTC string with second precision.
pub fn normalize_expires_at(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = chrono::DateTime::parse_from_rfc3339(trimmed)
        .map_err(|_| format!("expiresAt must be a valid RFC3339 timestamp: '{trimmed}'"))?;
    Ok(Some(
        parsed
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    ))
}

/// Trim, drop empty entries, lowercase and de-duplicate while keeping the
/// first order. Model rules ending with `*` are prefix matches.
pub fn normalize_allowed_models(models: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut normalized = Vec::new();
    for model in models {
        let lower = model.trim().to_ascii_lowercase();
        if lower.is_empty() || !seen.insert(lower.clone()) {
            continue;
        }
        normalized.push(lower);
    }
    normalized
}

/// Normalize a total request quota input: `0` clears the quota.
pub fn normalize_max_total_requests(raw: Option<u64>) -> Option<u64> {
    raw.filter(|value| *value > 0)
}

/// The persisted record (`plugin_entity` / `api_key`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub remark: String,
    /// Plaintext secret. Never serialized into a frontend DTO.
    pub key: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Provider ids this key may use when `channel_scope` is `Selected`.
    #[serde(default)]
    pub allowed_channel_ids: Vec<String>,
    /// Explicit model-channel scope. `None` on legacy records derives from
    /// `allowed_channel_ids`.
    #[serde(default)]
    pub channel_scope: Option<ApiKeyAccessScope>,
    /// Explicit MCP tool scope. `None` on legacy records derives from
    /// `allowed_tool_names` and the effective channel scope.
    #[serde(default)]
    pub tool_scope: Option<ApiKeyAccessScope>,
    /// MCP tool names this key may call when `tool_scope` is `Selected`.
    #[serde(default)]
    pub allowed_tool_names: Vec<String>,
    /// Source IPs / CIDR networks this key may connect from. Empty means any
    /// address; loopback connections are always exempt.
    #[serde(default)]
    pub allowed_ips: Vec<String>,
    /// Optional rate limit applied to this key's gateway traffic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<ApiKeyRateLimitConfig>,
    /// Optional all-time cost quota in USD, stored as a normalized decimal string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_cost_usd: Option<String>,
    /// Optional all-time request quota.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_requests: Option<u64>,
    /// Optional expiration time (UTC RFC3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Model allowlist: exact model names or `prefix*` patterns. Empty allows all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

impl PluginApiKeyRecord {
    /// Channel scope with legacy fallback: a record without an explicit scope
    /// is unrestricted when its channel list is empty, otherwise `Selected`.
    pub fn effective_channel_scope(&self) -> ApiKeyAccessScope {
        if let Some(scope) = self.channel_scope {
            return scope;
        }
        if self.allowed_channel_ids.is_empty() {
            ApiKeyAccessScope::All
        } else {
            ApiKeyAccessScope::Selected
        }
    }

    /// Whether this key may use `provider_id` under its effective channel scope.
    /// Mirrors [`super::AuthenticatedApiKey::allows_channel`] for DB records.
    pub fn allows_channel(&self, provider_id: &str) -> bool {
        match self.effective_channel_scope() {
            ApiKeyAccessScope::All => true,
            ApiKeyAccessScope::None => false,
            ApiKeyAccessScope::Selected => self
                .allowed_channel_ids
                .iter()
                .any(|id| id.trim() == provider_id.trim()),
        }
    }

    /// Tool scope with legacy fallback: an explicit tool list selects tools;
    /// otherwise an unrestricted-channel key keeps every tool (so existing
    /// global/MCP keys keep working), while a channel-restricted legacy key
    /// gets no tools instead of silently gaining access.
    pub fn effective_tool_scope(&self) -> ApiKeyAccessScope {
        if let Some(scope) = self.tool_scope {
            return scope;
        }
        if !self.allowed_tool_names.is_empty() {
            return ApiKeyAccessScope::Selected;
        }
        if self.effective_channel_scope() == ApiKeyAccessScope::All {
            ApiKeyAccessScope::All
        } else {
            ApiKeyAccessScope::None
        }
    }
}

/// One API key's usage counters. All-time in list views.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyUsageSummary {
    pub request_count: u64,
    pub success_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub total_tokens: u64,
    pub total_cost_usd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

/// Frontend-facing key row. Deliberately has no plaintext `key` field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyView {
    pub id: String,
    pub name: String,
    pub remark: String,
    pub key_prefix: String,
    pub key_last4: String,
    pub key_preview: String,
    pub enabled: bool,
    pub channel_scope: ApiKeyAccessScope,
    pub allowed_channel_ids: Vec<String>,
    pub tool_scope: ApiKeyAccessScope,
    pub allowed_tool_names: Vec<String>,
    pub allowed_ips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<ApiKeyRateLimitConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_cost_usd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub usage: PluginApiKeyUsageSummary,
}

/// `plugins_list_api_keys` payload: the global switch, the network policy and
/// every key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyListResponse {
    pub auth_enabled: bool,
    pub items: Vec<PluginApiKeyView>,
    /// Whether the gateway accepts non-local connections.
    pub allow_remote: bool,
    /// Global source IP / CIDR allowlist applied to every remote connection.
    /// Empty means any address.
    pub allowed_ips: Vec<String>,
    pub gateway_running: bool,
    /// The gateway's current (or last saved) listen host.
    pub gateway_listen_host: String,
    pub gateway_listen_port: u16,
    /// LAN addresses a client can use, filled only while `allow_remote` is on.
    pub lan_addresses: Vec<String>,
}

/// Creation / rotation response. The plaintext secret is only returned here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyCreatedView {
    pub item: PluginApiKeyView,
    pub secret_key: String,
}

/// One grouped usage row (by model or by channel).
///
/// The grouped value is named `id` (not `key`) so the Control API redactor
/// does not mistake a long model/channel id for a credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyUsageBreakdownRow {
    pub id: String,
    pub label: String,
    pub request_count: u64,
    pub success_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub total_tokens: u64,
    pub total_cost_usd: String,
}

/// One MCP tool call counter row for an API key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyToolUsageRow {
    pub tool_name: String,
    pub request_count: u64,
    pub success_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

/// `plugins_get_api_key_usage` payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyUsageDetail {
    pub api_key_id: String,
    /// `today` | `last_7_days` | `last_30_days` | `all`.
    pub range: String,
    pub summary: PluginApiKeyUsageSummary,
    pub by_model: Vec<PluginApiKeyUsageBreakdownRow>,
    pub by_channel: Vec<PluginApiKeyUsageBreakdownRow>,
    #[serde(default)]
    pub by_tool: Vec<PluginApiKeyToolUsageRow>,
}

/// Live limit status of one API key (`plugins_get_api_key_limit_status`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginApiKeyLimitStatus {
    pub api_key_id: String,
    pub configured: bool,
    pub exhausted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_config: Option<ApiKeyRateLimitConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<ChannelRateLimitStatus>,
    pub total_cost_usd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_cost_usd: Option<String>,
    pub cost_quota_exhausted: bool,
    pub total_requests: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_requests: Option<u64>,
    pub request_quota_exhausted: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePluginApiKeyInput {
    pub name: String,
    #[serde(default)]
    pub remark: Option<String>,
    /// Optional custom secret. Omitted/`None` generates a random `sk-atb-` key.
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub channel_scope: Option<ApiKeyAccessScope>,
    #[serde(default)]
    pub allowed_channel_ids: Option<Vec<String>>,
    #[serde(default)]
    pub tool_scope: Option<ApiKeyAccessScope>,
    #[serde(default)]
    pub allowed_tool_names: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_ips: Option<Vec<String>>,
    #[serde(default)]
    pub rate_limit: Option<ApiKeyRateLimitConfig>,
    #[serde(default)]
    pub max_total_cost_usd: Option<String>,
    #[serde(default)]
    pub max_total_requests: Option<u64>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePluginApiKeyInput {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub remark: Option<String>,
    /// Optional new custom secret. Omitted/`None` keeps the stored key.
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub channel_scope: Option<ApiKeyAccessScope>,
    #[serde(default)]
    pub allowed_channel_ids: Option<Vec<String>>,
    #[serde(default)]
    pub tool_scope: Option<ApiKeyAccessScope>,
    #[serde(default)]
    pub allowed_tool_names: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_ips: Option<Vec<String>>,
    #[serde(default)]
    pub rate_limit: Option<ApiKeyRateLimitConfig>,
    #[serde(default)]
    pub max_total_cost_usd: Option<String>,
    #[serde(default)]
    pub max_total_requests: Option<u64>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// `plugins_set_api_key_network_access` input.
///
/// Both fields are optional so the UI can flip the switch and edit the
/// allowlist independently; an absent field keeps the stored value.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPluginApiKeyNetworkAccessInput {
    #[serde(default)]
    pub allow_remote: Option<bool>,
    #[serde(default)]
    pub allowed_ips: Option<Vec<String>>,
}

/// Last four characters of a secret, for the masked preview.
pub fn api_key_last4(key: &str) -> String {
    let mut chars = key.trim().chars().rev().take(4).collect::<Vec<_>>();
    chars.reverse();
    chars.into_iter().collect()
}

/// Non-secret prefix shown in masked previews.
///
/// Generated `sk-atb-` keys always keep the standard prefix. Custom keys show
/// their first four characters when long enough to have a meaningful prefix;
/// shorter keys expose no prefix at all.
pub fn api_key_prefix(key: &str) -> String {
    if key.starts_with(API_KEY_PREFIX) {
        return API_KEY_PREFIX.to_string();
    }
    if key.chars().count() > 8 {
        return key.chars().take(4).collect();
    }
    String::new()
}

/// Mask everything but a short recognisable prefix and the final four
/// characters: `sk-atb-••••••••abcd` for generated keys and
/// `<first4>••••••••abcd` (or `••••••••abcd` when short) for custom keys.
pub fn format_api_key_preview(key: &str) -> String {
    format!("{}••••••••{}", api_key_prefix(key), api_key_last4(key))
}

/// Normalize and validate a user-supplied API key secret.
///
/// Keys are trimmed, must be 8..=256 characters long and may only contain
/// visible ASCII characters (`0x21..=0x7E`). Rejecting spaces, newlines,
/// control characters and non-ASCII keeps the secret safe to echo back in HTTP
/// authorization headers.
pub fn normalize_custom_api_key(raw: &str) -> Result<String, String> {
    let key = raw.trim();
    if key.is_empty() {
        return Err("API key cannot be empty".to_string());
    }
    if key.len() < 8 || key.len() > 256 {
        return Err("API key must be between 8 and 256 characters long".to_string());
    }
    if !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(
            "API key may only contain visible ASCII characters without spaces".to_string(),
        );
    }
    Ok(key.to_string())
}

/// Trim, drop empty entries and de-duplicate while keeping the first order.
pub fn normalize_allowed_channel_ids(ids: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut normalized = Vec::new();
    for id in ids {
        let id = id.trim();
        if id.is_empty() || !seen.insert(id.to_string()) {
            continue;
        }
        normalized.push(id.to_string());
    }
    normalized
}

/// Trim, drop empty entries and de-duplicate while keeping the first order.
pub fn normalize_allowed_tool_names(names: &[String]) -> Vec<String> {
    normalize_allowed_channel_ids(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_masks_everything_but_the_last_four_characters() {
        assert_eq!(
            format_api_key_preview("sk-atb-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd"),
            "sk-atb-••••••••abcd"
        );
        assert_eq!(
            format_api_key_preview("my-custom-secret-key-abcd"),
            "my-c••••••••abcd"
        );
        // Short custom keys (<= 8 characters) expose no prefix at all.
        assert_eq!(format_api_key_preview("short"), "••••••••hort");
        // An sk-atb- key keeps its standard prefix even when short.
        assert_eq!(format_api_key_preview("sk-atb-1234"), "sk-atb-••••••••1234");
    }

    #[test]
    fn api_key_prefix_recognizes_generated_and_custom_keys() {
        assert_eq!(api_key_prefix("sk-atb-12345678"), "sk-atb-");
        assert_eq!(api_key_prefix("my-custom-key"), "my-c");
        assert_eq!(api_key_prefix("abcd"), "");
        assert_eq!(api_key_prefix("12345678"), "");
        assert_eq!(api_key_prefix("123456789"), "1234");
    }

    #[test]
    fn custom_api_keys_are_trimmed_and_restricted_to_visible_ascii() {
        assert_eq!(
            normalize_custom_api_key("  my-key_123!  ").unwrap(),
            "my-key_123!"
        );
        assert_eq!(normalize_custom_api_key(&"a".repeat(8)).unwrap().len(), 8);
        assert_eq!(
            normalize_custom_api_key(&"a".repeat(256)).unwrap().len(),
            256
        );

        let too_short = "a".repeat(7);
        let too_long = "a".repeat(257);
        for invalid in [
            "",
            "   ",
            "short",
            too_short.as_str(),
            too_long.as_str(),
            "has space",
            "line\nbreak",
            "tab\tchar1",
            "carriage\rreturn",
            "密钥密钥密钥密钥",
        ] {
            assert!(
                normalize_custom_api_key(invalid).is_err(),
                "expected rejection for {invalid:?}"
            );
        }
    }

    #[test]
    fn allowed_channels_are_trimmed_deduplicated_and_ordered() {
        let ids = vec![
            " channel-a ".to_string(),
            "channel-b".to_string(),
            "channel-a".to_string(),
            "  ".to_string(),
            "channel-c".to_string(),
        ];
        assert_eq!(
            normalize_allowed_channel_ids(&ids),
            vec![
                "channel-a".to_string(),
                "channel-b".to_string(),
                "channel-c".to_string()
            ]
        );
    }

    #[test]
    fn allowed_tool_names_are_trimmed_deduplicated_and_ordered() {
        let names = vec![
            " web_search ".to_string(),
            "web_fetch".to_string(),
            "web_search".to_string(),
            "  ".to_string(),
        ];
        assert_eq!(
            normalize_allowed_tool_names(&names),
            vec!["web_search".to_string(), "web_fetch".to_string()]
        );
    }

    fn record_with(
        channel_scope: Option<ApiKeyAccessScope>,
        allowed_channel_ids: &[&str],
        tool_scope: Option<ApiKeyAccessScope>,
        allowed_tool_names: &[&str],
    ) -> PluginApiKeyRecord {
        PluginApiKeyRecord {
            id: "key-1".to_string(),
            name: "Key".to_string(),
            remark: String::new(),
            key: "sk-atb-test".to_string(),
            enabled: true,
            allowed_channel_ids: allowed_channel_ids
                .iter()
                .map(|value| value.to_string())
                .collect(),
            channel_scope,
            tool_scope,
            allowed_tool_names: allowed_tool_names
                .iter()
                .map(|value| value.to_string())
                .collect(),
            allowed_ips: Vec::new(),
            rate_limit: None,
            max_total_cost_usd: None,
            max_total_requests: None,
            expires_at: None,
            allowed_models: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn legacy_records_derive_channel_and_tool_scopes_safely() {
        // Legacy global key: every channel and every tool.
        let global = record_with(None, &[], None, &[]);
        assert_eq!(global.effective_channel_scope(), ApiKeyAccessScope::All);
        assert_eq!(global.effective_tool_scope(), ApiKeyAccessScope::All);

        // Legacy channel-scoped key: no silent tool elevation.
        let channel_only = record_with(None, &["channel-a"], None, &[]);
        assert_eq!(
            channel_only.effective_channel_scope(),
            ApiKeyAccessScope::Selected
        );
        assert_eq!(channel_only.effective_tool_scope(), ApiKeyAccessScope::None);

        // Legacy key with explicit tool names selects those tools.
        let tool_only = record_with(None, &[], None, &["web_search"]);
        assert_eq!(tool_only.effective_tool_scope(), ApiKeyAccessScope::Selected);

        // Explicit scopes always win.
        let explicit = record_with(
            Some(ApiKeyAccessScope::None),
            &["channel-a"],
            Some(ApiKeyAccessScope::All),
            &[],
        );
        assert_eq!(explicit.effective_channel_scope(), ApiKeyAccessScope::None);
        assert_eq!(explicit.effective_tool_scope(), ApiKeyAccessScope::All);
    }

    #[test]
    fn access_scope_serializes_as_documented_strict_values() {
        assert_eq!(
            serde_json::to_string(&ApiKeyAccessScope::All).unwrap(),
            "\"all\""
        );
        assert_eq!(
            serde_json::to_string(&ApiKeyAccessScope::Selected).unwrap(),
            "\"selected\""
        );
        assert_eq!(
            serde_json::to_string(&ApiKeyAccessScope::None).unwrap(),
            "\"none\""
        );
        assert_eq!(
            serde_json::from_str::<ApiKeyAccessScope>("\"selected\"").unwrap(),
            ApiKeyAccessScope::Selected
        );
        assert!(serde_json::from_str::<ApiKeyAccessScope>("\"All\"").is_err());
    }

    #[test]
    fn api_key_rate_limit_config_normalizes_and_projects_to_channel_config() {
        assert_eq!(normalize_api_key_rate_limit_config(None).unwrap(), None);
        assert_eq!(
            normalize_api_key_rate_limit_config(Some(ApiKeyRateLimitConfig::default())).unwrap(),
            None
        );
        assert_eq!(
            normalize_api_key_rate_limit_config(Some(ApiKeyRateLimitConfig {
                rpm: Some(0),
                rph: Some(0),
                rpd: Some(0),
                tpm: Some(0),
                max_concurrent: Some(0),
                queue_size: Some(0),
                queue_timeout_ms: Some(0),
                ..ApiKeyRateLimitConfig::default()
            }))
            .unwrap(),
            None
        );

        let error = normalize_api_key_rate_limit_config(Some(ApiKeyRateLimitConfig {
            queue_size: Some(2),
            ..ApiKeyRateLimitConfig::default()
        }))
        .unwrap_err();
        assert_eq!(
            error,
            "queueSize and queueTimeoutMs require maxConcurrent to be set"
        );
        let error = normalize_api_key_rate_limit_config(Some(ApiKeyRateLimitConfig {
            max_concurrent: Some(0),
            queue_timeout_ms: Some(100),
            ..ApiKeyRateLimitConfig::default()
        }))
        .unwrap_err();
        assert_eq!(
            error,
            "queueSize and queueTimeoutMs require maxConcurrent to be set"
        );

        let normalized = normalize_api_key_rate_limit_config(Some(ApiKeyRateLimitConfig {
            window_mode: RateLimitWindowMode::Sliding,
            rpm: Some(0),
            rph: Some(5),
            max_concurrent: Some(2),
            queue_size: Some(0),
            queue_timeout_ms: Some(0),
            ..ApiKeyRateLimitConfig::default()
        }))
        .unwrap()
        .unwrap();
        assert_eq!(normalized.window_mode, RateLimitWindowMode::Sliding);
        assert_eq!(normalized.rpm, None);
        assert_eq!(normalized.rph, Some(5));
        assert_eq!(normalized.max_concurrent, Some(2));
        assert_eq!(normalized.queue_size, None);
        assert_eq!(normalized.queue_timeout_ms, None);
        assert!(normalized.is_active());

        let channel = normalized.to_channel_rate_limit_config();
        assert_eq!(channel.scope, RateLimitScope::Channel);
        assert_eq!(channel.window_mode, RateLimitWindowMode::Sliding);
        assert_eq!(channel.rph, Some(5));
        assert_eq!(channel.max_concurrent, Some(2));
        assert!(channel.model_rules.is_empty());
        assert!(!ApiKeyRateLimitConfig::default().is_active());
    }

    #[test]
    fn api_key_rate_limit_config_serializes_without_scope_rps_or_model_rules() {
        let config = ApiKeyRateLimitConfig {
            window_mode: RateLimitWindowMode::Sliding,
            rpm: Some(10),
            max_concurrent: Some(2),
            ..ApiKeyRateLimitConfig::default()
        };
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["windowMode"], "sliding");
        assert_eq!(value["rpm"], 10);
        assert_eq!(value["maxConcurrent"], 2);
        assert!(value.get("scope").is_none());
        assert!(value.get("rps").is_none());
        assert!(value.get("modelRules").is_none());
        assert!(value.get("rph").is_none());

        let parsed: ApiKeyRateLimitConfig =
            serde_json::from_str(r#"{"rph":5}"#).expect("defaults windowMode");
        assert_eq!(parsed.window_mode, RateLimitWindowMode::Fixed);
        assert_eq!(parsed.rph, Some(5));
    }

    #[test]
    fn max_total_cost_normalization_trims_and_strips_trailing_zeros() {
        assert_eq!(normalize_max_total_cost_usd(None).unwrap(), None);
        assert_eq!(normalize_max_total_cost_usd(Some("")).unwrap(), None);
        assert_eq!(normalize_max_total_cost_usd(Some("   ")).unwrap(), None);
        assert_eq!(normalize_max_total_cost_usd(Some("0")).unwrap(), None);
        assert_eq!(normalize_max_total_cost_usd(Some("0.00")).unwrap(), None);
        assert_eq!(normalize_max_total_cost_usd(Some(" 10.00 ")).unwrap(), Some("10".to_string()));
        assert_eq!(normalize_max_total_cost_usd(Some("2.50")).unwrap(), Some("2.5".to_string()));
        assert_eq!(normalize_max_total_cost_usd(Some("0.0500")).unwrap(), Some("0.05".to_string()));
        assert_eq!(
            normalize_max_total_cost_usd(Some("0.0000001")).unwrap(),
            Some("0.0000001".to_string())
        );
        assert_eq!(
            normalize_max_total_cost_usd(Some("-1")).unwrap_err(),
            "maxTotalCostUsd must be greater than or equal to 0"
        );
        assert_eq!(
            normalize_max_total_cost_usd(Some("-0.01")).unwrap_err(),
            "maxTotalCostUsd must be greater than or equal to 0"
        );
        for invalid in ["abc", "NaN", "Infinity", "1e5", "10..5"] {
            assert!(
                normalize_max_total_cost_usd(Some(invalid)).is_err(),
                "expected rejection for {invalid:?}"
            );
        }
    }

    #[test]
    fn max_total_cost_parsing_requires_a_positive_decimal() {
        assert_eq!(parse_max_total_cost_usd(None), None);
        assert_eq!(parse_max_total_cost_usd(Some("")), None);
        assert_eq!(parse_max_total_cost_usd(Some("0")), None);
        assert_eq!(parse_max_total_cost_usd(Some("-2")), None);
        assert_eq!(parse_max_total_cost_usd(Some("not-a-number")), None);
        assert_eq!(
            parse_max_total_cost_usd(Some("2.5")),
            Some(Decimal::from_str("2.5").unwrap())
        );
    }

    #[test]
    fn max_total_requests_zero_clears_the_quota() {
        assert_eq!(normalize_max_total_requests(None), None);
        assert_eq!(normalize_max_total_requests(Some(0)), None);
        assert_eq!(normalize_max_total_requests(Some(1)), Some(1));
        assert_eq!(normalize_max_total_requests(Some(100)), Some(100));
    }

    #[test]
    fn expires_at_normalization_clears_blank_and_converts_to_utc() {
        assert_eq!(normalize_expires_at(None).unwrap(), None);
        assert_eq!(normalize_expires_at(Some("")).unwrap(), None);
        assert_eq!(normalize_expires_at(Some("   ")).unwrap(), None);
        assert_eq!(
            normalize_expires_at(Some(" 2026-12-31T08:00:00+08:00 ")).unwrap(),
            Some("2026-12-31T00:00:00Z".to_string())
        );
        assert_eq!(
            normalize_expires_at(Some("2026-12-31T00:00:00.987Z")).unwrap(),
            Some("2026-12-31T00:00:00Z".to_string())
        );
        let error = normalize_expires_at(Some("not-a-date")).unwrap_err();
        assert!(error.contains("RFC3339"), "{error}");
    }

    #[test]
    fn allowed_models_are_trimmed_lowercased_deduplicated_and_ordered() {
        let models = vec![
            " GPT-4o ".to_string(),
            "gpt-4o*".to_string(),
            "gpt-4o".to_string(),
            "  ".to_string(),
            "Claude-*".to_string(),
        ];
        assert_eq!(
            normalize_allowed_models(&models),
            vec!["gpt-4o", "gpt-4o*", "claude-*"]
        );
    }
}
