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
    /// Provider ids this key may use. Empty means every channel.
    #[serde(default)]
    pub allowed_channel_ids: Vec<String>,
    /// Source IPs / CIDR networks this key may connect from. Empty means any
    /// address; loopback connections are always exempt.
    #[serde(default)]
    pub allowed_ips: Vec<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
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
    pub allowed_channel_ids: Vec<String>,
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
    #[serde(default)]
    pub allowed_channel_ids: Option<Vec<String>>,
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
    #[serde(default)]
    pub allowed_channel_ids: Option<Vec<String>>,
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

/// `sk-atb-••••••••abcd`: the prefix plus the final four characters.
pub fn format_api_key_preview(key: &str) -> String {
    format!("{API_KEY_PREFIX}••••••••{}", api_key_last4(key))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_masks_everything_but_the_last_four_characters() {
        assert_eq!(
            format_api_key_preview("sk-atb-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd"),
            "sk-atb-••••••••abcd"
        );
        assert_eq!(format_api_key_preview("short"), "sk-atb-••••••••hort");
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
}
