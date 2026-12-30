//! Gateway plugin API keys.
//!
//! Keys are persisted as `plugin_entity` rows under the `api_key` kind. A
//! process-wide [`ApiKeyRuntime`] caches the global switch and every secret so
//! the gateway hot path pays one atomic load when authentication is disabled.
//! The plaintext secret never appears in frontend list shapes: views carry a
//! masked preview, and only creation / rotation / the explicit reveal command
//! return the real key.
//!
//! The same runtime caches the network policy: whether non-local connections
//! are allowed and the global source IP / CIDR allowlist. [`ip_filter`]
//! implements the parsing and matching with the standard library only.

pub mod commands;
pub mod ip_filter;
pub mod runtime;
pub mod store;
pub mod types;
pub mod usage;

pub use ip_filter::{IpAllowlist, is_loopback_ip, unmap_ip};
pub use runtime::{ApiKeyAuthError, ApiKeyQuotaRejection, ApiKeyRuntime, AuthenticatedApiKey};
pub use types::{
    format_api_key_preview, ApiKeyRateLimitConfig, CreatePluginApiKeyInput,
    PluginApiKeyCreatedView, PluginApiKeyLimitStatus, PluginApiKeyListResponse,
    PluginApiKeyRecord, PluginApiKeyUsageBreakdownRow, PluginApiKeyUsageDetail,
    PluginApiKeyUsageSummary, PluginApiKeyView, SetPluginApiKeyNetworkAccessInput,
    UpdatePluginApiKeyInput,
};
