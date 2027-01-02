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

pub mod brute_force;
pub mod commands;
pub mod ip_filter;
pub mod runtime;
pub mod store;
pub mod types;
pub mod usage;

pub use brute_force::{
    ip_ban_disabled_by_env, normalize_ban_reason, normalize_gateway_brute_force_config,
    normalize_ip_ban_scope, GatewayBruteForceConfig, IpBanEntry, IpBruteForceGuard,
    PersistedGatewayIpBanState, PersistedIpBanRecord, DEFAULT_BRUTE_FORCE_BAN_SECS,
    DEFAULT_BRUTE_FORCE_THRESHOLD, DEFAULT_BRUTE_FORCE_WINDOW_SECS,
    DEFAULT_GATEWAY_BAN_MINUTES, ENV_IP_BAN_DISABLE, GATEWAY_IP_BANS_SETTINGS_ID,
    IP_BAN_SCOPE_ALL, IP_BAN_SCOPE_GATEWAY, IP_BAN_SCOPE_PANEL,
    IP_BAN_SOURCE_GATEWAY_API_KEY, IP_BAN_SOURCE_MANUAL, IP_BAN_SOURCE_PANEL_LOGIN,
    MAX_TRACKED_IPS,
};
pub use ip_filter::{IpAllowlist, is_loopback_ip, unmap_ip};
pub use runtime::{ApiKeyAuthError, ApiKeyQuotaRejection, ApiKeyRuntime, AuthenticatedApiKey};
pub use types::{
    format_api_key_preview, ApiKeyRateLimitConfig, CreatePluginApiKeyInput,
    PluginApiKeyCreatedView, PluginApiKeyLimitStatus, PluginApiKeyListResponse,
    PluginApiKeyRecord, PluginApiKeyToolUsageRow, PluginApiKeyUsageBreakdownRow,
    PluginApiKeyUsageDetail, PluginApiKeyUsageSummary, PluginApiKeyView,
    SetPluginApiKeyNetworkAccessInput, UpdatePluginApiKeyInput,
};
