//! Serializable shapes for the plugin gateway API keys.
//!
//! The stored record is only ever read by the backend; every command and every
//! Control API response returns a [`PluginApiKeyView`] that carries the masked
//! preview instead of the plaintext secret. The plaintext key leaves the
//! backend only from creation, rotation and the explicit reveal command.

use serde::{Deserialize, Serialize};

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
}
