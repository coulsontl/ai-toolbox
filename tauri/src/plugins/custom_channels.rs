//! User-defined custom channels.
//!
//! A custom channel is a plain OpenAI / Anthropic / Gemini upstream endpoint
//! the user configures with its own base URL and API key. Unlike Magpie
//! plugins it never needs the Bun host: the gateway resolves the endpoint from
//! SQLite and speaks the selected protocol directly over HTTP.
//!
//! Records live in the existing `plugin_entity` table under
//! [`PluginEntityKind::CustomChannel`], so there is no new physical table and
//! no migration. This module owns the storage layer, the Tauri commands, the
//! gateway-side endpoint resolution shared by the direct plugin route / model
//! router / takeover paths, and the virtual provider row consumed by the CLI
//! integration commands.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::Utc;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use crate::host::{AppHandle, Emitter, Manager, State};

use crate::coding::open_code::models_api::{
    self, ApiType, ConnectivityApiFormat, ConnectivityTestRequest, FetchModelsRequest,
    FetchModelsResponse,
};
use crate::coding::proxy_gateway::self_loop;
use crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{
    CustomBodyOverride, CustomBodyOverrideMatch, CustomHeaderOverride, CustomTransformOptions,
    ReasoningEffortMappingRule,
};
use crate::db::helpers::{db_delete, db_get, db_list, db_put};
use crate::db::schema::{DbTable, OrderDirection, OrderField, OrderSpec, PluginEntityKind};
use crate::db::SqliteDbState;
use crate::http_client;
use crate::plugins::gateway_bridge::{PluginModelInfo, PluginProviderEndpoint, PluginProviderRow};
use crate::plugins::model_router;
use crate::plugins::paths::PluginPaths;
use crate::plugins::test_runs::{append_test_run, TestRunRecord, TestRunRequest, TestRunResponse};
use crate::plugins::types::{normalize_channel_tags, normalize_channel_tags_lenient};
use super::channel_rate_limit::{
    bump_rate_limit_config_generation, normalize_rate_limit_config, ChannelRateLimitConfig,
};
use crate::plugins::PluginManagerState;
use crate::settings::proxy_pool::{normalize_proxy_selection, ProxySelection};
use super::channel_usage::types::{CustomChannelUsageQueryConfig, CustomChannelUsageQueryView};

/// Plugin spec every custom channel is published under.
pub const CUSTOM_CHANNEL_PLUGIN_SPEC: &str = "builtin:custom-channel";
/// Every custom channel id starts with this prefix.
pub const CUSTOM_CHANNEL_ID_PREFIX: &str = "custom-";

const PROTOCOL_OPENAI_CHAT: &str = "openai-chat";
const PROTOCOL_OPENAI_RESPONSES: &str = "openai-responses";
const PROTOCOL_ANTHROPIC: &str = "anthropic";
const PROTOCOL_GEMINI: &str = "gemini";
pub const PROTOCOL_OPENAI_EMBEDDINGS: &str = "openai-embeddings";
pub const PROTOCOL_JINA_EMBEDDINGS: &str = "jina-embeddings";
pub const PROTOCOL_GEMINI_EMBEDDINGS: &str = "gemini-embeddings";
pub const PROTOCOL_JINA_RERANK: &str = "jina-rerank";
pub const PROTOCOL_TYPESAFE_SYSTEMONE: &str = "typesafe-systemone";
pub const PROTOCOL_OPENAI_DECISIONS: &str = "openai-decisions";
pub const PROTOCOL_OPENAI_IMAGE_GENERATION: &str = "openai-image-generation";
pub const PROTOCOL_OPENAI_IMAGE_EDIT: &str = "openai-image-edit";
pub const PROTOCOL_OPENAI_VIDEO: &str = "openai-video";
pub const PROTOCOL_SEEDANCE_VIDEO: &str = "seedance-video";
pub const PROTOCOL_OPENAI_AUDIO_SPEECH: &str = "openai-audio-speech";
pub const PROTOCOL_OPENAI_AUDIO_TRANSCRIPTIONS: &str = "openai-audio-transcriptions";
pub const PROTOCOL_OPENAI_AUDIO_TRANSLATIONS: &str = "openai-audio-translations";

/// Every canonical protocol a custom channel endpoint may declare. Chat
/// protocols are the first four; the rest cover non-chat endpoints such as
/// embeddings, rerank, decisions and image generation.
pub const SUPPORTED_PROTOCOLS: &[&str] = &[
    PROTOCOL_OPENAI_CHAT,
    PROTOCOL_OPENAI_RESPONSES,
    PROTOCOL_ANTHROPIC,
    PROTOCOL_GEMINI,
    PROTOCOL_OPENAI_EMBEDDINGS,
    PROTOCOL_JINA_EMBEDDINGS,
    PROTOCOL_GEMINI_EMBEDDINGS,
    PROTOCOL_JINA_RERANK,
    PROTOCOL_TYPESAFE_SYSTEMONE,
    PROTOCOL_OPENAI_DECISIONS,
    PROTOCOL_OPENAI_IMAGE_GENERATION,
    PROTOCOL_OPENAI_IMAGE_EDIT,
    PROTOCOL_OPENAI_VIDEO,
    PROTOCOL_SEEDANCE_VIDEO,
    PROTOCOL_OPENAI_AUDIO_SPEECH,
    PROTOCOL_OPENAI_AUDIO_TRANSCRIPTIONS,
    PROTOCOL_OPENAI_AUDIO_TRANSLATIONS,
];

/// The four Chat protocols, i.e. the protocols a CLI takeover can speak.
pub const CHAT_PROTOCOLS: &[&str] = &[
    PROTOCOL_OPENAI_CHAT,
    PROTOCOL_OPENAI_RESPONSES,
    PROTOCOL_ANTHROPIC,
    PROTOCOL_GEMINI,
];

const DEFAULT_CONNECTIVITY_PROMPT: &str = "Reply with OK.";

fn default_true() -> bool {
    true
}

fn default_key_strategy() -> String {
    super::credential_schedule::DEFAULT_SCHEDULE_STRATEGY.to_string()
}

/// Split a user-entered API key list into individual keys.
///
/// Accepts ASCII and full-width commas as well as newlines (either kind of
/// line ending); every entry is trimmed and empty entries are dropped.
/// Duplicates are removed while preserving first-seen order.
pub fn parse_api_keys(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    raw.split([',', '，', '\n', '\r'])
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .filter(|key| seen.insert(key.to_string()))
        .map(str::to_string)
        .collect()
}

/// One model exposed by a custom channel.
///
/// `api_id` is the vendor's own id for the same model when it differs from the
/// public id (`id`); the gateway sends `api_id` upstream when it is set.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelModel {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub api_id: String,
}

/// One upstream model returned by discovery, as consumed by the sync helpers.
pub type CustomChannelFetchedModel = models_api::FetchedModel;

/// One protocol-specific endpoint override for a custom channel.
///
/// `base_url` and `path` are optional: a blank `base_url` inherits the
/// channel's primary base URL, and a blank `path` falls back to the protocol's
/// default request path. A non-blank `path` is always relative to the endpoint
/// base URL and must start with `/`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelEndpointOverride {
    pub protocol: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub path: String,
}

/// Per-model protocol preference.
///
/// When `enabled` is true every protocol must be configured on the channel
/// (its primary protocol or an explicit endpoint override). Disabled rules are
/// kept as drafts so endpoint removal is never silently blocked by them.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelModelProtocol {
    pub model: String,
    pub protocols: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Input for automatic endpoint detection.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectCustomChannelEndpointsInput {
    #[serde(default)]
    pub id: Option<String>,
    /// Kept for payload compatibility; detection always probes every
    /// supported protocol.
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Optional probe model; when blank a protocol-family model is used.
    #[serde(default)]
    pub model: Option<String>,
}

/// Detection outcome for one protocol.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DetectedCustomChannelEndpoint {
    pub protocol: String,
    pub supported: bool,
    /// HTTP status code, or 0 when no HTTP response was received.
    pub status_code: u16,
    /// One of `supported`, `not_found`, `auth_error`, `rate_limited`,
    /// `server_error`, `unreachable`, `invalid_request`.
    pub reason: String,
}

/// Detection result for all supported protocols.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DetectCustomChannelEndpointsResult {
    pub endpoints: Vec<DetectedCustomChannelEndpoint>,
}

/// The full stored record. The API key never leaves the backend through this
/// shape: commands return [`CustomChannelView`] instead.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelRecord {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    /// First configured key. Kept so records written before multi-key support
    /// keep working unchanged; new writes also fill `api_keys`.
    pub api_key: String,
    /// Every configured key, in user order. Empty on legacy records.
    #[serde(default)]
    pub api_keys: Vec<String>,
    /// Account scheduling strategy for the keys; `round_robin` by default.
    #[serde(default = "default_key_strategy")]
    pub key_strategy: String,
    /// Keys the user turned off in Key Management. They stay stored (and are
    /// returned in plaintext to the desktop UI) but are never scheduled.
    #[serde(default)]
    pub disabled_api_keys: Vec<String>,
    /// Ordered upstream request-header overrides for this channel.
    #[serde(default)]
    pub header_overrides: Vec<CustomHeaderOverride>,
    /// Ordered final-body overrides for this channel.
    #[serde(default)]
    pub body_overrides: Vec<CustomBodyOverride>,
    /// Request-shape normalizations for this channel.
    #[serde(default)]
    pub transform_options: CustomTransformOptions,
    /// Protocol-specific endpoint overrides. The channel's primary protocol
    /// always stays first in the effective endpoint list.
    #[serde(default)]
    pub endpoints: Vec<CustomChannelEndpointOverride>,
    /// Per-model protocol preferences that narrow the endpoint candidates.
    #[serde(default)]
    pub model_protocols: Vec<CustomChannelModelProtocol>,
    /// User-defined channel tags.
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub models: Vec<CustomChannelModel>,
    /// Whether the background scheduler periodically fetches and merges upstream models.
    #[serde(default)]
    pub auto_sync_models: bool,
    /// Optional regex applied during auto-sync / manual sync; empty matches all fetched models.
    #[serde(default)]
    pub auto_sync_model_pattern: String,
    /// RFC3339 timestamp of the last completed auto-sync, managed by the backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_auto_sync_at: Option<String>,
    /// Optional usage/balance query configuration (built-in adapter or
    /// declarative JSON-path expression). Legacy records deserialize as None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_query: Option<CustomChannelUsageQueryConfig>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub remark: String,
    /// Per-channel proxy selection override.
    #[serde(default)]
    pub proxy: Option<ProxySelection>,
    /// Per-channel rate limit configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<ChannelRateLimitConfig>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

impl CustomChannelRecord {
    /// The keys this record actually authenticates with. Legacy records that
    /// only carry `api_key` (possibly a comma-separated list) are parsed on the
    /// fly so no migration is needed.
    pub fn effective_api_keys(&self) -> Vec<String> {
        if !self.api_keys.is_empty() {
            self.api_keys.clone()
        } else {
            parse_api_keys(&self.api_key)
        }
    }

    /// Keys the gateway is allowed to schedule: every effective key except the
    /// ones the user disabled. Falls back to all keys when the disabled list
    /// hides everything, so a stale record can never make the channel unusable.
    pub fn active_api_keys(&self) -> Vec<String> {
        let keys = self.effective_api_keys();
        let disabled: HashSet<&str> = self.disabled_api_keys.iter().map(String::as_str).collect();
        let active: Vec<String> = keys
            .iter()
            .filter(|key| !disabled.contains(key.as_str()))
            .cloned()
            .collect();
        if active.is_empty() {
            keys
        } else {
            active
        }
    }
}

/// Custom channel as the desktop frontend sees it.
///
/// The plaintext keys are deliberately included (the desktop UI owns the Key
/// Management modal), so this shape must never be logged or returned from the
/// Control API. Masked previews are kept for compact list rendering.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelView {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub has_api_key: bool,
    /// Masked preview of the first key (empty when the channel has none).
    pub api_key_preview: String,
    /// How many keys the channel stores.
    pub key_count: usize,
    /// Masked previews of every key, in stored order.
    pub api_key_previews: Vec<String>,
    /// Plaintext keys in stored order (desktop Key Management only).
    pub api_keys: Vec<String>,
    /// Stored keys the user disabled; always a subset of `api_keys`.
    pub disabled_api_keys: Vec<String>,
    /// Ordered header override operations.
    pub header_overrides: Vec<CustomHeaderOverride>,
    /// Ordered final-body override operations.
    pub body_overrides: Vec<CustomBodyOverride>,
    /// Request-shape normalizations applied before body overrides.
    pub transform_options: CustomTransformOptions,
    /// Protocol-specific endpoint overrides.
    pub endpoints: Vec<CustomChannelEndpointOverride>,
    /// Per-model protocol preferences.
    pub model_protocols: Vec<CustomChannelModelProtocol>,
    /// Normalized user-defined channel tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Canonical scheduling strategy of the keys.
    pub key_strategy: String,
    pub models: Vec<CustomChannelModel>,
    /// Whether the background scheduler periodically fetches and merges models.
    pub auto_sync_models: bool,
    /// Optional regex filter applied to fetched model ids; empty matches all.
    pub auto_sync_model_pattern: String,
    /// RFC3339 timestamp of the last completed auto-sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_auto_sync_at: Option<String>,
    /// Sanitized usage/balance query configuration; credentials are reduced to
    /// booleans and masked previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_query: Option<CustomChannelUsageQueryView>,
    pub enabled: bool,
    pub remark: String,
    /// Per-channel proxy selection override.
    #[serde(default)]
    pub proxy: Option<ProxySelection>,
    /// Per-channel rate limit configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<ChannelRateLimitConfig>,
    pub referenced_route_count: usize,
    pub created_at: String,
    pub updated_at: String,
}

/// Create payload.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelCreateInput {
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    /// One or more keys separated by commas / full-width commas / newlines.
    pub api_key: String,
    #[serde(default)]
    pub key_strategy: Option<String>,
    #[serde(default)]
    pub header_overrides: Option<Vec<CustomHeaderOverride>>,
    #[serde(default)]
    pub body_overrides: Option<Vec<CustomBodyOverride>>,
    #[serde(default)]
    pub transform_options: Option<CustomTransformOptions>,
    /// Protocol-specific endpoint overrides.
    #[serde(default)]
    pub endpoints: Option<Vec<CustomChannelEndpointOverride>>,
    /// Per-model protocol preferences.
    #[serde(default)]
    pub model_protocols: Option<Vec<CustomChannelModelProtocol>>,
    /// User-defined tags to store on the new channel.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub models: Vec<CustomChannelModel>,
    /// Whether the background scheduler periodically refreshes this channel's models.
    #[serde(default)]
    pub auto_sync_models: Option<bool>,
    /// Optional regex filter applied to fetched model ids.
    #[serde(default)]
    pub auto_sync_model_pattern: Option<String>,
    /// Optional initial usage/balance query configuration.
    #[serde(default)]
    pub usage_query: Option<CustomChannelUsageQueryConfig>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub remark: Option<String>,
    /// Per-channel proxy selection override.
    #[serde(default)]
    pub proxy: Option<ProxySelection>,
    /// Optional initial rate limit configuration.
    #[serde(default)]
    pub rate_limit: Option<ChannelRateLimitConfig>,
}

/// Partial update payload. Omitted fields keep their stored value; an omitted
/// or blank `api_key` keeps the stored key (the user cannot read it back).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelUpdateInput {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    /// One or more keys separated by commas / full-width commas / newlines.
    /// Omitted or blank keeps the stored keys.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Replaces the whole key list. When both `api_key` and `api_keys` are
    /// present, `api_keys` wins.
    #[serde(default)]
    pub api_keys: Option<Vec<String>>,
    /// Replaces the disabled-key list. Entries that are not part of the final
    /// key list are dropped; disabling every key is rejected.
    #[serde(default)]
    pub disabled_api_keys: Option<Vec<String>>,
    #[serde(default)]
    pub key_strategy: Option<String>,
    #[serde(default)]
    pub header_overrides: Option<Vec<CustomHeaderOverride>>,
    #[serde(default)]
    pub body_overrides: Option<Vec<CustomBodyOverride>>,
    #[serde(default)]
    pub transform_options: Option<CustomTransformOptions>,
    /// Replaces the whole endpoint override list.
    #[serde(default)]
    pub endpoints: Option<Vec<CustomChannelEndpointOverride>>,
    /// Replaces the whole per-model protocol list.
    #[serde(default)]
    pub model_protocols: Option<Vec<CustomChannelModelProtocol>>,
    /// Replaces the tag list; omitted keeps the stored tags, `Some([])` clears.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub models: Option<Vec<CustomChannelModel>>,
    /// Whether the background scheduler periodically refreshes this channel's models.
    #[serde(default)]
    pub auto_sync_models: Option<bool>,
    /// Optional regex filter applied to fetched model ids.
    #[serde(default)]
    pub auto_sync_model_pattern: Option<String>,
    /// Optional usage/balance query configuration. Omitted keeps the stored
    /// configuration unchanged (including stored credentials).
    #[serde(default)]
    pub usage_query: Option<CustomChannelUsageQueryConfig>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub remark: Option<String>,
    /// Per-channel proxy selection override. Omitted keeps the stored value;
    /// `inherit` clears it.
    #[serde(default)]
    pub proxy: Option<ProxySelection>,
    /// Per-channel rate limit configuration. Omitted keeps the stored value;
    /// an all-empty configuration clears it.
    #[serde(default)]
    pub rate_limit: Option<ChannelRateLimitConfig>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCustomChannelResult {
    pub id: String,
    pub referenced_route_count: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchCustomChannelModelsInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestCustomChannelModelInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    pub model_id: String,
    #[serde(default)]
    pub api_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelModelTestResult {
    pub model_id: String,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Run one model sync against an upstream channel.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCustomChannelModelsInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub existing_models: Option<Vec<CustomChannelModel>>,
    /// When true and `id` is provided, persist merged models and update `last_auto_sync_at`.
    #[serde(default)]
    pub persist: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomChannelSyncModelsResult {
    pub fetched_count: usize,
    pub matched_count: usize,
    pub added_count: usize,
    pub models: Vec<CustomChannelModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<CustomChannelView>,
}

/// The resolved direct-HTTP endpoint for one custom channel model request.
#[derive(Clone, Debug)]
pub struct CustomChannelEndpoint {
    pub provider_id: String,
    pub provider_name: String,
    pub base_url: String,
    /// First active key; the gateway may switch to another entry of `api_keys`.
    pub api_key: String,
    /// Every enabled key, so retries never re-read the database. Disabled keys
    /// are already filtered out.
    pub api_keys: Vec<String>,
    /// Canonical key scheduling strategy.
    pub key_strategy: String,
    /// Header overrides applied to every upstream request.
    pub header_overrides: Vec<CustomHeaderOverride>,
    /// Final-body overrides applied to every upstream request.
    pub body_overrides: Vec<CustomBodyOverride>,
    /// Request-shape normalizations applied before `body_overrides`.
    pub transform_options: CustomTransformOptions,
    pub protocol: String,
    pub target_protocol: AiProtocol,
    pub npm: String,
    /// A protocol-specific request path override. `None` keeps the gateway's
    /// default path for the target protocol.
    pub custom_path: Option<String>,
    /// The vendor's own model id, when the record maps the requested model to
    /// a different upstream id.
    pub upstream_model_id: Option<String>,
    pub models: Vec<CustomChannelModel>,
    /// Per-channel proxy selection override, applied to gateway requests.
    pub proxy: Option<ProxySelection>,
    /// Per-channel rate limit configuration, applied by the gateway.
    pub rate_limit: Option<ChannelRateLimitConfig>,
}

/// One gateway channel endpoint: either the Bun-hosted plugin bridge or a
/// custom channel spoken directly over HTTP.
#[derive(Clone, Debug)]
pub enum ChannelEndpoint {
    PluginHost(PluginProviderEndpoint),
    DirectHttp(CustomChannelEndpoint),
}

/// Everything the gateway needs to rotate a custom channel's API keys.
///
/// Built from [`CustomChannelEndpoint`] before the request is sent so retries
/// never have to re-read the database.
#[derive(Clone, Debug)]
pub struct CustomChannelKeyPlan {
    pub provider_id: String,
    pub key_strategy: String,
    pub api_keys: Vec<String>,
    pub rate_limit: Option<ChannelRateLimitConfig>,
}

impl CustomChannelKeyPlan {
    pub fn from_endpoint(endpoint: &CustomChannelEndpoint) -> Self {
        Self {
            provider_id: endpoint.provider_id.clone(),
            key_strategy: endpoint.key_strategy.clone(),
            api_keys: endpoint.api_keys.clone(),
            rate_limit: endpoint.rate_limit.clone(),
        }
    }
}

fn custom_channel_key_router() -> &'static super::credential_schedule::CredentialSlotRouter {
    static ROUTER: OnceLock<super::credential_schedule::CredentialSlotRouter> = OnceLock::new();
    ROUTER.get_or_init(super::credential_schedule::CredentialSlotRouter::new)
}

/// Pick the API key one custom-channel request starts on.
pub fn select_custom_channel_key(
    provider_id: &str,
    key_strategy: &str,
    session_key: Option<&str>,
    api_keys: &[String],
) -> Option<String> {
    custom_channel_key_router().select(
        provider_id,
        super::credential_schedule::ChannelScheduleStrategy::from_name_or_default(key_strategy),
        session_key,
        api_keys,
    )
}

/// Skip one API key after a 401 / 429 from the vendor.
pub fn mark_custom_channel_key_cooldown(provider_id: &str, api_key: &str, duration: Duration) {
    custom_channel_key_router().mark_cooldown(provider_id, api_key, duration);
}

/// Whether `api_key` of `provider_id` is currently cooling down after an
/// upstream 401 / 429.
pub fn is_custom_channel_key_cooling(provider_id: &str, api_key: &str) -> bool {
    custom_channel_key_router().is_cooling(provider_id, api_key.trim())
}

/// Record a successful custom-channel request so `round_robin_on_success`
/// advances and `sticky` renews its session binding.
pub fn record_custom_channel_key_success(
    provider_id: &str,
    key_strategy: &str,
    session_key: Option<&str>,
    api_key: &str,
) {
    custom_channel_key_router().record_success(
        provider_id,
        super::credential_schedule::ChannelScheduleStrategy::from_name_or_default(key_strategy),
        session_key,
        api_key,
    );
}

/// Drop the sticky API-key binding of `(provider_id, session_key)`.
pub fn clear_custom_channel_key_sticky(provider_id: &str, session_key: &str) -> bool {
    custom_channel_key_router().clear_sticky(provider_id, session_key)
}

fn table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::CustomChannel)
}

fn now_managed_timestamps(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        // The row columns own these; keeping stale copies in the payload would
        // freeze `updated_at` and let a write reuse an old creation time.
        object.remove("id");
        object.remove("createdAt");
        object.remove("updatedAt");
    }
}

fn record_to_value(record: &CustomChannelRecord) -> Result<Value, String> {
    let mut value = serde_json::to_value(record)
        .map_err(|error| format!("Failed to serialize custom channel: {error}"))?;
    now_managed_timestamps(&mut value);
    Ok(value)
}

fn record_from_value(value: Value) -> Result<CustomChannelRecord, String> {
    let created_at = value
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let updated_at = value
        .get("updated_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut record: CustomChannelRecord = serde_json::from_value(value)
        .map_err(|error| format!("Failed to decode custom channel: {error}"))?;
    record.created_at = created_at;
    record.updated_at = updated_at;
    Ok(record)
}

/// Whether a provider id / plugin spec denotes a custom channel.
///
/// A non-empty plugin spec is authoritative: only the built-in custom-channel
/// spec may claim a provider. Without a spec the reserved id prefix decides.
pub fn is_custom_provider(provider_id: &str, plugin_spec: Option<&str>) -> bool {
    if let Some(spec) = plugin_spec {
        let spec = spec.trim();
        if !spec.is_empty() {
            return spec == CUSTOM_CHANNEL_PLUGIN_SPEC;
        }
    }
    provider_id.trim().starts_with(CUSTOM_CHANNEL_ID_PREFIX)
}

/// Normalize a protocol string to its canonical spelling.
///
/// Accepts every canonical protocol plus the AxonHub slash aliases (for
/// example `openai/embeddings` or `openai/chat_completions`).
pub fn normalize_protocol(protocol: &str) -> Result<&'static str, String> {
    let normalized = protocol.trim().to_ascii_lowercase();
    match normalized.as_str() {
        PROTOCOL_OPENAI_CHAT | "openai/chat_completions" => Ok(PROTOCOL_OPENAI_CHAT),
        PROTOCOL_OPENAI_RESPONSES | "openai/responses" => Ok(PROTOCOL_OPENAI_RESPONSES),
        PROTOCOL_ANTHROPIC | "anthropic/messages" => Ok(PROTOCOL_ANTHROPIC),
        PROTOCOL_GEMINI | "gemini/contents" => Ok(PROTOCOL_GEMINI),
        PROTOCOL_OPENAI_EMBEDDINGS | "openai/embeddings" => Ok(PROTOCOL_OPENAI_EMBEDDINGS),
        PROTOCOL_JINA_EMBEDDINGS | "jina/embeddings" => Ok(PROTOCOL_JINA_EMBEDDINGS),
        PROTOCOL_GEMINI_EMBEDDINGS | "gemini/embeddings" => Ok(PROTOCOL_GEMINI_EMBEDDINGS),
        PROTOCOL_JINA_RERANK | "jina/rerank" => Ok(PROTOCOL_JINA_RERANK),
        PROTOCOL_TYPESAFE_SYSTEMONE | "typesafe/systemone" => Ok(PROTOCOL_TYPESAFE_SYSTEMONE),
        PROTOCOL_OPENAI_DECISIONS | "openai/decisions" => Ok(PROTOCOL_OPENAI_DECISIONS),
        PROTOCOL_OPENAI_IMAGE_GENERATION | "openai/image_generation" => {
            Ok(PROTOCOL_OPENAI_IMAGE_GENERATION)
        }
        PROTOCOL_OPENAI_IMAGE_EDIT | "openai/image_edit" => Ok(PROTOCOL_OPENAI_IMAGE_EDIT),
        PROTOCOL_OPENAI_VIDEO | "openai/video" => Ok(PROTOCOL_OPENAI_VIDEO),
        PROTOCOL_SEEDANCE_VIDEO | "seedance/video" => Ok(PROTOCOL_SEEDANCE_VIDEO),
        PROTOCOL_OPENAI_AUDIO_SPEECH | "openai/audio_speech" => Ok(PROTOCOL_OPENAI_AUDIO_SPEECH),
        PROTOCOL_OPENAI_AUDIO_TRANSCRIPTIONS | "openai/audio_transcriptions" => {
            Ok(PROTOCOL_OPENAI_AUDIO_TRANSCRIPTIONS)
        }
        PROTOCOL_OPENAI_AUDIO_TRANSLATIONS | "openai/audio_translations" => {
            Ok(PROTOCOL_OPENAI_AUDIO_TRANSLATIONS)
        }
        other => Err(format!(
            "Unsupported custom channel protocol '{other}'; expected {}",
            SUPPORTED_PROTOCOLS.join(", ")
        )),
    }
}

/// npm package the selected wire protocol runs on.
///
/// Only the Chat protocols have a CLI wire package; non-chat protocols return
/// `None`.
pub fn protocol_npm(protocol: &str) -> Option<&'static str> {
    match normalize_protocol(protocol).ok()? {
        PROTOCOL_OPENAI_CHAT => Some("@ai-sdk/openai-compatible"),
        PROTOCOL_OPENAI_RESPONSES => Some("@ai-sdk/openai"),
        PROTOCOL_ANTHROPIC => Some("@ai-sdk/anthropic"),
        PROTOCOL_GEMINI => Some("@ai-sdk/google"),
        _ => None,
    }
}

/// Gateway wire protocol the selected channel protocol speaks.
///
/// Only the Chat protocols map to a chat [`AiProtocol`]; non-chat protocols
/// return `None`.
pub fn protocol_ai_protocol(protocol: &str) -> Option<AiProtocol> {
    match normalize_protocol(protocol).ok()? {
        PROTOCOL_OPENAI_CHAT => Some(AiProtocol::OpenAiChat),
        PROTOCOL_OPENAI_RESPONSES => Some(AiProtocol::OpenAiResponses),
        PROTOCOL_ANTHROPIC => Some(AiProtocol::AnthropicMessages),
        PROTOCOL_GEMINI => Some(AiProtocol::GeminiNative),
        _ => None,
    }
}

/// The gateway request type a route or model router entry is serving.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GatewayRequestType {
    Chat,
    Embedding,
    Rerank,
    SystemOne,
    Decisions,
    ImageGeneration,
    ImageEdit,
    Video,
    AudioSpeech,
    AudioTranscriptions,
    AudioTranslations,
}

impl GatewayRequestType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Embedding => "embedding",
            Self::Rerank => "rerank",
            Self::SystemOne => "systemone",
            Self::Decisions => "decisions",
            Self::ImageGeneration => "image_generation",
            Self::ImageEdit => "image_edit",
            Self::Video => "video",
            Self::AudioSpeech => "audio_speech",
            Self::AudioTranscriptions => "audio_transcriptions",
            Self::AudioTranslations => "audio_translations",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "chat" => Some(Self::Chat),
            "embedding" => Some(Self::Embedding),
            "rerank" => Some(Self::Rerank),
            "systemone" | "system_one" => Some(Self::SystemOne),
            "decisions" => Some(Self::Decisions),
            "image_generation" | "image" => Some(Self::ImageGeneration),
            "image_edit" => Some(Self::ImageEdit),
            "video" | "video_generation" => Some(Self::Video),
            "audio_speech" => Some(Self::AudioSpeech),
            "audio_transcriptions" => Some(Self::AudioTranscriptions),
            "audio_translations" => Some(Self::AudioTranslations),
            _ => None,
        }
    }

    /// The `model_router` model type this request type maps to.
    pub fn model_route_type(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Embedding => "embedding",
            Self::Rerank => "rerank",
            Self::SystemOne => "systemone",
            Self::Decisions => "decisions",
            Self::ImageGeneration | Self::ImageEdit => "image",
            Self::Video => "video",
            Self::AudioSpeech | Self::AudioTranscriptions | Self::AudioTranslations => "audio",
        }
    }
}

/// Wire format of one resolved channel endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChannelEndpointFormat {
    OpenAiChat,
    OpenAiResponses,
    AnthropicMessages,
    GeminiNative,
    OpenAiEmbeddings,
    JinaEmbeddings,
    GeminiEmbeddings,
    JinaRerank,
    TypesafeSystemOne,
    OpenAiDecisions,
    OpenAiImageGeneration,
    OpenAiImageEdit,
    OpenAiVideo,
    SeedanceVideo,
    OpenAiAudioSpeech,
    OpenAiAudioTranscriptions,
    OpenAiAudioTranslations,
}

impl ChannelEndpointFormat {
    /// Canonical protocol string for this format.
    pub fn protocol(self) -> &'static str {
        match self {
            Self::OpenAiChat => PROTOCOL_OPENAI_CHAT,
            Self::OpenAiResponses => PROTOCOL_OPENAI_RESPONSES,
            Self::AnthropicMessages => PROTOCOL_ANTHROPIC,
            Self::GeminiNative => PROTOCOL_GEMINI,
            Self::OpenAiEmbeddings => PROTOCOL_OPENAI_EMBEDDINGS,
            Self::JinaEmbeddings => PROTOCOL_JINA_EMBEDDINGS,
            Self::GeminiEmbeddings => PROTOCOL_GEMINI_EMBEDDINGS,
            Self::JinaRerank => PROTOCOL_JINA_RERANK,
            Self::TypesafeSystemOne => PROTOCOL_TYPESAFE_SYSTEMONE,
            Self::OpenAiDecisions => PROTOCOL_OPENAI_DECISIONS,
            Self::OpenAiImageGeneration => PROTOCOL_OPENAI_IMAGE_GENERATION,
            Self::OpenAiImageEdit => PROTOCOL_OPENAI_IMAGE_EDIT,
            Self::OpenAiVideo => PROTOCOL_OPENAI_VIDEO,
            Self::SeedanceVideo => PROTOCOL_SEEDANCE_VIDEO,
            Self::OpenAiAudioSpeech => PROTOCOL_OPENAI_AUDIO_SPEECH,
            Self::OpenAiAudioTranscriptions => PROTOCOL_OPENAI_AUDIO_TRANSCRIPTIONS,
            Self::OpenAiAudioTranslations => PROTOCOL_OPENAI_AUDIO_TRANSLATIONS,
        }
    }

    /// Parse a canonical protocol string or an AxonHub slash alias.
    pub fn from_protocol(protocol: &str) -> Option<Self> {
        match normalize_protocol(protocol).ok()? {
            PROTOCOL_OPENAI_CHAT => Some(Self::OpenAiChat),
            PROTOCOL_OPENAI_RESPONSES => Some(Self::OpenAiResponses),
            PROTOCOL_ANTHROPIC => Some(Self::AnthropicMessages),
            PROTOCOL_GEMINI => Some(Self::GeminiNative),
            PROTOCOL_OPENAI_EMBEDDINGS => Some(Self::OpenAiEmbeddings),
            PROTOCOL_JINA_EMBEDDINGS => Some(Self::JinaEmbeddings),
            PROTOCOL_GEMINI_EMBEDDINGS => Some(Self::GeminiEmbeddings),
            PROTOCOL_JINA_RERANK => Some(Self::JinaRerank),
            PROTOCOL_TYPESAFE_SYSTEMONE => Some(Self::TypesafeSystemOne),
            PROTOCOL_OPENAI_DECISIONS => Some(Self::OpenAiDecisions),
            PROTOCOL_OPENAI_IMAGE_GENERATION => Some(Self::OpenAiImageGeneration),
            PROTOCOL_OPENAI_IMAGE_EDIT => Some(Self::OpenAiImageEdit),
            PROTOCOL_OPENAI_VIDEO => Some(Self::OpenAiVideo),
            PROTOCOL_SEEDANCE_VIDEO => Some(Self::SeedanceVideo),
            PROTOCOL_OPENAI_AUDIO_SPEECH => Some(Self::OpenAiAudioSpeech),
            PROTOCOL_OPENAI_AUDIO_TRANSCRIPTIONS => Some(Self::OpenAiAudioTranscriptions),
            PROTOCOL_OPENAI_AUDIO_TRANSLATIONS => Some(Self::OpenAiAudioTranslations),
            _ => None,
        }
    }

    /// The request type this format serves.
    pub fn request_type(self) -> GatewayRequestType {
        match self {
            Self::OpenAiChat
            | Self::OpenAiResponses
            | Self::AnthropicMessages
            | Self::GeminiNative => GatewayRequestType::Chat,
            Self::OpenAiEmbeddings | Self::JinaEmbeddings | Self::GeminiEmbeddings => {
                GatewayRequestType::Embedding
            }
            Self::JinaRerank => GatewayRequestType::Rerank,
            Self::TypesafeSystemOne => GatewayRequestType::SystemOne,
            Self::OpenAiDecisions => GatewayRequestType::Decisions,
            Self::OpenAiImageGeneration => GatewayRequestType::ImageGeneration,
            Self::OpenAiImageEdit => GatewayRequestType::ImageEdit,
            Self::OpenAiVideo | Self::SeedanceVideo => GatewayRequestType::Video,
            Self::OpenAiAudioSpeech => GatewayRequestType::AudioSpeech,
            Self::OpenAiAudioTranscriptions => GatewayRequestType::AudioTranscriptions,
            Self::OpenAiAudioTranslations => GatewayRequestType::AudioTranslations,
        }
    }

    /// The Chat wire protocol, when this is a Chat format.
    pub fn ai_protocol(self) -> Option<AiProtocol> {
        match self {
            Self::OpenAiChat => Some(AiProtocol::OpenAiChat),
            Self::OpenAiResponses => Some(AiProtocol::OpenAiResponses),
            Self::AnthropicMessages => Some(AiProtocol::AnthropicMessages),
            Self::GeminiNative => Some(AiProtocol::GeminiNative),
            _ => None,
        }
    }
}

impl From<AiProtocol> for ChannelEndpointFormat {
    fn from(protocol: AiProtocol) -> Self {
        match protocol {
            AiProtocol::OpenAiChat => Self::OpenAiChat,
            AiProtocol::OpenAiResponses => Self::OpenAiResponses,
            AiProtocol::AnthropicMessages => Self::AnthropicMessages,
            AiProtocol::GeminiNative => Self::GeminiNative,
        }
    }
}

/// Canonical protocols able to serve `request_type`.
///
/// The list is ordered by preference for capability filtering; a request only
/// ever lands on an endpoint whose protocol appears here.
pub fn capable_protocols(request_type: GatewayRequestType) -> &'static [&'static str] {
    match request_type {
        GatewayRequestType::Chat => CHAT_PROTOCOLS,
        GatewayRequestType::Embedding => &[
            PROTOCOL_OPENAI_EMBEDDINGS,
            PROTOCOL_JINA_EMBEDDINGS,
            PROTOCOL_GEMINI_EMBEDDINGS,
        ],
        GatewayRequestType::Rerank => &[PROTOCOL_JINA_RERANK],
        GatewayRequestType::SystemOne => &[PROTOCOL_TYPESAFE_SYSTEMONE, PROTOCOL_OPENAI_DECISIONS],
        GatewayRequestType::Decisions => &[PROTOCOL_OPENAI_DECISIONS, PROTOCOL_TYPESAFE_SYSTEMONE],
        GatewayRequestType::ImageGeneration => &[PROTOCOL_OPENAI_IMAGE_GENERATION],
        GatewayRequestType::ImageEdit => &[PROTOCOL_OPENAI_IMAGE_EDIT],
        GatewayRequestType::Video => &[PROTOCOL_OPENAI_VIDEO, PROTOCOL_SEEDANCE_VIDEO],
        GatewayRequestType::AudioSpeech => &[PROTOCOL_OPENAI_AUDIO_SPEECH],
        GatewayRequestType::AudioTranscriptions => &[PROTOCOL_OPENAI_AUDIO_TRANSCRIPTIONS],
        GatewayRequestType::AudioTranslations => &[PROTOCOL_OPENAI_AUDIO_TRANSLATIONS],
    }
}

/// Normalize and validate a stored base URL.
///
/// The URL must be an absolute `http`/`https` URL with a host. Pointing it at
/// this gateway's own `/plugin/<provider_id>` route is rejected: a custom
/// channel would otherwise resolve back into the gateway and loop.
fn normalize_base_url(db: &SqliteDbState, value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("Base URL cannot be empty".to_string());
    }
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Base URL cannot be empty".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|error| format!("Invalid base URL '{trimmed}': {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Base URL must start with http:// or https://".to_string());
    }
    if parsed.host_str().unwrap_or_default().trim().is_empty() {
        return Err("Base URL must include a host".to_string());
    }
    let settings = load_settings_from_sqlite_state(db)?;
    let gateway_addrs = self_loop::gateway_addrs_from_status_and_settings(None, Some(&settings));
    for addr in gateway_addrs {
        if self_loop::extract_plugin_provider_id_from_gateway_url(&parsed, addr).is_some() {
            return Err(
                "Base URL cannot target this gateway's own /plugin/<channel> route; that would \
                 create a custom-channel routing loop"
                    .to_string(),
            );
        }
    }
    Ok(trimmed.to_string())
}

/// Trim model fields, reject empty ids and de-duplicate by public id (first
/// occurrence wins, order preserved). `apiId == id` is normalized to empty so
/// the gateway never rewrites a model onto the same id.
fn normalize_models(models: Vec<CustomChannelModel>) -> Result<Vec<CustomChannelModel>, String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut normalized = Vec::with_capacity(models.len());
    for (index, model) in models.into_iter().enumerate() {
        let id = model.id.trim().to_string();
        if id.is_empty() {
            return Err(format!("Model at index {index} has an empty id"));
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        let mut api_id = model.api_id.trim().to_string();
        if api_id == id {
            api_id.clear();
        }
        normalized.push(CustomChannelModel {
            id,
            name: model.name.trim().to_string(),
            api_id,
        });
    }
    Ok(normalized)
}

/// Validate and normalize protocol-specific endpoint overrides.
///
/// Each protocol may appear once. A non-blank `base_url` is validated with the
/// same rules as the channel's primary URL (absolute http/https, no gateway
/// self-loop); a non-blank `path` must be relative to the base URL and start
/// with `/`. Order is preserved so callers can rely on configured priority.
fn normalize_endpoint_overrides(
    db: &SqliteDbState,
    overrides: Vec<CustomChannelEndpointOverride>,
) -> Result<Vec<CustomChannelEndpointOverride>, String> {
    let mut normalized = Vec::with_capacity(overrides.len());
    let mut seen: HashSet<String> = HashSet::new();
    for endpoint in overrides {
        let protocol = normalize_protocol(&endpoint.protocol)?.to_string();
        if !seen.insert(protocol.clone()) {
            return Err(format!(
                "Endpoint for protocol '{protocol}' is configured more than once"
            ));
        }
        let base_url = endpoint.base_url.trim();
        let base_url = if base_url.is_empty() {
            String::new()
        } else {
            normalize_base_url(db, base_url)?
        };
        let path = endpoint.path.trim();
        if !path.is_empty() {
            let lowered = path.to_ascii_lowercase();
            if lowered.starts_with("http://") || lowered.starts_with("https://") {
                return Err(format!(
                    "Endpoint path for protocol '{protocol}' must not be a full URL: '{path}'"
                ));
            }
            if !path.starts_with('/') {
                return Err(format!(
                    "Endpoint path for protocol '{protocol}' must start with '/': '{path}'"
                ));
            }
        }
        normalized.push(CustomChannelEndpointOverride {
            protocol,
            base_url,
            path: path.to_string(),
        });
    }
    Ok(normalized)
}

/// Build the runtime-effective endpoint list for a channel.
///
/// The channel's primary protocol always comes first. A matching override
/// replaces its base URL and contributes its path; every other override is
/// appended in configured order. A blank override base URL inherits the
/// channel's primary base URL.
pub fn resolve_effective_endpoints(
    primary_protocol: &str,
    primary_base_url: &str,
    overrides: &[CustomChannelEndpointOverride],
) -> Vec<CustomChannelEndpointOverride> {
    let primary_protocol = primary_protocol.trim().to_ascii_lowercase();
    let primary_base_url = primary_base_url.trim();
    let mut effective = Vec::with_capacity(overrides.len() + 1);
    let primary_override = overrides
        .iter()
        .find(|endpoint| endpoint.protocol == primary_protocol);
    effective.push(match primary_override {
        Some(endpoint) => CustomChannelEndpointOverride {
            protocol: primary_protocol.clone(),
            base_url: non_blank_or(endpoint.base_url.trim(), primary_base_url),
            path: endpoint.path.trim().to_string(),
        },
        None => CustomChannelEndpointOverride {
            protocol: primary_protocol.clone(),
            base_url: primary_base_url.to_string(),
            path: String::new(),
        },
    });
    for endpoint in overrides {
        if endpoint.protocol == primary_protocol {
            continue;
        }
        effective.push(CustomChannelEndpointOverride {
            protocol: endpoint.protocol.clone(),
            base_url: non_blank_or(endpoint.base_url.trim(), primary_base_url),
            path: endpoint.path.trim().to_string(),
        });
    }
    effective
}

fn non_blank_or(value: &str, fallback: &str) -> String {
    if value.trim().is_empty() {
        fallback.to_string()
    } else {
        value.trim().to_string()
    }
}

/// Validate and normalize per-model protocol preferences.
///
/// Models are trimmed and unique. Protocol names are canonicalized and
/// de-duplicated in configured order; every rule needs at least one protocol.
/// An enabled rule may only name protocols that are available on the channel.
fn normalize_model_protocols(
    entries: Vec<CustomChannelModelProtocol>,
    effective_protocols: &[String],
) -> Result<Vec<CustomChannelModelProtocol>, String> {
    let available: HashSet<&str> = effective_protocols.iter().map(String::as_str).collect();
    let mut normalized = Vec::with_capacity(entries.len());
    let mut seen: HashSet<String> = HashSet::new();
    for entry in entries {
        let model = entry.model.trim().to_string();
        if model.is_empty() {
            return Err("Model protocol entry has an empty model id".to_string());
        }
        if !seen.insert(model.clone()) {
            return Err(format!(
                "Model protocol entry for '{model}' is configured more than once"
            ));
        }
        let mut protocols: Vec<String> = Vec::new();
        for protocol in entry.protocols {
            let protocol = normalize_protocol(&protocol)?.to_string();
            if !protocols.contains(&protocol) {
                protocols.push(protocol);
            }
        }
        if protocols.is_empty() {
            return Err(format!(
                "Model protocol entry for '{model}' needs at least one protocol"
            ));
        }
        if entry.enabled {
            for protocol in &protocols {
                if !available.contains(protocol.as_str()) {
                    return Err(format!(
                        "Model '{model}' references protocol '{protocol}', which is not configured on this channel"
                    ));
                }
            }
        }
        normalized.push(CustomChannelModelProtocol {
            model,
            protocols,
            enabled: entry.enabled,
        });
    }
    Ok(normalized)
}

/// Validate an optional model-id filter regex.
///
/// Blank input is the "match everything" filter and normalizes to an empty
/// string. Anything else must compile as a Rust regex; the trimmed source is
/// returned so callers persist exactly what was validated.
pub fn validate_model_filter_pattern(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    regex::Regex::new(trimmed).map_err(|error| format!("Invalid model filter regex: {error}"))?;
    Ok(trimmed.to_string())
}

/// Keep only the fetched models whose id matches `pattern`.
///
/// An empty (or blank) pattern matches every fetched model. The regex is
/// expected to have been validated already, but compilation failures are
/// still reported instead of silently matching nothing.
pub fn filter_fetched_models_by_pattern(
    fetched: &[CustomChannelFetchedModel],
    pattern: &str,
) -> Result<Vec<CustomChannelFetchedModel>, String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Ok(fetched.to_vec());
    }
    let regex = regex::Regex::new(trimmed)
        .map_err(|error| format!("Invalid model filter regex: {error}"))?;
    Ok(fetched
        .iter()
        .filter(|model| regex.is_match(&model.id))
        .cloned()
        .collect())
}

/// Merge freshly fetched models into the channel's stored model list.
///
/// Every existing entry is kept verbatim (including manually added models and
/// their custom `apiId` / `name`). Fetched models are appended only when their
/// id is not present yet; duplicates inside either list are dropped. Returns
/// the merged list and how many entries were appended.
pub fn merge_synced_channel_models(
    existing: &[CustomChannelModel],
    matched: &[CustomChannelFetchedModel],
) -> (Vec<CustomChannelModel>, usize) {
    let mut seen: HashSet<String> = HashSet::new();
    let mut merged: Vec<CustomChannelModel> = Vec::with_capacity(existing.len() + matched.len());
    for model in existing {
        if !seen.insert(model.id.clone()) {
            continue;
        }
        merged.push(model.clone());
    }
    let mut added_count = 0usize;
    for model in matched {
        if !seen.insert(model.id.clone()) {
            continue;
        }
        merged.push(CustomChannelModel {
            id: model.id.clone(),
            name: model.name.clone().unwrap_or_else(|| model.id.clone()),
            api_id: String::new(),
        });
        added_count += 1;
    }
    (merged, added_count)
}

/// Trim, drop blank entries and de-duplicate a key list while keeping the
/// first-seen order.
fn normalize_api_key_list(keys: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    keys.into_iter()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
        .filter(|key| seen.insert(key.clone()))
        .collect()
}

/// Trim header overrides and drop rows whose required fields are blank.
///
/// Header names/values are still validated again by the runtime injector,
/// which silently skips malformed entries; this only removes rows that could
/// never do anything.
pub(crate) fn normalize_header_overrides(
    overrides: Vec<CustomHeaderOverride>,
) -> Vec<CustomHeaderOverride> {
    overrides
        .into_iter()
        .filter_map(|row| {
            let op = row.op.trim().to_ascii_lowercase();
            let name = row.name.trim().to_string();
            let value = row.value.trim().to_string();
            let from = row.from.trim().to_string();
            let to = row.to.trim().to_string();
            let usable = match op.as_str() {
                "set" => !name.is_empty() && !value.is_empty(),
                "delete" => !name.is_empty(),
                "rename" | "copy" => !from.is_empty() && !to.is_empty(),
                _ => false,
            };
            usable.then(|| CustomHeaderOverride {
                op,
                name,
                value,
                from,
                to,
            })
        })
        .collect()
}

const BODY_OVERRIDE_OPS: &[&str] = &[
    "set",
    "set_if_absent",
    "delete",
    "rename",
    "copy",
    "array_append",
    "array_prepend",
    "array_insert",
    "array_remove",
];

/// Trim body overrides and reject rows the runtime could not execute:
/// unknown ops or a missing required field.
pub(crate) fn normalize_body_overrides(
    overrides: Vec<CustomBodyOverride>,
) -> Result<Vec<CustomBodyOverride>, String> {
    overrides
        .into_iter()
        .enumerate()
        .map(|(position, row)| {
            let op = row.op.trim().to_ascii_lowercase();
            if !BODY_OVERRIDE_OPS.contains(&op.as_str()) {
                return Err(format!(
                    "Unsupported body override op '{}' at index {position}; expected {}",
                    row.op.trim(),
                    BODY_OVERRIDE_OPS.join(", ")
                ));
            }
            let path = row.path.trim().to_string();
            let from = row.from.trim().to_string();
            let to = row.to.trim().to_string();
            let matcher = row.r#match.map(|matcher| CustomBodyOverrideMatch {
                path: matcher.path.trim().to_string(),
                eq: matcher.eq,
            });
            let valid = match op.as_str() {
                "set" | "set_if_absent" | "delete" | "array_append" | "array_prepend"
                | "array_insert" => !path.is_empty(),
                "rename" | "copy" => !from.is_empty() && !to.is_empty(),
                "array_remove" => {
                    !path.is_empty()
                        && matcher.as_ref().is_some_and(|matcher| {
                            !matcher.path.is_empty() && !matcher.eq.trim().is_empty()
                        })
                }
                _ => false,
            };
            if !valid {
                return Err(format!(
                    "Body override '{op}' at index {position} is missing a required path/from/to/match field"
                ));
            }
            Ok(CustomBodyOverride {
                op,
                path,
                value: row.value,
                from,
                to,
                index: row.index,
                r#match: matcher,
            })
        })
        .collect()
}

/// Trim reasoning-effort mappings, drop blank rows and reject duplicate
/// sources (case-insensitive).
pub(crate) fn normalize_transform_options(
    options: CustomTransformOptions,
) -> Result<CustomTransformOptions, String> {
    let mut mappings = Vec::with_capacity(options.reasoning_effort_mapping.len());
    for rule in options.reasoning_effort_mapping {
        let from = rule.from.trim().to_string();
        let to = rule.to.trim().to_string();
        if from.is_empty() || to.is_empty() {
            continue;
        }
        if mappings
            .iter()
            .any(|existing: &ReasoningEffortMappingRule| existing.from.eq_ignore_ascii_case(&from))
        {
            return Err(format!(
                "Duplicate reasoning effort mapping source '{from}' (matched case-insensitively)"
            ));
        }
        mappings.push(ReasoningEffortMappingRule { from, to });
    }
    Ok(CustomTransformOptions {
        force_array_instructions: options.force_array_instructions,
        force_array_inputs: options.force_array_inputs,
        force_array_stop: options.force_array_stop,
        replace_developer_role_with_system: options.replace_developer_role_with_system,
        reasoning_effort_mapping: mappings,
    })
}

/// Apply the channel's request-shape normalizations to an upstream body.
///
/// The checks are field-driven: options only touch fields that exist in the
/// body, so the same function works for every target protocol.
pub fn apply_custom_transform_options(
    options: &CustomTransformOptions,
    _target_protocol: AiProtocol,
    body: &mut Value,
) {
    if options.is_empty() || !body.is_object() {
        return;
    }
    if options.force_array_instructions {
        // Only Anthropic's `system` accepts a text-block array. OpenAI
        // Responses requires `instructions` to stay a string; coercing it
        // would make the upstream reject the request with a 400.
        if let Some(Value::String(text)) = body.get("system") {
            let text = text.clone();
            body["system"] = serde_json::json!([{ "type": "text", "text": text }]);
        }
    }
    if options.force_array_inputs {
        if let Some(Value::String(text)) = body.get("input") {
            let text = text.clone();
            body["input"] = serde_json::json!([
                {
                    "role": "user",
                    "content": [{ "type": "input_text", "text": text }]
                }
            ]);
        }
        if let Some(Value::Array(messages)) = body.get_mut("messages") {
            for message in messages.iter_mut() {
                let Some(object) = message.as_object_mut() else {
                    continue;
                };
                let Some(Value::String(text)) = object.get("content") else {
                    continue;
                };
                let text = text.clone();
                object.insert(
                    "content".to_string(),
                    serde_json::json!([{ "type": "text", "text": text }]),
                );
            }
        }
    }
    if options.force_array_stop {
        for field in ["stop", "stop_sequences"] {
            if let Some(Value::String(text)) = body.get(field) {
                let text = text.clone();
                body[field] = serde_json::json!([text]);
            }
        }
        if let Some(Value::String(text)) = body.pointer("/generationConfig/stopSequences") {
            let text = text.clone();
            if let Some(target) = body.pointer_mut("/generationConfig/stopSequences") {
                *target = serde_json::json!([text]);
            }
        }
    }
    if options.replace_developer_role_with_system {
        for field in ["messages", "input"] {
            if let Some(Value::Array(items)) = body.get_mut(field) {
                for item in items.iter_mut() {
                    let Some(object) = item.as_object_mut() else {
                        continue;
                    };
                    if object.get("role").and_then(Value::as_str) == Some("developer") {
                        object.insert("role".to_string(), Value::String("system".to_string()));
                    }
                }
            }
        }
    }
    if !options.reasoning_effort_mapping.is_empty() {
        for pointer in [
            "/reasoning_effort",
            "/reasoning/effort",
            "/output_config/effort",
            "/generationConfig/thinkingConfig/thinkingLevel",
        ] {
            let Some(Value::String(current)) = body.pointer_mut(pointer) else {
                continue;
            };
            let Some(rule) = options
                .reasoning_effort_mapping
                .iter()
                .find(|rule| rule.from.eq_ignore_ascii_case(current))
            else {
                continue;
            };
            *current = rule.to.clone();
        }
    }
}

/// One parsed segment of an override path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum OverridePathSegment {
    /// Object member lookup.
    Key(String),
    /// Array index; negative values count from the end of the array.
    Index(isize),
    /// Every element of the array at this position (`tools[*].strict`).
    Wildcard,
}

/// Parse a dot/bracket override path into segments.
///
/// Supported forms are dotted keys (`a.b`), dotted numeric indices
/// (`messages.0.content`), bracket indices (`messages[0].content`,
/// `messages[-1].content`) and the wildcard `[*]` (`tools[*].strict`). Empty
/// segments are ignored, matching the previous dotted-path behavior.
fn parse_override_path(path: &str) -> Vec<OverridePathSegment> {
    let mut segments = Vec::new();
    let mut key = String::new();
    let mut chars = path.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '.' => push_override_key(&mut segments, &mut key),
            '[' => {
                push_override_key(&mut segments, &mut key);
                let mut inner = String::new();
                for ch in chars.by_ref() {
                    if ch == ']' {
                        break;
                    }
                    inner.push(ch);
                }
                let inner = inner.trim();
                if inner == "*" {
                    segments.push(OverridePathSegment::Wildcard);
                } else if let Ok(index) = inner.parse::<isize>() {
                    segments.push(OverridePathSegment::Index(index));
                }
            }
            _ => key.push(ch),
        }
    }
    push_override_key(&mut segments, &mut key);
    segments
}

fn push_override_key(segments: &mut Vec<OverridePathSegment>, key: &mut String) {
    let trimmed = key.trim();
    if !trimmed.is_empty() {
        if let Ok(index) = trimmed.parse::<isize>() {
            segments.push(OverridePathSegment::Index(index));
        } else {
            segments.push(OverridePathSegment::Key(trimmed.to_string()));
        }
    }
    key.clear();
}

/// Resolve an existing array index, counting negative values from the end.
fn resolve_override_index(index: isize, len: usize) -> Option<usize> {
    let resolved = if index < 0 {
        (len as isize).checked_add(index)?
    } else {
        index
    };
    (resolved >= 0 && (resolved as usize) < len).then_some(resolved as usize)
}

/// Build the container a missing intermediate path segment needs. Returns
/// `None` when the next segment cannot be created safely (wildcard, negative
/// index, or an unusable bracket), so the caller leaves the body untouched.
fn make_override_container(rest: &[OverridePathSegment]) -> Option<Value> {
    match rest.first() {
        None => Some(Value::Null),
        Some(OverridePathSegment::Key(_)) => Some(Value::Object(Map::new())),
        Some(OverridePathSegment::Index(index)) if *index >= 0 => {
            let inner = make_override_container(&rest[1..])?;
            let mut elements = vec![Value::Null; *index as usize];
            elements.push(inner);
            Some(Value::Array(elements))
        }
        _ => None,
    }
}

/// Walk `segments` and apply `apply` to the leaf value. Missing object parents
/// are created when `create` is set; an existing non-object parent is never
/// overwritten.
fn mutate_at_path<F>(
    value: &mut Value,
    segments: &[OverridePathSegment],
    create: bool,
    apply: &mut F,
) -> bool
where
    F: FnMut(&mut Value) -> bool,
{
    let Some((first, rest)) = segments.split_first() else {
        return apply(value);
    };
    match first {
        OverridePathSegment::Key(key) => {
            let Value::Object(object) = value else {
                return false;
            };
            mutate_object_member(object, key, rest, create, apply)
        }
        OverridePathSegment::Index(index) => match value {
            Value::Array(array) => {
                if let Some(position) = resolve_override_index(*index, array.len()) {
                    return mutate_at_path(&mut array[position], rest, create, apply);
                }
                if !create || *index < 0 {
                    return false;
                }
                let Some(container) = make_override_container(rest) else {
                    return false;
                };
                let target = *index as usize;
                while array.len() < target {
                    array.push(Value::Null);
                }
                array.push(container);
                let position = array.len() - 1;
                mutate_at_path(&mut array[position], rest, create, apply)
            }
            // Numeric object keys keep working (`{"0": ...}`).
            Value::Object(object) if *index >= 0 => {
                mutate_object_member(object, &index.to_string(), rest, create, apply)
            }
            _ => false,
        },
        OverridePathSegment::Wildcard => {
            let Value::Array(array) = value else {
                return false;
            };
            let mut any = false;
            for element in array.iter_mut() {
                any |= mutate_at_path(element, rest, create, apply);
            }
            any
        }
    }
}

fn mutate_object_member<F>(
    object: &mut Map<String, Value>,
    key: &str,
    rest: &[OverridePathSegment],
    create: bool,
    apply: &mut F,
) -> bool
where
    F: FnMut(&mut Value) -> bool,
{
    if !object.contains_key(key) {
        if !create {
            return false;
        }
        let Some(container) = make_override_container(rest) else {
            return false;
        };
        object.insert(key.to_string(), container);
    }
    mutate_at_path(object.get_mut(key).unwrap(), rest, create, apply)
}

/// Remove the value at `segments` without creating any parent. Returns whether
/// anything was removed.
fn delete_at_path(value: &mut Value, segments: &[OverridePathSegment]) -> bool {
    let Some((first, rest)) = segments.split_first() else {
        return false;
    };
    match first {
        OverridePathSegment::Key(key) => {
            let Value::Object(object) = value else {
                return false;
            };
            if rest.is_empty() {
                return object.remove(key).is_some();
            }
            match object.get_mut(key) {
                Some(child) => delete_at_path(child, rest),
                None => false,
            }
        }
        OverridePathSegment::Index(index) => match value {
            Value::Array(array) => {
                let Some(position) = resolve_override_index(*index, array.len()) else {
                    return false;
                };
                if rest.is_empty() {
                    array.remove(position);
                    true
                } else {
                    delete_at_path(&mut array[position], rest)
                }
            }
            Value::Object(object) if *index >= 0 => {
                let key = index.to_string();
                if rest.is_empty() {
                    object.remove(&key).is_some()
                } else {
                    match object.get_mut(&key) {
                        Some(child) => delete_at_path(child, rest),
                        None => false,
                    }
                }
            }
            _ => false,
        },
        OverridePathSegment::Wildcard => {
            let Value::Array(array) = value else {
                return false;
            };
            if rest.is_empty() {
                if array.is_empty() {
                    return false;
                }
                array.clear();
                return true;
            }
            let mut any = false;
            for element in array.iter_mut() {
                any |= delete_at_path(element, rest);
            }
            any
        }
    }
}

/// Read the first value matching `segments` (including `null`).
fn first_value_at(value: &Value, segments: &[OverridePathSegment]) -> Option<Value> {
    let Some((first, rest)) = segments.split_first() else {
        return Some(value.clone());
    };
    match first {
        OverridePathSegment::Key(key) => {
            value.get(key).and_then(|child| first_value_at(child, rest))
        }
        OverridePathSegment::Index(index) => match value {
            Value::Array(array) => {
                let position = resolve_override_index(*index, array.len())?;
                first_value_at(&array[position], rest)
            }
            Value::Object(object) if *index >= 0 => object
                .get(&index.to_string())
                .and_then(|child| first_value_at(child, rest)),
            _ => None,
        },
        OverridePathSegment::Wildcard => match value {
            Value::Array(array) => array
                .iter()
                .find_map(|element| first_value_at(element, rest)),
            _ => None,
        },
    }
}

/// Apply `apply` to every array matched by `segments`. Missing intermediate
/// objects (and, when `create` is set, the final array) are created; existing
/// non-array values are left untouched.
fn visit_arrays_at_path<F>(
    value: &mut Value,
    segments: &[OverridePathSegment],
    create: bool,
    apply: &mut F,
) -> bool
where
    F: FnMut(&mut Vec<Value>),
{
    let Some((first, rest)) = segments.split_first() else {
        return match value {
            Value::Array(array) => {
                apply(array);
                true
            }
            _ => false,
        };
    };
    match first {
        OverridePathSegment::Key(key) => {
            let Value::Object(object) = value else {
                return false;
            };
            if rest.is_empty() {
                if create && !object.contains_key(key) {
                    object.insert(key.clone(), Value::Array(Vec::new()));
                }
                return match object.get_mut(key) {
                    Some(Value::Array(array)) => {
                        apply(array);
                        true
                    }
                    _ => false,
                };
            }
            if !object.contains_key(key) {
                if !create {
                    return false;
                }
                object.insert(key.clone(), Value::Object(Map::new()));
            }
            visit_arrays_at_path(object.get_mut(key).unwrap(), rest, create, apply)
        }
        OverridePathSegment::Index(index) => match value {
            Value::Array(array) => {
                let Some(position) = resolve_override_index(*index, array.len()) else {
                    return false;
                };
                visit_arrays_at_path(&mut array[position], rest, create, apply)
            }
            Value::Object(object) if *index >= 0 => {
                let key = index.to_string();
                if rest.is_empty() {
                    if create && !object.contains_key(&key) {
                        object.insert(key.clone(), Value::Array(Vec::new()));
                    }
                    return match object.get_mut(&key) {
                        Some(Value::Array(array)) => {
                            apply(array);
                            true
                        }
                        _ => false,
                    };
                }
                if !object.contains_key(&key) {
                    if !create {
                        return false;
                    }
                    object.insert(key.clone(), Value::Object(Map::new()));
                }
                visit_arrays_at_path(object.get_mut(&key).unwrap(), rest, create, apply)
            }
            _ => false,
        },
        OverridePathSegment::Wildcard => {
            let Value::Array(array) = value else {
                return false;
            };
            let mut any = false;
            for element in array.iter_mut() {
                any |= visit_arrays_at_path(element, rest, create, apply);
            }
            any
        }
    }
}

/// Whether a normalized path addresses the top-level `stream` field, which
/// body overrides must never rewrite: toggling it would desynchronize the
/// gateway's streaming/non-streaming response handling from the upstream.
fn is_top_level_stream_path(segments: &[OverridePathSegment]) -> bool {
    matches!(segments, [OverridePathSegment::Key(key)] if key == "stream")
}

/// Whether an array element matches an `array_remove` condition: the value at
/// `match_segments` equals `expected` (numbers/booleans compare by their text).
fn matches_remove_condition(
    element: &Value,
    match_segments: &[OverridePathSegment],
    expected: &str,
) -> bool {
    match first_value_at(element, match_segments) {
        Some(Value::String(actual)) => actual == expected,
        Some(Value::Number(actual)) => actual.to_string() == expected,
        Some(Value::Bool(actual)) => actual.to_string() == expected,
        _ => false,
    }
}

/// Apply the channel's body overrides in order to an upstream JSON body.
///
/// Paths support dotted keys, numeric/negative array indices and the `[*]`
/// wildcard. Ops that cannot be applied (missing source, non-object parent,
/// non-array target, malformed match) are silently skipped, mirroring the
/// header-override injector. The top-level `stream` field is protected: set,
/// set_if_absent, delete and array ops on `stream`, plus rename/copy targeting
/// it, are skipped so the streaming decision can never be rewritten.
pub fn apply_custom_body_overrides(overrides: &[CustomBodyOverride], body: &mut Value) {
    if !body.is_object() {
        return;
    }
    for entry in overrides {
        let op = entry.op.trim().to_ascii_lowercase();
        match op.as_str() {
            "set" => {
                let segments = parse_override_path(entry.path.trim());
                if segments.is_empty() || is_top_level_stream_path(&segments) {
                    continue;
                }
                let value = entry.value.clone().unwrap_or(Value::Null);
                let mut apply = |leaf: &mut Value| {
                    *leaf = value.clone();
                    true
                };
                mutate_at_path(body, &segments, true, &mut apply);
            }
            "set_if_absent" => {
                let segments = parse_override_path(entry.path.trim());
                if segments.is_empty() || is_top_level_stream_path(&segments) {
                    continue;
                }
                let value = entry.value.clone().unwrap_or(Value::Null);
                let mut apply = |leaf: &mut Value| {
                    if leaf.is_null() {
                        *leaf = value.clone();
                        true
                    } else {
                        false
                    }
                };
                mutate_at_path(body, &segments, true, &mut apply);
            }
            "delete" => {
                let segments = parse_override_path(entry.path.trim());
                if segments.is_empty() || is_top_level_stream_path(&segments) {
                    continue;
                }
                delete_at_path(body, &segments);
            }
            "rename" | "copy" => {
                let from_segments = parse_override_path(entry.from.trim());
                let to_segments = parse_override_path(entry.to.trim());
                if from_segments.is_empty() || to_segments.is_empty() {
                    continue;
                }
                if is_top_level_stream_path(&to_segments)
                    || (op == "rename" && is_top_level_stream_path(&from_segments))
                {
                    continue;
                }
                let Some(value) = first_value_at(body, &from_segments) else {
                    continue;
                };
                if op == "rename" {
                    delete_at_path(body, &from_segments);
                }
                let mut apply = |leaf: &mut Value| {
                    *leaf = value.clone();
                    true
                };
                mutate_at_path(body, &to_segments, true, &mut apply);
            }
            "array_append" => {
                let segments = parse_override_path(entry.path.trim());
                if segments.is_empty() || is_top_level_stream_path(&segments) {
                    continue;
                }
                let value = entry.value.clone().unwrap_or(Value::Null);
                visit_arrays_at_path(body, &segments, true, &mut |array| {
                    array.push(value.clone())
                });
            }
            "array_prepend" => {
                let segments = parse_override_path(entry.path.trim());
                if segments.is_empty() || is_top_level_stream_path(&segments) {
                    continue;
                }
                let value = entry.value.clone().unwrap_or(Value::Null);
                visit_arrays_at_path(body, &segments, true, &mut |array| {
                    array.insert(0, value.clone());
                });
            }
            "array_insert" => {
                let segments = parse_override_path(entry.path.trim());
                if segments.is_empty() || is_top_level_stream_path(&segments) {
                    continue;
                }
                let value = entry.value.clone().unwrap_or(Value::Null);
                visit_arrays_at_path(body, &segments, true, &mut |array| {
                    // Negative indices count from the end; out-of-range values
                    // clamp to `0..=len` (matching AxonHub / Python insert).
                    let position = match entry.index {
                        Some(index) => {
                            let len = array.len() as i64;
                            let resolved = if index < 0 {
                                len.saturating_add(index)
                            } else {
                                index
                            };
                            resolved.clamp(0, len) as usize
                        }
                        None => array.len(),
                    };
                    array.insert(position, value.clone());
                });
            }
            "array_remove" => {
                let Some(matcher) = entry.r#match.as_ref() else {
                    continue;
                };
                let segments = parse_override_path(entry.path.trim());
                let match_segments = parse_override_path(matcher.path.trim());
                let expected = matcher.eq.trim();
                if segments.is_empty()
                    || match_segments.is_empty()
                    || expected.is_empty()
                    || is_top_level_stream_path(&segments)
                {
                    continue;
                }
                visit_arrays_at_path(body, &segments, false, &mut |array| {
                    array.retain(|element| {
                        !matches_remove_condition(element, &match_segments, expected)
                    });
                });
            }
            _ => {}
        }
    }
}

/// Apply every header-override operation to an ordered header list.
///
/// Header names match case-insensitively, so `set authorization` replaces an
/// existing `Authorization` header instead of appending a duplicate (the bug
/// that produced two auth headers on discovery/probe requests).
///
/// - `set`: remove every same-name value, then append the single new value
/// - `delete`: remove every same-name value
/// - `rename`: move all source values to the destination, then remove the source
/// - `copy`: replace the destination values with copies of the source values
///
/// Unknown ops and rows with blank required fields are skipped.
pub(crate) fn apply_header_overrides_to_vec(
    headers: &mut Vec<(String, String)>,
    overrides: &[CustomHeaderOverride],
) {
    for row in overrides {
        let op = row.op.trim().to_ascii_lowercase();
        match op.as_str() {
            "set" => {
                let name = row.name.trim();
                let value = row.value.trim();
                if name.is_empty() || value.is_empty() {
                    continue;
                }
                headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
                headers.push((name.to_string(), value.to_string()));
            }
            "delete" => {
                let name = row.name.trim();
                if name.is_empty() {
                    continue;
                }
                headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            }
            "rename" | "copy" => {
                let from = row.from.trim();
                let to = row.to.trim();
                if from.is_empty() || to.is_empty() {
                    continue;
                }
                let values: Vec<String> = headers
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case(from))
                    .map(|(_, value)| value.clone())
                    .collect();
                if values.is_empty() {
                    continue;
                }
                if op == "rename" {
                    headers.retain(|(name, _)| !name.eq_ignore_ascii_case(from));
                }
                headers.retain(|(name, _)| !name.eq_ignore_ascii_case(to));
                for value in values {
                    headers.push((to.to_string(), value));
                }
            }
            _ => {}
        }
    }
}

/// Flatten the `set` rows of a header-override list into the header map used by
/// one-shot model discovery and connectivity probes. Later rows win
/// case-insensitively; blank names/values are ignored.
pub fn effective_set_headers(
    overrides: &[CustomHeaderOverride],
) -> Option<HashMap<String, String>> {
    let mut headers: HashMap<String, String> = HashMap::new();
    for row in overrides {
        if !row.op.trim().eq_ignore_ascii_case("set") {
            continue;
        }
        let name = row.name.trim();
        let value = row.value.trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        headers.retain(|existing, _| !existing.eq_ignore_ascii_case(name));
        headers.insert(name.to_string(), value.to_string());
    }
    (!headers.is_empty()).then_some(headers)
}

/// Masked key preview. Keys of eight characters or fewer reveal nothing.
pub(crate) fn api_key_preview(api_key: &str) -> String {
    let key = api_key.trim();
    let length = key.chars().count();
    if key.is_empty() || length <= 8 {
        return "••••".to_string();
    }
    let prefix: String = key.chars().take(4).collect();
    let suffix: String = key
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{prefix}...{suffix}")
}

pub fn list_custom_channel_records(db: &SqliteDbState) -> Result<Vec<CustomChannelRecord>, String> {
    let order = OrderSpec::new(vec![
        OrderField::created_at(OrderDirection::Asc),
        OrderField::json_text("name", OrderDirection::Asc)?,
    ]);
    let values = db.with_conn(|conn| db_list(conn, table(), Some(&order)))?;
    values.into_iter().map(record_from_value).collect()
}

fn get_custom_channel_record_from_conn(
    conn: &Connection,
    id: &str,
) -> Result<Option<CustomChannelRecord>, String> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    db_get(conn, table(), id)?
        .map(record_from_value)
        .transpose()
}

pub fn get_custom_channel_record(
    db: &SqliteDbState,
    id: &str,
) -> Result<Option<CustomChannelRecord>, String> {
    db.with_conn(|conn| get_custom_channel_record_from_conn(conn, id))
}

fn write_custom_channel_in_conn(
    conn: &Connection,
    record: &CustomChannelRecord,
) -> Result<(), String> {
    let value = record_to_value(record)?;
    db_put(conn, table(), &record.id, &value)
}

fn write_custom_channel(db: &SqliteDbState, record: &CustomChannelRecord) -> Result<(), String> {
    db.with_conn(|conn| write_custom_channel_in_conn(conn, record))
}

/// Replace a custom channel's rate limit configuration and return the
/// normalized value (`None` clears it).
pub fn set_custom_channel_rate_limit(
    db: &SqliteDbState,
    id: &str,
    rate_limit: Option<ChannelRateLimitConfig>,
) -> Result<Option<ChannelRateLimitConfig>, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let normalized = normalize_rate_limit_config(rate_limit)?;
    let mut record = get_custom_channel_record(db, id)?
        .ok_or_else(|| format!("Custom channel '{id}' was not found"))?;
    record.rate_limit = normalized.clone();
    write_custom_channel(db, &record)?;
    bump_rate_limit_config_generation();
    Ok(normalized)
}

/// Replace a custom channel's usage/query config and return the sanitized view.
pub(crate) fn set_custom_channel_usage_query(
    db: &SqliteDbState,
    id: &str,
    usage_query: Option<CustomChannelUsageQueryConfig>,
) -> Result<CustomChannelView, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let mut record = get_custom_channel_record(db, id)?
        .ok_or_else(|| format!("Custom channel '{id}' was not found"))?;
    record.usage_query = usage_query;
    write_custom_channel(db, &record)?;
    let stored = get_custom_channel_record(db, id)?
        .ok_or_else(|| format!("Custom channel '{id}' disappeared after write"))?;
    Ok(view_from_record(
        &stored,
        referenced_route_count(db, &stored.id)?,
    ))
}

/// How many model routes currently target this channel. Computed live so the
/// delete confirmation can warn before the reference is broken.
pub fn referenced_route_count(db: &SqliteDbState, provider_id: &str) -> Result<usize, String> {
    Ok(model_router::list_model_routes(db)?
        .iter()
        .filter(|route| {
            route
                .targets
                .iter()
                .any(|target| target.provider_id == provider_id)
        })
        .count())
}

fn view_from_record(
    record: &CustomChannelRecord,
    referenced_route_count: usize,
) -> CustomChannelView {
    let keys = record.effective_api_keys();
    let disabled_api_keys: Vec<String> = record
        .disabled_api_keys
        .iter()
        .filter(|key| keys.contains(key))
        .cloned()
        .collect();
    CustomChannelView {
        id: record.id.clone(),
        name: record.name.clone(),
        protocol: record.protocol.clone(),
        base_url: record.base_url.clone(),
        has_api_key: !keys.is_empty(),
        api_key_preview: keys
            .first()
            .map(|key| api_key_preview(key))
            .unwrap_or_default(),
        key_count: keys.len(),
        api_key_previews: keys.iter().map(|key| api_key_preview(key)).collect(),
        api_keys: keys,
        disabled_api_keys,
        header_overrides: record.header_overrides.clone(),
        body_overrides: record.body_overrides.clone(),
        transform_options: record.transform_options.clone(),
        endpoints: record.endpoints.clone(),
        model_protocols: record.model_protocols.clone(),
        tags: normalize_channel_tags_lenient(&record.tags),
        key_strategy: super::credential_schedule::schedule_strategy_or_default(
            &record.key_strategy,
        )
        .to_string(),
        models: record.models.clone(),
        auto_sync_models: record.auto_sync_models,
        auto_sync_model_pattern: record.auto_sync_model_pattern.clone(),
        last_auto_sync_at: record.last_auto_sync_at.clone(),
        usage_query: record
            .usage_query
            .as_ref()
            .map(CustomChannelUsageQueryView::from_config),
        enabled: record.enabled,
        remark: record.remark.clone(),
        proxy: record.proxy.clone(),
        rate_limit: record.rate_limit.clone(),
        referenced_route_count,
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
    }
}

fn build_create_record(
    db: &SqliteDbState,
    input: CustomChannelCreateInput,
) -> Result<CustomChannelRecord, String> {
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err("Channel name cannot be empty".to_string());
    }
    let protocol = normalize_protocol(&input.protocol)?.to_string();
    let base_url = normalize_base_url(db, &input.base_url)?;
    let api_keys = parse_api_keys(&input.api_key);
    if api_keys.is_empty() {
        return Err("API key cannot be empty".to_string());
    }
    let key_strategy = match input.key_strategy.as_deref() {
        Some(strategy) => super::credential_schedule::normalize_schedule_strategy(strategy)?,
        None => default_key_strategy(),
    };
    let endpoints = normalize_endpoint_overrides(db, input.endpoints.unwrap_or_default())?;
    let effective = resolve_effective_endpoints(&protocol, &base_url, &endpoints);
    let effective_protocols: Vec<String> = effective
        .iter()
        .map(|endpoint| endpoint.protocol.clone())
        .collect();
    let model_protocols = normalize_model_protocols(
        input.model_protocols.unwrap_or_default(),
        &effective_protocols,
    )?;
    let usage_query = match input.usage_query {
        Some(config) => Some(super::channel_usage::normalize_usage_config_for_channel(
            db,
            Some(&base_url),
            config,
        )?),
        None => None,
    };
    Ok(CustomChannelRecord {
        id: format!(
            "{CUSTOM_CHANNEL_ID_PREFIX}{}",
            uuid::Uuid::new_v4().simple()
        ),
        name,
        protocol,
        base_url,
        api_key: api_keys.first().cloned().unwrap_or_default(),
        api_keys,
        key_strategy,
        disabled_api_keys: Vec::new(),
        header_overrides: normalize_header_overrides(input.header_overrides.unwrap_or_default()),
        body_overrides: normalize_body_overrides(input.body_overrides.unwrap_or_default())?,
        transform_options: normalize_transform_options(
            input.transform_options.unwrap_or_default(),
        )?,
        endpoints,
        model_protocols,
        tags: normalize_channel_tags(&input.tags.unwrap_or_default())?,
        models: normalize_models(input.models)?,
        auto_sync_models: input.auto_sync_models.unwrap_or(false),
        auto_sync_model_pattern: validate_model_filter_pattern(
            input.auto_sync_model_pattern.as_deref().unwrap_or_default(),
        )?,
        last_auto_sync_at: None,
        usage_query,
        enabled: input.enabled.unwrap_or(true),
        remark: input.remark.unwrap_or_default().trim().to_string(),
        proxy: normalize_proxy_selection(input.proxy)?,
        rate_limit: normalize_rate_limit_config(input.rate_limit)?,
        created_at: String::new(),
        updated_at: String::new(),
    })
}

fn apply_update(
    db: &SqliteDbState,
    mut record: CustomChannelRecord,
    input: CustomChannelUpdateInput,
) -> Result<CustomChannelRecord, String> {
    if let Some(name) = input.name {
        let name = name.trim();
        if name.is_empty() {
            return Err("Channel name cannot be empty".to_string());
        }
        record.name = name.to_string();
    }
    if let Some(protocol) = input.protocol {
        record.protocol = normalize_protocol(&protocol)?.to_string();
    }
    if let Some(base_url) = input.base_url {
        record.base_url = normalize_base_url(db, &base_url)?;
    }
    if let Some(api_key) = input.api_key {
        if !api_key.trim().is_empty() {
            let api_keys = parse_api_keys(&api_key);
            if api_keys.is_empty() {
                return Err("API key cannot be empty".to_string());
            }
            record.api_key = api_keys.first().cloned().unwrap_or_default();
            record.api_keys = api_keys;
        }
    }
    if let Some(api_keys) = input.api_keys {
        let api_keys = normalize_api_key_list(api_keys);
        if api_keys.is_empty() {
            return Err("API key cannot be empty".to_string());
        }
        record.api_key = api_keys.first().cloned().unwrap_or_default();
        record.api_keys = api_keys;
    }
    // Disabled entries are meaningless once their key is gone; prune them
    // before applying an explicit replacement so the stored list only ever
    // refers to keys the channel still owns.
    let effective_keys = record.effective_api_keys();
    let key_set: HashSet<&String> = effective_keys.iter().collect();
    record.disabled_api_keys.retain(|key| key_set.contains(key));
    if let Some(disabled_api_keys) = input.disabled_api_keys {
        let mut seen = HashSet::new();
        record.disabled_api_keys = disabled_api_keys
            .into_iter()
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty() && key_set.contains(key))
            .filter(|key| seen.insert(key.clone()))
            .collect();
    }
    let disabled_count = effective_keys
        .iter()
        .filter(|key| record.disabled_api_keys.contains(key))
        .count();
    if !effective_keys.is_empty() && disabled_count >= effective_keys.len() {
        return Err("At least one API key must remain enabled".to_string());
    }
    if let Some(key_strategy) = input.key_strategy {
        record.key_strategy =
            super::credential_schedule::normalize_schedule_strategy(&key_strategy)?;
    }
    if let Some(header_overrides) = input.header_overrides {
        record.header_overrides = normalize_header_overrides(header_overrides);
    }
    if let Some(body_overrides) = input.body_overrides {
        record.body_overrides = normalize_body_overrides(body_overrides)?;
    }
    if let Some(transform_options) = input.transform_options {
        record.transform_options = normalize_transform_options(transform_options)?;
    }
    if let Some(endpoints) = input.endpoints {
        record.endpoints = normalize_endpoint_overrides(db, endpoints)?;
    }
    // Validate the final model-protocol rules against the final endpoint
    // surface. Existing rules are never dropped silently: removing an endpoint
    // they still reference must fail, while disabled rules stay as drafts.
    let effective =
        resolve_effective_endpoints(&record.protocol, &record.base_url, &record.endpoints);
    let effective_protocols: Vec<String> = effective
        .iter()
        .map(|endpoint| endpoint.protocol.clone())
        .collect();
    let model_protocols = input
        .model_protocols
        .unwrap_or_else(|| record.model_protocols.clone());
    record.model_protocols = normalize_model_protocols(model_protocols, &effective_protocols)?;
    if let Some(tags) = input.tags {
        record.tags = normalize_channel_tags(&tags)?;
    }
    if let Some(models) = input.models {
        record.models = normalize_models(models)?;
    }
    if let Some(auto_sync_models) = input.auto_sync_models {
        record.auto_sync_models = auto_sync_models;
    }
    if let Some(pattern) = input.auto_sync_model_pattern {
        record.auto_sync_model_pattern = validate_model_filter_pattern(&pattern)?;
    }
    if let Some(usage_query) = input.usage_query {
        let normalized = super::channel_usage::normalize_usage_config_for_channel(
            db,
            Some(&record.base_url),
            usage_query,
        )?;
        record.usage_query = Some(normalized);
    }
    if let Some(enabled) = input.enabled {
        record.enabled = enabled;
    }
    if let Some(remark) = input.remark {
        record.remark = remark.trim().to_string();
    }
    if let Some(proxy) = input.proxy {
        record.proxy = normalize_proxy_selection(Some(proxy))?;
    }
    if let Some(rate_limit) = input.rate_limit {
        record.rate_limit = normalize_rate_limit_config(Some(rate_limit))?;
    }
    Ok(record)
}

pub fn list_custom_channel_views(db: &SqliteDbState) -> Result<Vec<CustomChannelView>, String> {
    let routes = model_router::list_model_routes(db)?;
    list_custom_channel_records(db)?
        .into_iter()
        .map(|record| {
            let referenced = routes
                .iter()
                .filter(|route| {
                    route
                        .targets
                        .iter()
                        .any(|target| target.provider_id == record.id)
                })
                .count();
            Ok(view_from_record(&record, referenced))
        })
        .collect()
}

pub fn create_custom_channel(
    db: &SqliteDbState,
    input: CustomChannelCreateInput,
) -> Result<CustomChannelView, String> {
    let record = build_create_record(db, input)?;
    write_custom_channel(db, &record)?;
    bump_rate_limit_config_generation();
    let stored = get_custom_channel_record(db, &record.id)?
        .ok_or_else(|| format!("Custom channel '{}' disappeared after write", record.id))?;
    Ok(view_from_record(
        &stored,
        referenced_route_count(db, &stored.id)?,
    ))
}

pub fn update_custom_channel(
    db: &SqliteDbState,
    input: CustomChannelUpdateInput,
) -> Result<CustomChannelView, String> {
    let id = input.id.trim().to_string();
    if id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let existing = get_custom_channel_record(db, &id)?
        .ok_or_else(|| format!("Custom channel '{id}' was not found"))?;
    let record = apply_update(db, existing, input)?;
    write_custom_channel(db, &record)?;
    bump_rate_limit_config_generation();
    let stored = get_custom_channel_record(db, &id)?
        .ok_or_else(|| format!("Custom channel '{id}' disappeared after write"))?;
    Ok(view_from_record(
        &stored,
        referenced_route_count(db, &stored.id)?,
    ))
}

/// Compute tag updates for several custom channels through an already-locked
/// connection, without committing. Validation runs for every target before any
/// record is written; the caller owns the enclosing transaction so a failure in
/// another store can roll these writes back together.
pub(crate) fn bulk_manage_custom_channel_tags_in_conn(
    conn: &Connection,
    channel_ids: &[String],
    add_tags: &[String],
    remove_tags: &[String],
) -> Result<Vec<CustomChannelRecord>, String> {
    let add_tags = normalize_channel_tags(add_tags)?;
    let remove_tags = normalize_channel_tags(remove_tags)?;
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut records: Vec<CustomChannelRecord> = Vec::new();
    let mut changed_records: Vec<CustomChannelRecord> = Vec::new();
    for raw_id in channel_ids {
        let id = raw_id.trim();
        if id.is_empty() || !seen_ids.insert(id.to_string()) {
            continue;
        }
        let Some(mut record) = get_custom_channel_record_from_conn(conn, id)? else {
            continue;
        };
        let existing = normalize_channel_tags_lenient(&record.tags);
        let mut final_tags: Vec<String> = existing
            .into_iter()
            .filter(|tag| !remove_tags.contains(tag))
            .collect();
        for tag in &add_tags {
            if !final_tags.contains(tag) {
                final_tags.push(tag.clone());
            }
        }
        let final_tags = normalize_channel_tags(&final_tags)?;
        let changed = record.tags != final_tags;
        record.tags = final_tags;
        records.push(record.clone());
        if changed {
            changed_records.push(record);
        }
    }
    // Validate every target before writing anything so a failure on a later
    // channel cannot leave earlier channels half updated.
    for record in &changed_records {
        write_custom_channel_in_conn(conn, record)?;
    }
    Ok(records)
}

fn views_for_records(
    records: &[CustomChannelRecord],
    routes: &[model_router::PluginModelRouteRecord],
) -> Vec<CustomChannelView> {
    records
        .iter()
        .map(|record| {
            let referenced = routes
                .iter()
                .filter(|route| {
                    route
                        .targets
                        .iter()
                        .any(|target| target.provider_id == record.id)
                })
                .count();
            view_from_record(record, referenced)
        })
        .collect()
}

/// Build the public views for already-updated custom channel records.
pub(crate) fn custom_channel_views_for_records(
    db: &SqliteDbState,
    records: &[CustomChannelRecord],
) -> Result<Vec<CustomChannelView>, String> {
    let routes = model_router::list_model_routes(db)?;
    Ok(views_for_records(records, &routes))
}

/// Apply the same add/remove tag operation to several custom channels.
///
/// Missing ids are skipped without failing. Every existing targeted channel is
/// returned as an updated view; records are only rewritten when their tags
/// actually changed.
pub fn bulk_manage_custom_channel_tags(
    db: &SqliteDbState,
    channel_ids: &[String],
    add_tags: &[String],
    remove_tags: &[String],
) -> Result<Vec<CustomChannelView>, String> {
    let records = db.with_conn(|conn| {
        bulk_manage_custom_channel_tags_in_conn(conn, channel_ids, add_tags, remove_tags)
    })?;
    custom_channel_views_for_records(db, &records)
}

pub fn delete_custom_channel(
    db: &SqliteDbState,
    id: &str,
) -> Result<DeleteCustomChannelResult, String> {
    let id = id.trim().to_string();
    if id.is_empty() {
        return Err("Custom channel id cannot be empty".to_string());
    }
    let referenced_route_count = referenced_route_count(db, &id)?;
    let deleted = db.with_conn(|conn| db_delete(conn, table(), &id))?;
    if !deleted {
        return Err(format!("Custom channel '{id}' was not found"));
    }
    bump_rate_limit_config_generation();
    Ok(DeleteCustomChannelResult {
        id,
        referenced_route_count,
    })
}

/// The virtual plugin provider row the CLI integration publishes for a custom
/// channel. Never touches the Bun host.
pub fn provider_row_for_cli(
    db: &SqliteDbState,
    provider_id: &str,
) -> Result<PluginProviderRow, String> {
    let id = provider_id.trim();
    let record =
        get_custom_channel_record(db, id)?.ok_or_else(|| format!("自定义渠道 '{id}' 不存在"))?;
    if !record.enabled {
        return Err(format!(
            "自定义渠道 '{}' 已停用，请先启用后再添加到 CLI",
            record.id
        ));
    }
    if record.models.is_empty() {
        return Err(format!(
            "自定义渠道 '{}' 尚未配置任何模型，请先添加模型",
            record.id
        ));
    }
    // CLI takeover can only speak a Chat protocol. Pick the first effective
    // endpoint (primary first, then overrides) that is Chat-capable instead of
    // assuming the primary protocol is one.
    let effective =
        resolve_effective_endpoints(&record.protocol, &record.base_url, &record.endpoints);
    let chat_protocol = effective
        .iter()
        .map(|endpoint| endpoint.protocol.as_str())
        .find(|protocol| protocol_ai_protocol(protocol).is_some());
    let Some(chat_protocol) = chat_protocol else {
        return Err(format!(
            "自定义渠道 '{}' 没有可用于 CLI 的对话协议端点",
            record.id
        ));
    };
    let npm = protocol_npm(chat_protocol).ok_or_else(|| {
        format!(
            "自定义渠道 '{}' 使用了不支持的协议 '{}'",
            record.id, chat_protocol
        )
    })?;
    let name = if record.name.trim().is_empty() {
        record.id.clone()
    } else {
        record.name.clone()
    };
    let models = record
        .models
        .iter()
        .map(|model| PluginModelInfo {
            id: model.id.clone(),
            name: if model.name.trim().is_empty() {
                model.id.clone()
            } else {
                model.name.clone()
            },
            npm: npm.to_string(),
            url: String::new(),
            api_id: model.api_id.clone(),
            also: Vec::new(),
            outputs: vec!["text".to_string()],
            outputs_said: true,
            decides: false,
            serves: String::new(),
        })
        .collect::<Vec<_>>();
    Ok(PluginProviderRow {
        id: record.id.clone(),
        spec: CUSTOM_CHANNEL_PLUGIN_SPEC.to_string(),
        name,
        api: record.base_url.clone(),
        npm: npm.to_string(),
        models,
        ..PluginProviderRow::default()
    })
}

/// The model a requested public id maps to. Exact id first, then a declared
/// vendor `api_id` (so a client that already sends the vendor id still resolves
/// the channel's own model metadata).
fn find_channel_model<'a>(
    models: &'a [CustomChannelModel],
    requested_model: &str,
) -> Option<&'a CustomChannelModel> {
    let requested_model = requested_model.trim();
    if requested_model.is_empty() {
        return None;
    }
    models
        .iter()
        .find(|model| model.id == requested_model)
        .or_else(|| {
            models
                .iter()
                .find(|model| !model.api_id.is_empty() && model.api_id == requested_model)
        })
}

/// The enabled per-model protocol rule that applies to `requested_model`.
///
/// An exact rule for the requested id wins; otherwise the channel's own model
/// entry (matched by public id or vendor id) may name the rule.
fn match_model_protocol_rule<'a>(
    record: &'a CustomChannelRecord,
    requested_model: &str,
) -> Option<&'a CustomChannelModelProtocol> {
    let requested_model = requested_model.trim();
    if requested_model.is_empty() {
        return None;
    }
    if let Some(rule) = record
        .model_protocols
        .iter()
        .find(|rule| rule.enabled && rule.model == requested_model)
    {
        return Some(rule);
    }
    let model = find_channel_model(&record.models, requested_model)?;
    record.model_protocols.iter().find(|rule| {
        rule.enabled
            && (rule.model == model.id || (!model.api_id.is_empty() && rule.model == model.api_id))
    })
}

/// Candidate endpoints for a model, narrowed and ordered by its rule.
///
/// Configuration drift (a rule naming endpoints that no longer exist) falls
/// back to the full endpoint list so a request is still served.
fn candidate_endpoints<'a>(
    effective: &'a [CustomChannelEndpointOverride],
    rule: Option<&CustomChannelModelProtocol>,
) -> Vec<&'a CustomChannelEndpointOverride> {
    let Some(rule) = rule else {
        return effective.iter().collect();
    };
    let mut candidates: Vec<&CustomChannelEndpointOverride> = Vec::new();
    for protocol in &rule.protocols {
        if let Some(endpoint) = effective
            .iter()
            .find(|endpoint| endpoint.protocol == *protocol)
        {
            if !candidates
                .iter()
                .any(|existing| existing.protocol == *protocol)
            {
                candidates.push(endpoint);
            }
        }
    }
    if candidates.is_empty() {
        effective.iter().collect()
    } else {
        candidates
    }
}

/// Pick the endpoint for one request: an inbound-protocol match enables
/// lossless passthrough; otherwise the first candidate wins.
fn select_custom_channel_endpoint<'a>(
    effective: &'a [CustomChannelEndpointOverride],
    rule: Option<&CustomChannelModelProtocol>,
    inbound_protocol: Option<AiProtocol>,
) -> &'a CustomChannelEndpointOverride {
    let candidates = candidate_endpoints(effective, rule);
    if let Some(inbound) = inbound_protocol {
        if let Some(endpoint) = candidates
            .iter()
            .find(|endpoint| protocol_ai_protocol(&endpoint.protocol) == Some(inbound))
        {
            return endpoint;
        }
    }
    candidates[0]
}

/// Failure to resolve a custom-channel endpoint, keeping "no capable endpoint"
/// distinguishable so routing can skip the channel or answer 501.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CustomChannelEndpointResolveError {
    /// The channel is enabled but has no endpoint whose protocol serves the
    /// requested request type.
    NotCapable {
        provider_id: String,
        request_type: GatewayRequestType,
        available_protocols: Vec<String>,
    },
    /// Any other resolution failure (missing, disabled, malformed).
    Other(String),
}

impl std::fmt::Display for CustomChannelEndpointResolveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotCapable {
                provider_id,
                request_type,
                available_protocols,
            } => write!(
                formatter,
                "Custom channel '{provider_id}' has no endpoint capable of {} requests (available protocols: {})",
                request_type.as_str(),
                if available_protocols.is_empty() {
                    "none".to_string()
                } else {
                    available_protocols.join(", ")
                }
            ),
            Self::Other(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for CustomChannelEndpointResolveError {}

/// A resolved custom-channel endpoint for any gateway request type.
///
/// Unlike [`CustomChannelEndpoint`] this is not tied to a chat [`AiProtocol`],
/// so non-chat endpoints (embeddings, rerank, decisions, image generation)
/// resolve through the same capability-filtered path.
#[derive(Clone, Debug)]
pub struct CustomChannelRequestEndpoint {
    pub provider_id: String,
    pub provider_name: String,
    pub base_url: String,
    /// First active key; the gateway may switch to another entry of `api_keys`.
    pub api_key: String,
    /// Every enabled key, so retries never re-read the database.
    pub api_keys: Vec<String>,
    pub key_strategy: String,
    pub header_overrides: Vec<CustomHeaderOverride>,
    pub body_overrides: Vec<CustomBodyOverride>,
    pub transform_options: CustomTransformOptions,
    /// Canonical protocol string.
    pub protocol: String,
    pub format: ChannelEndpointFormat,
    pub custom_path: Option<String>,
    pub upstream_model_id: Option<String>,
    pub models: Vec<CustomChannelModel>,
    pub proxy: Option<ProxySelection>,
    pub rate_limit: Option<ChannelRateLimitConfig>,
}

/// Resolve one custom channel endpoint for `request_type`.
///
/// Candidate endpoints come from the channel's primary protocol plus its
/// configured overrides, narrowed by the model's protocol rule, then filtered
/// to the protocols that can serve `request_type`. An endpoint speaking
/// `inbound_format` is preferred (lossless passthrough); otherwise the first
/// capable candidate wins. Returns [`CustomChannelEndpointResolveError::NotCapable`]
/// when no candidate supports the request type.
pub fn resolve_custom_channel_endpoint_for_request(
    db: &SqliteDbState,
    provider_id: &str,
    requested_model: &str,
    request_type: GatewayRequestType,
    inbound_format: Option<ChannelEndpointFormat>,
) -> Result<CustomChannelRequestEndpoint, CustomChannelEndpointResolveError> {
    let id = provider_id.trim();
    let record = match get_custom_channel_record(db, id) {
        Ok(Some(record)) => record,
        Ok(None) => {
            return Err(CustomChannelEndpointResolveError::Other(format!(
                "Custom channel '{id}' was not found"
            )))
        }
        Err(error) => return Err(CustomChannelEndpointResolveError::Other(error)),
    };
    if !record.enabled {
        return Err(CustomChannelEndpointResolveError::Other(format!(
            "Custom channel '{id}' is disabled"
        )));
    }
    let effective =
        resolve_effective_endpoints(&record.protocol, &record.base_url, &record.endpoints);
    let rule = match_model_protocol_rule(&record, requested_model);
    let candidates = candidate_endpoints(&effective, rule);
    let capable = capable_protocols(request_type);
    let mut capable_candidates: Vec<(&CustomChannelEndpointOverride, &'static str)> = Vec::new();
    for candidate in &candidates {
        let Ok(protocol) = normalize_protocol(&candidate.protocol) else {
            continue;
        };
        if capable.contains(&protocol) {
            capable_candidates.push((candidate, protocol));
        }
    }
    if capable_candidates.is_empty() {
        return Err(CustomChannelEndpointResolveError::NotCapable {
            provider_id: record.id,
            request_type,
            available_protocols: effective
                .iter()
                .map(|endpoint| endpoint.protocol.clone())
                .collect(),
        });
    }
    let inbound_protocol = inbound_format.map(ChannelEndpointFormat::protocol);
    let (selected, protocol) = capable_candidates
        .iter()
        .find(|(_, protocol)| Some(*protocol) == inbound_protocol)
        .copied()
        .unwrap_or(capable_candidates[0]);
    let format = ChannelEndpointFormat::from_protocol(protocol).ok_or_else(|| {
        CustomChannelEndpointResolveError::Other(format!(
            "Custom channel '{}' has unsupported protocol '{}'",
            record.id, selected.protocol
        ))
    })?;
    let model = find_channel_model(&record.models, requested_model);
    let upstream_model_id = model.and_then(|model| {
        let api_id = model.api_id.trim();
        (!api_id.is_empty() && api_id != model.id).then(|| api_id.to_string())
    });
    let api_keys = record.active_api_keys();
    let custom_path = (!selected.path.trim().is_empty()).then(|| selected.path.trim().to_string());
    Ok(CustomChannelRequestEndpoint {
        provider_id: record.id.clone(),
        provider_name: if record.name.trim().is_empty() {
            record.id.clone()
        } else {
            record.name.clone()
        },
        base_url: non_blank_or(&selected.base_url, &record.base_url),
        api_key: api_keys.first().cloned().unwrap_or_default(),
        api_keys,
        key_strategy: super::credential_schedule::schedule_strategy_or_default(
            &record.key_strategy,
        )
        .to_string(),
        header_overrides: record.header_overrides.clone(),
        body_overrides: record.body_overrides.clone(),
        transform_options: record.transform_options.clone(),
        protocol: protocol.to_string(),
        format,
        custom_path,
        upstream_model_id,
        models: record.models.clone(),
        proxy: record.proxy.clone(),
        rate_limit: record.rate_limit.clone(),
    })
}

/// Resolve one custom channel into the native chat endpoint the gateway sends
/// to.
///
/// Endpoint candidates come from the channel's primary protocol plus its
/// configured overrides, optionally narrowed by the model's protocol rule.
/// `inbound_protocol` prefers an endpoint that speaks the client's protocol so
/// the gateway can pass the body through without conversion. Only Chat-capable
/// endpoints are eligible.
pub fn resolve_custom_channel_endpoint(
    db: &SqliteDbState,
    provider_id: &str,
    requested_model: &str,
    inbound_protocol: Option<AiProtocol>,
) -> Result<CustomChannelEndpoint, String> {
    let endpoint = resolve_custom_channel_endpoint_for_request(
        db,
        provider_id,
        requested_model,
        GatewayRequestType::Chat,
        inbound_protocol.map(ChannelEndpointFormat::from),
    )
    .map_err(|error| error.to_string())?;
    let target_protocol = endpoint.format.ai_protocol().ok_or_else(|| {
        format!(
            "Custom channel '{}' has unsupported protocol '{}'",
            endpoint.provider_id, endpoint.protocol
        )
    })?;
    let npm = protocol_npm(&endpoint.protocol).ok_or_else(|| {
        format!(
            "Custom channel '{}' has unsupported protocol '{}'",
            endpoint.provider_id, endpoint.protocol
        )
    })?;
    Ok(CustomChannelEndpoint {
        provider_id: endpoint.provider_id,
        provider_name: endpoint.provider_name,
        base_url: endpoint.base_url,
        api_key: endpoint.api_key,
        api_keys: endpoint.api_keys,
        key_strategy: endpoint.key_strategy,
        header_overrides: endpoint.header_overrides,
        body_overrides: endpoint.body_overrides,
        transform_options: endpoint.transform_options,
        protocol: endpoint.protocol,
        target_protocol,
        npm: npm.to_string(),
        custom_path: endpoint.custom_path,
        upstream_model_id: endpoint.upstream_model_id,
        models: endpoint.models,
        proxy: endpoint.proxy,
        rate_limit: endpoint.rate_limit,
    })
}

/// Resolve one gateway channel: custom channels stay in-process, everything
/// else goes through the Bun-hosted plugin bridge.
pub async fn resolve_channel_endpoint(
    manager: Option<&PluginManagerState>,
    db: &SqliteDbState,
    plugin_spec: Option<&str>,
    provider_id: &str,
    requested_model: &str,
    inbound_protocol: Option<AiProtocol>,
    fallback_protocol: AiProtocol,
) -> Result<ChannelEndpoint, String> {
    if is_custom_provider(provider_id, plugin_spec) {
        return Ok(ChannelEndpoint::DirectHttp(
            resolve_custom_channel_endpoint(db, provider_id, requested_model, inbound_protocol)?,
        ));
    }
    let Some(manager) = manager else {
        return Err("The plugin runtime is not available in this build session.".to_string());
    };
    Ok(ChannelEndpoint::PluginHost(
        crate::plugins::gateway_bridge::resolve_plugin_provider_endpoint(
            manager,
            plugin_spec,
            provider_id,
            requested_model,
            fallback_protocol,
        )
        .await?,
    ))
}

/// Build the plugin-endpoint view of a custom channel so the existing model
/// catalog response shapers can be reused unchanged.
pub fn plugin_endpoint_from_custom(endpoint: &CustomChannelEndpoint) -> PluginProviderEndpoint {
    PluginProviderEndpoint {
        provider_id: endpoint.provider_id.clone(),
        plugin_spec: CUSTOM_CHANNEL_PLUGIN_SPEC.to_string(),
        provider_name: endpoint.provider_name.clone(),
        base_url: endpoint.base_url.clone(),
        npm: endpoint.npm.clone(),
        target_protocol: endpoint.target_protocol,
        upstream_model_id: endpoint.upstream_model_id.clone(),
        models: endpoint
            .models
            .iter()
            .map(|model| PluginModelInfo {
                id: model.id.clone(),
                name: if model.name.trim().is_empty() {
                    model.id.clone()
                } else {
                    model.name.clone()
                },
                npm: endpoint.npm.clone(),
                url: String::new(),
                api_id: model.api_id.clone(),
                also: Vec::new(),
                outputs: vec!["text".to_string()],
                outputs_said: true,
                decides: false,
                serves: String::new(),
            })
            .collect(),
    }
}

/// The base URL discovery/connectivity requests are appended to.
///
/// A user may store either an origin (`https://api.openai.com`) or an already
/// versioned base (`https://api.openai.com/v1`). Discovery helpers append the
/// endpoint path themselves, so add the version segment only when missing.
fn channel_api_base_url(protocol: &str, base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let last_segment = base.rsplit('/').next().unwrap_or(base);
    let has_version = matches!(
        last_segment,
        "v1" | "v1beta" | "v1alpha" | "v2" | "v2beta" | "v3"
    );
    if has_version {
        return base.to_string();
    }
    if protocol == PROTOCOL_GEMINI {
        format!("{base}/v1beta")
    } else {
        format!("{base}/v1")
    }
}

fn channel_discovery_sdk(protocol: &str) -> (ApiType, Option<&'static str>) {
    match protocol {
        PROTOCOL_ANTHROPIC => (ApiType::Native, Some("@ai-sdk/anthropic")),
        PROTOCOL_GEMINI => (ApiType::Native, Some("@ai-sdk/google")),
        _ => (ApiType::OpenaiCompat, None),
    }
}

fn channel_connectivity_format(protocol: &str) -> Option<ConnectivityApiFormat> {
    match protocol {
        PROTOCOL_OPENAI_CHAT => Some(ConnectivityApiFormat::OpenaiChat),
        PROTOCOL_OPENAI_RESPONSES => Some(ConnectivityApiFormat::OpenaiResponses),
        PROTOCOL_ANTHROPIC => Some(ConnectivityApiFormat::AnthropicMessages),
        PROTOCOL_GEMINI => Some(ConnectivityApiFormat::GeminiNative),
        _ => None,
    }
}

struct ResolvedChannelInput {
    id: Option<String>,
    /// Stored channel name, when the probe resolves one. Diagnostic traces use
    /// it so a renamed channel remains recognizable after the fact.
    name: Option<String>,
    base_url: String,
    protocol: String,
    api_key: Option<String>,
    header_overrides: Vec<CustomHeaderOverride>,
    body_overrides: Vec<CustomBodyOverride>,
    transform_options: CustomTransformOptions,
    models: Vec<CustomChannelModel>,
    proxy: Option<ProxySelection>,
}

/// Merge an optional stored record with the request's per-field overrides.
fn resolve_channel_input(
    db: &SqliteDbState,
    id: Option<&str>,
    base_url: Option<&str>,
    protocol: Option<&str>,
    api_key: Option<&str>,
) -> Result<ResolvedChannelInput, String> {
    let record = match id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => Some(
            get_custom_channel_record(db, id)?
                .ok_or_else(|| format!("Custom channel '{id}' was not found"))?,
        ),
        None => None,
    };
    let base_url = match base_url.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => normalize_base_url(db, value)?,
        None => record
            .as_ref()
            .map(|record| record.base_url.clone())
            .ok_or_else(|| "Base URL is required".to_string())?,
    };
    let protocol = match protocol.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => normalize_protocol(value)?.to_string(),
        None => record
            .as_ref()
            .map(|record| record.protocol.clone())
            .ok_or_else(|| "Protocol is required".to_string())?,
    };
    let api_key = match api_key.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => parse_api_keys(value).first().cloned(),
        // Disabled keys must never be used for discovery or probes either.
        None => record
            .as_ref()
            .and_then(|record| record.active_api_keys().first().cloned()),
    };
    let header_overrides = record
        .as_ref()
        .map(|record| record.header_overrides.clone())
        .unwrap_or_default();
    let body_overrides = record
        .as_ref()
        .map(|record| record.body_overrides.clone())
        .unwrap_or_default();
    let transform_options = record
        .as_ref()
        .map(|record| record.transform_options.clone())
        .unwrap_or_default();
    Ok(ResolvedChannelInput {
        id: record.as_ref().map(|record| record.id.clone()),
        name: record.as_ref().map(|record| record.name.clone()),
        base_url,
        protocol,
        api_key,
        header_overrides,
        body_overrides,
        transform_options,
        models: record
            .as_ref()
            .map(|record| record.models.clone())
            .unwrap_or_default(),
        proxy: record.and_then(|record| record.proxy),
    })
}

pub async fn fetch_custom_channel_models(
    db: &SqliteDbState,
    input: FetchCustomChannelModelsInput,
) -> Result<FetchModelsResponse, String> {
    let channel = resolve_channel_input(
        db,
        input.id.as_deref(),
        input.base_url.as_deref(),
        input.protocol.as_deref(),
        input.api_key.as_deref(),
    )?;
    let (api_type, sdk_type) = channel_discovery_sdk(&channel.protocol);
    // Discovery must see exactly the headers inference sees, including
    // `delete`/`rename`/`copy`; applying them server-side also prevents a
    // lowercase `set authorization` from producing two auth headers.
    let header_overrides = channel.header_overrides.clone();
    let header_transform = move |headers: &mut Vec<(String, String)>| {
        apply_header_overrides_to_vec(headers, &header_overrides);
    };
    models_api::fetch_provider_models_with_db_and_header_transform_and_proxy(
        db,
        FetchModelsRequest {
            provider_id: None,
            base_url: channel_api_base_url(&channel.protocol, &channel.base_url),
            api_key: channel.api_key.clone(),
            headers: None,
            api_type,
            sdk_type: sdk_type.map(str::to_string),
            custom_url: None,
            config_value_mode: None,
        },
        Some(&header_transform),
        channel.proxy.as_ref(),
    )
    .await
}

/// Fetch the upstream model list, filter it, and merge it into the channel.
///
/// `_http_client` is accepted so callers that already hold the manager's
/// proxy-aware client can share it; discovery itself reuses
/// [`fetch_custom_channel_models`], which builds its own proxy-aware client.
///
/// The filter regex is validated **before** any network request. When
/// `persist` is set and the channel exists, the merged model list and a fresh
/// `last_auto_sync_at` are written back and the updated view is returned.
pub async fn sync_custom_channel_models(
    db: &SqliteDbState,
    _http_client: &reqwest::Client,
    input: SyncCustomChannelModelsInput,
) -> Result<CustomChannelSyncModelsResult, String> {
    let SyncCustomChannelModelsInput {
        id,
        protocol,
        base_url,
        api_key,
        pattern,
        existing_models,
        persist,
    } = input;
    let channel_id = id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let record = match channel_id.as_deref() {
        Some(id) => Some(
            get_custom_channel_record(db, id)?
                .ok_or_else(|| format!("Custom channel '{id}' was not found"))?,
        ),
        None => None,
    };
    // An explicit pattern wins; otherwise the stored channel pattern applies.
    // Validate before fetching so a broken regex never costs a request.
    let pattern_source = match pattern.as_deref() {
        Some(pattern) => pattern.to_string(),
        None => record
            .as_ref()
            .map(|record| record.auto_sync_model_pattern.clone())
            .unwrap_or_default(),
    };
    let effective_pattern = validate_model_filter_pattern(&pattern_source)?;

    let fetched = fetch_custom_channel_models(
        db,
        FetchCustomChannelModelsInput {
            id: channel_id,
            base_url,
            protocol,
            api_key,
        },
    )
    .await?;
    let fetched_count = fetched.models.len();
    let matched = filter_fetched_models_by_pattern(&fetched.models, &effective_pattern)?;
    let matched_count = matched.len();
    let baseline = existing_models.unwrap_or_else(|| {
        record
            .as_ref()
            .map(|record| record.models.clone())
            .unwrap_or_default()
    });
    let (models, added_count) = merge_synced_channel_models(&baseline, &matched);

    let channel = if persist {
        match record {
            Some(mut updated) => {
                updated.models = models.clone();
                updated.last_auto_sync_at = Some(Utc::now().to_rfc3339());
                write_custom_channel(db, &updated)?;
                let stored = get_custom_channel_record(db, &updated.id)?.ok_or_else(|| {
                    format!("Custom channel '{}' disappeared after write", updated.id)
                })?;
                Some(view_from_record(
                    &stored,
                    referenced_route_count(db, &stored.id)?,
                ))
            }
            None => None,
        }
    } else {
        None
    };

    Ok(CustomChannelSyncModelsResult {
        fetched_count,
        matched_count,
        added_count,
        models,
        channel,
    })
}

pub async fn test_custom_channel_model(
    db: &SqliteDbState,
    paths: Option<&PluginPaths>,
    input: TestCustomChannelModelInput,
) -> Result<CustomChannelModelTestResult, String> {
    let model_id = input.model_id.trim().to_string();
    if model_id.is_empty() {
        return Err("Model id cannot be empty".to_string());
    }
    let mut channel = resolve_channel_input(
        db,
        input.id.as_deref(),
        input.base_url.as_deref(),
        input.protocol.as_deref(),
        input.api_key.as_deref(),
    )?;
    // Without an explicit protocol, probe the protocol the model actually
    // resolves to: an enabled per-model rule (or the channel primary) decides.
    // With an explicit protocol, reuse the configured endpoint override for
    // that protocol when one exists. Both paths reuse the endpoint's base URL
    // and path unless the caller supplied a base URL explicitly.
    let explicit_protocol = input
        .protocol
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let caller_base_url_supplied = input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some();
    let mut custom_path: Option<String> = None;
    if let Some(record_id) = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        if let Some(record) = get_custom_channel_record(db, record_id)? {
            let effective =
                resolve_effective_endpoints(&record.protocol, &record.base_url, &record.endpoints);
            let selected = if explicit_protocol.is_some() {
                effective
                    .iter()
                    .find(|endpoint| endpoint.protocol == channel.protocol)
            } else {
                let selected = select_custom_channel_endpoint(
                    &effective,
                    match_model_protocol_rule(&record, &model_id),
                    None,
                );
                channel.protocol = normalize_protocol(&selected.protocol)?.to_string();
                Some(selected)
            };
            if let Some(selected) = selected {
                if !caller_base_url_supplied {
                    channel.base_url = non_blank_or(&selected.base_url, &record.base_url);
                }
                let path = selected.path.trim();
                if !path.is_empty() {
                    custom_path = Some(path.to_string());
                }
            }
        }
    }
    let api_format = channel_connectivity_format(&channel.protocol)
        .ok_or_else(|| format!("Unsupported custom channel protocol '{}'", channel.protocol))?;
    let npm = protocol_npm(&channel.protocol)
        .ok_or_else(|| format!("Unsupported custom channel protocol '{}'", channel.protocol))?;
    // An explicit apiId wins; otherwise the stored model's mapping decides.
    // The public id is only sent when the channel declares no mapping.
    let test_model_id = input
        .api_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            channel
                .models
                .iter()
                .find(|model| model.id == model_id)
                .map(|model| model.api_id.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| model_id.clone());
    // Only a masked hint reaches the trace; the key itself stays in memory.
    let key_hint = channel.api_key.as_deref().map(api_key_preview);

    let client = http_client::client_with_proxy_selection(db, channel.proxy.as_ref(), 30, false).await?;
    let target_protocol = protocol_ai_protocol(&channel.protocol).unwrap_or(AiProtocol::OpenAiChat);
    // A custom path is relative to the endpoint's own base URL; the default
    // connectivity path still uses the protocol's versioned base.
    let request_base_url = if custom_path.is_some() {
        channel.base_url.clone()
    } else {
        channel_api_base_url(&channel.protocol, &channel.base_url)
    };
    let header_api_key = channel.api_key.clone().filter(|key| !key.trim().is_empty());
    let request = ConnectivityTestRequest {
        npm: npm.to_string(),
        api_format: Some(api_format),
        provider_id: channel.id.clone(),
        base_url: request_base_url,
        custom_path,
        api_key: channel.api_key.filter(|key| !key.trim().is_empty()),
        reasoning_effort: None,
        headers: None,
        prompt: DEFAULT_CONNECTIVITY_PROMPT.to_string(),
        temperature: None,
        max_tokens: None,
        max_output_tokens: None,
        stream: Some(false),
        body: None,
        model_ids: vec![test_model_id.clone()],
        timeout_secs: Some(30),
        config_value_mode: None,
        vision_probe: false,
    };
    // The probe must exercise the same request shape the gateway forwards.
    let transform_options = channel.transform_options.clone();
    let body_overrides = channel.body_overrides.clone();
    let body_transform = move |body: &mut Value| {
        apply_custom_transform_options(&transform_options, target_protocol, body);
        apply_custom_body_overrides(&body_overrides, body);
    };
    let header_overrides = channel.header_overrides.clone();
    let header_transform = move |headers: &mut Vec<(String, String)>| {
        // The shared connectivity helper uses Bearer for every protocol.
        // Custom channels authenticate the same way the gateway does.
        if let Some(key) = header_api_key.as_deref() {
            match target_protocol {
                AiProtocol::AnthropicMessages => {
                    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
                    headers.push(("x-api-key".to_string(), key.to_string()));
                }
                AiProtocol::GeminiNative => {
                    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("x-goog-api-key"));
                    headers.push(("x-goog-api-key".to_string(), key.to_string()));
                }
                AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => {}
            }
        }
        // User header overrides always run last and may replace the defaults.
        apply_header_overrides_to_vec(headers, &header_overrides);
    };
    let result = models_api::run_connectivity_test_for_model_with_transforms(
        &client,
        &request,
        &test_model_id,
        Some(&body_transform),
        Some(&header_transform),
    )
    .await;

    if let Some(paths) = paths {
        let request_body = serde_json::to_string(&result.request_body)
            .unwrap_or_else(|_| result.request_body.to_string());
        let response_body = result
            .response_body
            .as_ref()
            .map(|value| serde_json::to_string(value).unwrap_or_else(|_| value.to_string()));
        let mut run = TestRunRecord::new(
            "custom-channel",
            channel.id.clone().unwrap_or_else(|| "unsaved".to_string()),
            model_id.clone(),
            TestRunRequest {
                method: "POST".to_string(),
                url: result.request_url.clone(),
                headers: Some(result.request_headers.clone()),
                body: Some(request_body),
            },
            TestRunResponse {
                status_code: result.status_code,
                headers: result.response_headers.clone(),
                body: response_body,
            },
        );
        run.target_name = channel.name.clone().filter(|name| !name.is_empty());
        run.upstream_model_id = Some(test_model_id).filter(|id| id != &model_id);
        run.key_hint = key_hint;
        run.success = result.status == "success";
        run.status_code = result.status_code;
        run.latency_ms = result.total_ms;
        run.error = result.error_message.clone();
        append_test_run(paths, run);
    }

    Ok(CustomChannelModelTestResult {
        model_id,
        success: result.status == "success",
        latency_ms: result.total_ms,
        error: result.error_message,
    })
}

// ---- endpoint detection -----------------------------------------------------

/// Upper bound for one protocol probe. All four probes run concurrently, so a
/// detection call never waits much longer than this.
const DETECT_ENDPOINT_TIMEOUT_SECS: u64 = 15;

const DETECT_REASON_SUPPORTED: &str = "supported";
const DETECT_REASON_NOT_FOUND: &str = "not_found";
const DETECT_REASON_AUTH_ERROR: &str = "auth_error";
const DETECT_REASON_RATE_LIMITED: &str = "rate_limited";
const DETECT_REASON_SERVER_ERROR: &str = "server_error";
const DETECT_REASON_UNREACHABLE: &str = "unreachable";
const DETECT_REASON_INVALID_REQUEST: &str = "invalid_request";

/// Probe every supported protocol and report which ones the upstream exposes.
///
/// Detection never writes the database. Configured endpoint overrides are
/// reused (base URL and path) so the probe hits the same URL the gateway would
/// use; otherwise each protocol's default path is derived from the channel's
/// primary base URL.
pub async fn detect_custom_channel_endpoints(
    db: &SqliteDbState,
    input: DetectCustomChannelEndpointsInput,
) -> Result<DetectCustomChannelEndpointsResult, String> {
    let record = match input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) => Some(
            get_custom_channel_record(db, id)?
                .ok_or_else(|| format!("Custom channel '{id}' was not found"))?,
        ),
        None => None,
    };
    let base_url = match input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => normalize_base_url(db, value)?,
        None => record
            .as_ref()
            .map(|record| record.base_url.clone())
            .ok_or_else(|| "Base URL is required".to_string())?,
    };
    let api_key = match input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => parse_api_keys(value).first().cloned(),
        None => record
            .as_ref()
            .and_then(|record| record.active_api_keys().first().cloned()),
    };
    let header_overrides = record
        .as_ref()
        .map(|record| record.header_overrides.clone())
        .unwrap_or_default();
    let endpoints = record
        .as_ref()
        .map(|record| record.endpoints.clone())
        .unwrap_or_default();
    let models = record
        .as_ref()
        .map(|record| record.models.clone())
        .unwrap_or_default();
    let requested_model = input.model;

    let proxy = record.as_ref().and_then(|record| record.proxy.clone());
    let client =
        http_client::client_with_proxy_selection(db, proxy.as_ref(), DETECT_ENDPOINT_TIMEOUT_SECS, false)
            .await?;
    let (openai_chat, openai_responses, anthropic, gemini) = tokio::join!(
        detect_one_endpoint(
            &client,
            PROTOCOL_OPENAI_CHAT,
            &base_url,
            api_key.as_deref(),
            &header_overrides,
            &endpoints,
            &models,
            requested_model.as_deref(),
        ),
        detect_one_endpoint(
            &client,
            PROTOCOL_OPENAI_RESPONSES,
            &base_url,
            api_key.as_deref(),
            &header_overrides,
            &endpoints,
            &models,
            requested_model.as_deref(),
        ),
        detect_one_endpoint(
            &client,
            PROTOCOL_ANTHROPIC,
            &base_url,
            api_key.as_deref(),
            &header_overrides,
            &endpoints,
            &models,
            requested_model.as_deref(),
        ),
        detect_one_endpoint(
            &client,
            PROTOCOL_GEMINI,
            &base_url,
            api_key.as_deref(),
            &header_overrides,
            &endpoints,
            &models,
            requested_model.as_deref(),
        ),
    );
    Ok(DetectCustomChannelEndpointsResult {
        endpoints: vec![openai_chat, openai_responses, anthropic, gemini],
    })
}

fn detected_endpoint(
    protocol: &str,
    supported: bool,
    status_code: u16,
    reason: &str,
) -> DetectedCustomChannelEndpoint {
    DetectedCustomChannelEndpoint {
        protocol: protocol.to_string(),
        supported,
        status_code,
        reason: reason.to_string(),
    }
}

fn classify_detected_status(protocol: &str, status_code: u16) -> DetectedCustomChannelEndpoint {
    let (supported, reason) = match status_code {
        200..=299 => (true, DETECT_REASON_SUPPORTED),
        429 => (true, DETECT_REASON_RATE_LIMITED),
        404 | 405 => (false, DETECT_REASON_NOT_FOUND),
        401 | 403 => (false, DETECT_REASON_AUTH_ERROR),
        500..=599 => (false, DETECT_REASON_SERVER_ERROR),
        // Any other 4xx (400/422/...) proves the route exists and only the
        // probe payload was rejected.
        400..=499 => (true, DETECT_REASON_SUPPORTED),
        _ => (true, DETECT_REASON_SUPPORTED),
    };
    detected_endpoint(protocol, supported, status_code, reason)
}

#[allow(clippy::too_many_arguments)]
async fn detect_one_endpoint(
    client: &reqwest::Client,
    protocol: &str,
    channel_base_url: &str,
    api_key: Option<&str>,
    header_overrides: &[CustomHeaderOverride],
    endpoints: &[CustomChannelEndpointOverride],
    models: &[CustomChannelModel],
    requested_model: Option<&str>,
) -> DetectedCustomChannelEndpoint {
    let model = detect_probe_model(protocol, models, requested_model);
    let url = detect_probe_url(protocol, channel_base_url, endpoints, &model);
    if reqwest::Url::parse(&url).is_err() {
        return detected_endpoint(protocol, false, 0, DETECT_REASON_INVALID_REQUEST);
    }
    let body = detect_probe_body(protocol, &model);
    let mut header_map = reqwest::header::HeaderMap::new();
    for (name, value) in detect_probe_headers(protocol, api_key, header_overrides) {
        let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) else {
            return detected_endpoint(protocol, false, 0, DETECT_REASON_INVALID_REQUEST);
        };
        let Ok(value) = reqwest::header::HeaderValue::from_str(&value) else {
            return detected_endpoint(protocol, false, 0, DETECT_REASON_INVALID_REQUEST);
        };
        header_map.insert(name, value);
    }
    let response = match client
        .post(&url)
        .headers(header_map)
        .json(&body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return detected_endpoint(protocol, false, 0, DETECT_REASON_UNREACHABLE),
    };
    classify_detected_status(protocol, response.status().as_u16())
}

fn detect_probe_model(
    protocol: &str,
    models: &[CustomChannelModel],
    requested_model: Option<&str>,
) -> String {
    if let Some(model) = requested_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        return model.to_string();
    }
    for &keyword in detect_probe_model_keywords(protocol) {
        if let Some(model) = models.iter().find(|model| {
            model.id.to_ascii_lowercase().contains(keyword)
                || model.api_id.to_ascii_lowercase().contains(keyword)
        }) {
            return model_upstream_id(model);
        }
    }
    // Anthropic and Gemini gateways reject a foreign model family before the
    // route is exercised, which would turn "model missing" into a false
    // "endpoint missing". Their protocol placeholder is the safer probe.
    // OpenAI-compatible relays commonly serve claude/deepseek names, so an
    // arbitrary first model remains usable there.
    if matches!(protocol, PROTOCOL_OPENAI_CHAT | PROTOCOL_OPENAI_RESPONSES) {
        if let Some(model) = models.first() {
            return model_upstream_id(model);
        }
    }
    match protocol {
        PROTOCOL_ANTHROPIC => "claude-3-5-haiku-latest",
        PROTOCOL_GEMINI => "gemini-2.0-flash",
        _ => "gpt-4o-mini",
    }
    .to_string()
}

/// Model-family markers tried in order when a probe has no explicit model.
fn detect_probe_model_keywords(protocol: &str) -> &'static [&'static str] {
    match protocol {
        PROTOCOL_GEMINI => &["gemini"],
        PROTOCOL_ANTHROPIC => &["claude"],
        PROTOCOL_OPENAI_CHAT | PROTOCOL_OPENAI_RESPONSES => &["gpt", "o1", "o3", "o4", "codex"],
        _ => &[],
    }
}

fn model_upstream_id(model: &CustomChannelModel) -> String {
    let api_id = model.api_id.trim();
    if api_id.is_empty() {
        model.id.clone()
    } else {
        api_id.to_string()
    }
}

fn detect_probe_url(
    protocol: &str,
    channel_base_url: &str,
    endpoints: &[CustomChannelEndpointOverride],
    model: &str,
) -> String {
    if let Some(endpoint) = endpoints
        .iter()
        .find(|endpoint| endpoint.protocol == protocol)
    {
        let base_url = non_blank_or(&endpoint.base_url, channel_base_url);
        let path = endpoint.path.trim();
        if !path.is_empty() {
            return join_probe_url(&base_url, path).replace("{model}", model);
        }
        return default_probe_url(protocol, &base_url, model);
    }
    default_probe_url(protocol, channel_base_url, model)
}

fn default_probe_url(protocol: &str, base_url: &str, model: &str) -> String {
    match protocol {
        PROTOCOL_GEMINI => {
            let base = gemini_probe_base(base_url);
            let model = model.strip_prefix("models/").unwrap_or(model);
            format!("{base}/models/{model}:generateContent")
        }
        PROTOCOL_ANTHROPIC => format!(
            "{}/messages",
            channel_api_base_url(PROTOCOL_ANTHROPIC, base_url)
        ),
        PROTOCOL_OPENAI_RESPONSES => format!(
            "{}/responses",
            channel_api_base_url(PROTOCOL_OPENAI_RESPONSES, base_url)
        ),
        _ => format!(
            "{}/chat/completions",
            channel_api_base_url(PROTOCOL_OPENAI_CHAT, base_url)
        ),
    }
}

/// Gemini's base URL must not keep a trailing `/v1`: appending `/v1beta` to it
/// would produce `/v1/v1beta/...`. Versioned bases are respected; an origin or
/// unversioned path gets `/v1beta`.
fn gemini_probe_base(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/v1beta") || base.ends_with("/v1alpha") {
        return base.to_string();
    }
    if let Some(stripped) = base.strip_suffix("/v1") {
        return format!("{stripped}/v1beta");
    }
    format!("{base}/v1beta")
}

/// Whether a base URL's path ends in an API version token such as `v1`, `v2`
/// or `v4` (case-insensitive `v` followed by one or more ASCII digits).
///
/// Only the URL path is inspected: a bare host such as `http://v2` has no
/// path and is not treated as a version segment.
fn has_trailing_api_version_segment(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    let base_path = url.path().trim_end_matches('/');
    let last_segment = base_path.rsplit('/').next().unwrap_or_default();
    let mut chars = last_segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, 'v' | 'V') {
        return false;
    }
    let digits = chars.as_str();
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Join a configured endpoint path to its base URL, dropping a duplicated
/// version segment exactly like the runtime URL builder does.
fn join_probe_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let mut path = path.trim();
    if has_trailing_api_version_segment(base) && (path == "/v1" || path.starts_with("/v1/")) {
        path = path.strip_prefix("/v1").unwrap_or(path);
    } else if base.ends_with("/v1beta") || base.ends_with("/v1alpha") {
        for version in ["/v1beta", "/v1alpha", "/v1"] {
            if path == version {
                path = "";
                break;
            }
            if let Some(rest) = path.strip_prefix(version) {
                if rest.starts_with('/') {
                    path = rest;
                    break;
                }
            }
        }
    }
    format!("{base}{path}")
}

fn detect_probe_body(protocol: &str, model: &str) -> Value {
    match protocol {
        PROTOCOL_ANTHROPIC => serde_json::json!({
            "model": model,
            "max_tokens": 1,
            "messages": [{"role": "user", "content": "ping"}],
            "stream": false,
        }),
        PROTOCOL_GEMINI => serde_json::json!({
            "contents": [{"role": "user", "parts": [{"text": "ping"}]}],
            "generationConfig": {"maxOutputTokens": 1},
        }),
        PROTOCOL_OPENAI_RESPONSES => serde_json::json!({
            "model": model,
            "input": "ping",
            "max_output_tokens": 1,
            "stream": false,
        }),
        _ => serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": "ping"}],
            "max_tokens": 1,
            "stream": false,
        }),
    }
}

fn detect_probe_headers(
    protocol: &str,
    api_key: Option<&str>,
    header_overrides: &[CustomHeaderOverride],
) -> Vec<(String, String)> {
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    if let Some(key) = api_key.map(str::trim).filter(|key| !key.is_empty()) {
        match protocol {
            PROTOCOL_ANTHROPIC => {
                headers.push(("x-api-key".to_string(), key.to_string()));
                headers.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
            }
            PROTOCOL_GEMINI => headers.push(("x-goog-api-key".to_string(), key.to_string())),
            _ => headers.push(("authorization".to_string(), format!("Bearer {key}"))),
        }
    }
    apply_header_overrides_to_vec(&mut headers, header_overrides);
    headers
}

// ---- Tauri commands ---------------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_custom_channels(
    db: State<'_, SqliteDbState>,
) -> Result<Vec<CustomChannelView>, String> {
    list_custom_channel_views(db.inner())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_create_custom_channel<R: crate::host::Runtime>(
    app: AppHandle<R>,
    db: State<'_, SqliteDbState>,
    input: CustomChannelCreateInput,
) -> Result<CustomChannelView, String> {
    let view = create_custom_channel(db.inner(), input)?;
    if let Some(manager) = app.try_state::<PluginManagerState>() {
        manager
            .rate_limiter()
            .sync_channel_config(&view.id, view.rate_limit.as_ref());
    }
    let _ = app.emit("config-changed", "window");
    let _ = app.emit("config-changed", "custom-channels");
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_update_custom_channel<R: crate::host::Runtime>(
    app: AppHandle<R>,
    db: State<'_, SqliteDbState>,
    input: CustomChannelUpdateInput,
) -> Result<CustomChannelView, String> {
    let channel_id = input.id.trim().to_string();
    // `input.rate_limit == None` keeps the stored config untouched, so only a
    // save that carries a rate limit needs the previous value for diffing.
    let input_had_rate_limit = input.rate_limit.is_some();
    let previous_rate_limit = if input_had_rate_limit {
        get_custom_channel_record(db.inner(), &channel_id)
            .ok()
            .flatten()
            .and_then(|record| record.rate_limit)
    } else {
        None
    };
    let view = update_custom_channel(db.inner(), input)?;
    if let Some(manager) = app.try_state::<PluginManagerState>() {
        if input_had_rate_limit {
            manager.rate_limiter().apply_saved_config(
                &view.id,
                previous_rate_limit.as_ref(),
                view.rate_limit.as_ref(),
            );
        } else {
            manager
                .rate_limiter()
                .sync_channel_config(&view.id, view.rate_limit.as_ref());
        }
        if let Ok(Some(record)) = get_custom_channel_record(db.inner(), &channel_id) {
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
            if let Err(error) =
                super::channel_usage::cache::prune_channel_keys(manager.paths(), &channel_id, &valid_keys)
            {
                log::warn!("failed to prune custom channel quota keys after update: {error}");
            }
        }
    }
    let _ = app.emit("config-changed", "window");
    let _ = app.emit("config-changed", "custom-channels");
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_delete_custom_channel<R: crate::host::Runtime>(
    app: AppHandle<R>,
    db: State<'_, SqliteDbState>,
    id: String,
) -> Result<DeleteCustomChannelResult, String> {
    let result = delete_custom_channel(db.inner(), &id)?;
    if let Some(manager) = app.try_state::<PluginManagerState>() {
        manager.rate_limiter().sync_channel_config(&result.id, None);
        let _ = manager.rate_limiter().reset_channel(&result.id, None);
        if let Err(error) =
            super::channel_usage::cache::clear_channel(manager.paths(), &result.id)
        {
            log::warn!("failed to clear custom channel quota cache: {error}");
        }
    }
    let _ = app.emit("config-changed", "window");
    let _ = app.emit("config-changed", "custom-channels");
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_fetch_custom_channel_models(
    db: State<'_, SqliteDbState>,
    input: FetchCustomChannelModelsInput,
) -> Result<FetchModelsResponse, String> {
    fetch_custom_channel_models(db.inner(), input).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_sync_custom_channel_models<R: crate::host::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManagerState>,
    input: SyncCustomChannelModelsInput,
) -> Result<CustomChannelSyncModelsResult, String> {
    let http_client = manager.http_client().await?;
    let result = sync_custom_channel_models(manager.db(), &http_client, input).await?;
    if result.channel.is_some() {
        let _ = app.emit("config-changed", "custom-channels");
    }
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_test_custom_channel_model(
    db: State<'_, SqliteDbState>,
    manager: State<'_, PluginManagerState>,
    input: TestCustomChannelModelInput,
) -> Result<CustomChannelModelTestResult, String> {
    test_custom_channel_model(db.inner(), Some(manager.paths()), input).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_detect_custom_channel_endpoints(
    db: State<'_, SqliteDbState>,
    input: DetectCustomChannelEndpointsInput,
) -> Result<DetectCustomChannelEndpointsResult, String> {
    detect_custom_channel_endpoints(db.inner(), input).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::model_router::{
        upsert_model_route, ModelRouteTargetInput, PluginModelRouteUpsertInput,
    };

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    fn update_only(id: &str) -> CustomChannelUpdateInput {
        CustomChannelUpdateInput {
            id: id.to_string(),
            name: None,
            protocol: None,
            base_url: None,
            api_key: None,
            api_keys: None,
            disabled_api_keys: None,
            key_strategy: None,
            header_overrides: None,
            body_overrides: None,
            transform_options: None,
            endpoints: None,
            model_protocols: None,
            tags: None,
            models: None,
            auto_sync_models: None,
            auto_sync_model_pattern: None,
            enabled: None,
            remark: None,
            usage_query: None,
            proxy: None,
            rate_limit: None,
        }
    }

    fn create_input(name: &str, protocol: &str, base_url: &str) -> CustomChannelCreateInput {
        CustomChannelCreateInput {
            name: name.to_string(),
            protocol: protocol.to_string(),
            base_url: base_url.to_string(),
            api_key: "sk-test-1234567890".to_string(),
            key_strategy: None,
            header_overrides: None,
            body_overrides: None,
            transform_options: None,
            endpoints: None,
            model_protocols: None,
            tags: None,
            models: vec![],
            auto_sync_models: None,
            auto_sync_model_pattern: None,
            enabled: None,
            remark: None,
            usage_query: None,
            proxy: None,
            rate_limit: None,
        }
    }

    fn insert_target(db: &SqliteDbState, model_id: &str, channel_id: &str) {
        upsert_model_route(
            db,
            PluginModelRouteUpsertInput {
                model_id: model_id.to_string(),
                targets: Some(vec![ModelRouteTargetInput {
                    provider_id: channel_id.to_string(),
                    target_model: "model-a".to_string(),
                    ..ModelRouteTargetInput::default()
                }]),
                ..PluginModelRouteUpsertInput::default()
            },
        )
        .expect("install model route");
    }

    #[test]
    fn crud_roundtrip_masks_the_api_key_and_reports_references() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                models: vec![
                    CustomChannelModel {
                        id: " model-a ".to_string(),
                        name: " Model A ".to_string(),
                        api_id: "model-a".to_string(),
                    },
                    CustomChannelModel {
                        id: "model-b".to_string(),
                        name: String::new(),
                        api_id: "vendor-b".to_string(),
                    },
                    CustomChannelModel {
                        id: "model-a".to_string(),
                        name: "duplicate".to_string(),
                        api_id: String::new(),
                    },
                ],
                remark: Some("  first channel  ".to_string()),
                ..create_input("Channel A", "OpenAI-Chat", "https://api.example.com/")
            },
        )
        .expect("create channel");

        assert!(view.id.starts_with(CUSTOM_CHANNEL_ID_PREFIX));
        assert_eq!(view.protocol, PROTOCOL_OPENAI_CHAT);
        assert_eq!(view.base_url, "https://api.example.com");
        assert!(view.has_api_key);
        assert_eq!(view.api_key_preview, "sk-t...7890");
        assert_eq!(view.remark, "first channel");
        assert_eq!(view.models.len(), 2, "duplicate ids are dropped");
        assert_eq!(view.models[0].id, "model-a");
        assert_eq!(view.models[0].api_id, "", "apiId == id normalizes to empty");
        assert_eq!(view.models[1].api_id, "vendor-b");
        assert!(!view.created_at.is_empty() && !view.updated_at.is_empty());

        let listed = list_custom_channel_views(&db).expect("list channels");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, view.id);
        assert_eq!(listed[0].referenced_route_count, 0);

        insert_target(&db, "public-model", &view.id);
        assert_eq!(
            list_custom_channel_views(&db).expect("list channels")[0].referenced_route_count,
            1
        );

        let updated = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                name: Some("Channel B".to_string()),
                enabled: Some(false),
                ..update_only(&view.id)
            },
        )
        .expect("update channel");
        assert_eq!(updated.name, "Channel B");
        assert!(!updated.enabled);
        assert_eq!(updated.api_key_preview, view.api_key_preview);

        let deleted = delete_custom_channel(&db, &view.id).expect("delete channel");
        assert_eq!(deleted.referenced_route_count, 1);
        assert!(get_custom_channel_record(&db, &view.id).unwrap().is_none());
        assert!(list_custom_channel_views(&db).unwrap().is_empty());
    }

    #[test]
    fn custom_channel_tags_are_normalized_persisted_and_updated() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                tags: Some(vec![
                    " vip ".to_string(),
                    String::new(),
                    "fast".to_string(),
                    "vip".to_string(),
                ]),
                ..create_input("Tagged", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap();
        assert_eq!(view.tags, vec!["vip", "fast"]);
        let record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(record.tags, vec!["vip", "fast"]);
        let value = serde_json::to_value(&view).unwrap();
        assert_eq!(value["tags"], serde_json::json!(["vip", "fast"]));
        assert_eq!(
            list_custom_channel_views(&db).unwrap()[0].tags,
            vec!["vip", "fast"]
        );

        // Omitted tags keep the stored list; an empty list clears it.
        let updated = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                name: Some("Renamed".to_string()),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert_eq!(updated.tags, vec!["vip", "fast"]);
        let cleared = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                tags: Some(Vec::new()),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert!(cleared.tags.is_empty());
        let replaced = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                tags: Some(vec![" team ".to_string(), "team".to_string()]),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert_eq!(replaced.tags, vec!["team"]);

        // Invalid tags are rejected without modifying the stored record.
        let error = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                tags: Some(vec!["x".repeat(41)]),
                ..update_only(&view.id)
            },
        )
        .unwrap_err();
        assert!(error.contains("maximum"), "{error}");
        assert_eq!(
            get_custom_channel_record(&db, &view.id)
                .unwrap()
                .unwrap()
                .tags,
            vec!["team"]
        );
        let over_limit: Vec<String> = (0..33).map(|index| format!("tag-{index}")).collect();
        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                tags: Some(over_limit),
                ..create_input("TooMany", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("Too many"), "{error}");
        assert_eq!(list_custom_channel_views(&db).unwrap().len(), 1);

        // Legacy records without tags default to an empty list.
        let legacy: CustomChannelRecord = serde_json::from_value(serde_json::json!({
            "id": "custom-legacy",
            "name": "Legacy",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-old",
        }))
        .unwrap();
        assert!(legacy.tags.is_empty());
    }

    #[test]
    fn custom_channel_rate_limit_persists_updates_clears_and_reaches_endpoints() {
        use crate::plugins::channel_rate_limit::{RateLimitScope, RateLimitWindowMode};
        let db = test_db();
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            window_mode: RateLimitWindowMode::Sliding,
            rpm: Some(10),
            rph: Some(100),
            rpd: None,
            tpm: None,
            max_concurrent: Some(2),
            queue_size: Some(1),
            queue_timeout_ms: Some(500),
            model_rules: Vec::new(),
        };
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                rate_limit: Some(config.clone()),
                ..create_input("Limited", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap();
        assert_eq!(view.rate_limit, Some(config.clone()));
        let record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(record.rate_limit, Some(config.clone()));
        let value = serde_json::to_value(&view).unwrap();
        assert_eq!(value["rateLimit"]["scope"], "per_credential");
        assert_eq!(value["rateLimit"]["windowMode"], "sliding");
        assert_eq!(value["rateLimit"]["maxConcurrent"], 2);
        assert_eq!(value["rateLimit"]["queueSize"], 1);
        assert_eq!(value["rateLimit"]["queueTimeoutMs"], 500);

        // Omitted keeps the stored config.
        let updated = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                name: Some("Renamed".to_string()),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert_eq!(updated.rate_limit, Some(config.clone()));

        // Passing an all-zero configuration clears it.
        let cleared = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                rate_limit: Some(ChannelRateLimitConfig {
                    rpm: Some(0),
                    ..ChannelRateLimitConfig::default()
                }),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert_eq!(cleared.rate_limit, None);
        assert_eq!(
            get_custom_channel_record(&db, &view.id)
                .unwrap()
                .unwrap()
                .rate_limit,
            None
        );

        // Dedicated writer normalizes, rejects invalid input and preserves the
        // stored value on failure.
        let saved = set_custom_channel_rate_limit(&db, &view.id, Some(config.clone())).unwrap();
        assert_eq!(saved, Some(config.clone()));
        assert_eq!(
            get_custom_channel_record(&db, &view.id)
                .unwrap()
                .unwrap()
                .rate_limit,
            Some(config.clone())
        );
        let error = set_custom_channel_rate_limit(
            &db,
            &view.id,
            Some(ChannelRateLimitConfig {
                queue_size: Some(2),
                ..ChannelRateLimitConfig::default()
            }),
        )
        .unwrap_err();
        assert!(error.contains("maxConcurrent"), "{error}");
        assert_eq!(
            get_custom_channel_record(&db, &view.id)
                .unwrap()
                .unwrap()
                .rate_limit,
            Some(config.clone())
        );
        assert!(set_custom_channel_rate_limit(&db, "custom-missing", Some(config.clone())).is_err());
        assert!(set_custom_channel_rate_limit(&db, "  ", Some(config.clone())).is_err());

        // Endpoint resolution carries the config to the gateway.
        let endpoint = resolve_custom_channel_endpoint(&db, &view.id, "model-a", None).unwrap();
        assert_eq!(endpoint.rate_limit, Some(config.clone()));
        let request_endpoint = resolve_custom_channel_endpoint_for_request(
            &db,
            &view.id,
            "model-a",
            GatewayRequestType::Chat,
            None,
        )
        .unwrap();
        assert_eq!(request_endpoint.rate_limit, Some(config.clone()));

        assert_eq!(
            set_custom_channel_rate_limit(&db, &view.id, None).unwrap(),
            None
        );
        assert_eq!(
            get_custom_channel_record(&db, &view.id)
                .unwrap()
                .unwrap()
                .rate_limit,
            None
        );

        // Create rejects invalid rate limit configs.
        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                rate_limit: Some(ChannelRateLimitConfig {
                    queue_timeout_ms: Some(100),
                    ..ChannelRateLimitConfig::default()
                }),
                ..create_input("Invalid", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("maxConcurrent"), "{error}");

        // Legacy records default to no rate limit.
        let legacy: CustomChannelRecord = serde_json::from_value(serde_json::json!({
            "id": "custom-legacy-rate",
            "name": "Legacy",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-old",
        }))
        .unwrap();
        assert_eq!(legacy.rate_limit, None);
    }

    #[test]
    fn bulk_manage_custom_channel_tags_skips_missing_and_updates_existing() {
        let db = test_db();
        let first = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                tags: Some(vec!["vip".to_string(), "cn".to_string()]),
                ..create_input("First", "openai-chat", "https://api.first.example")
            },
        )
        .unwrap();
        let second = create_custom_channel(
            &db,
            create_input("Second", "anthropic", "https://api.second.example"),
        )
        .unwrap();

        let views = bulk_manage_custom_channel_tags(
            &db,
            &[
                first.id.clone(),
                "custom-missing".to_string(),
                "  ".to_string(),
                second.id.clone(),
                first.id.clone(),
            ],
            &[" vip ".to_string(), "fast".to_string(), "fast".to_string()],
            &["cn".to_string()],
        )
        .unwrap();
        assert_eq!(views.len(), 2);
        let first_view = views.iter().find(|view| view.id == first.id).unwrap();
        assert_eq!(first_view.tags, vec!["vip", "fast"]);
        let second_view = views.iter().find(|view| view.id == second.id).unwrap();
        assert_eq!(second_view.tags, vec!["vip", "fast"]);
        assert_eq!(
            get_custom_channel_record(&db, &first.id)
                .unwrap()
                .unwrap()
                .tags,
            vec!["vip", "fast"]
        );
        assert_eq!(
            get_custom_channel_record(&db, &second.id)
                .unwrap()
                .unwrap()
                .tags,
            vec!["vip", "fast"]
        );

        // Removing every tag clears the stored list.
        let views = bulk_manage_custom_channel_tags(
            &db,
            &[first.id.clone()],
            &[],
            &["vip".to_string(), "fast".to_string()],
        )
        .unwrap();
        assert_eq!(views.len(), 1);
        assert!(views[0].tags.is_empty());
        assert!(get_custom_channel_record(&db, &first.id)
            .unwrap()
            .unwrap()
            .tags
            .is_empty());

        // Filling one channel to the limit then overflowing both fails before
        // any write happens.
        let many: Vec<String> = (0..32).map(|index| format!("m{index}")).collect();
        let views = bulk_manage_custom_channel_tags(
            &db,
            &[second.id.clone()],
            &many,
            &["vip".to_string(), "fast".to_string()],
        )
        .unwrap();
        assert_eq!(views[0].tags.len(), 32);
        let error = bulk_manage_custom_channel_tags(
            &db,
            &[first.id.clone(), second.id.clone()],
            &["overflow".to_string()],
            &[],
        )
        .unwrap_err();
        assert!(error.contains("Too many"), "{error}");
        assert!(get_custom_channel_record(&db, &first.id)
            .unwrap()
            .unwrap()
            .tags
            .is_empty());
        assert_eq!(
            get_custom_channel_record(&db, &second.id)
                .unwrap()
                .unwrap()
                .tags
                .len(),
            32
        );
    }

    #[test]
    fn create_rejects_bad_protocol_url_and_empty_key() {
        let db = test_db();
        let mut input = create_input("Channel", "openai-chat", "https://api.example.com");
        input.protocol = "grpc".to_string();
        assert!(create_custom_channel(&db, input)
            .unwrap_err()
            .contains("protocol"));

        let input = create_input("Channel", "openai-chat", "ftp://api.example.com");
        assert!(create_custom_channel(&db, input)
            .unwrap_err()
            .contains("http"));

        let input = create_input("Channel", "openai-chat", "not a url");
        assert!(create_custom_channel(&db, input)
            .unwrap_err()
            .contains("url"));

        let input = create_input("  ", "openai-chat", "https://api.example.com");
        assert!(create_custom_channel(&db, input)
            .unwrap_err()
            .contains("name"));

        let mut input = create_input("Channel", "openai-chat", "https://api.example.com");
        input.api_key = "   ".to_string();
        assert!(create_custom_channel(&db, input)
            .unwrap_err()
            .contains("API key"));

        let mut input = create_input("Channel", "openai-chat", "https://api.example.com");
        input.models = vec![CustomChannelModel {
            id: "  ".to_string(),
            name: String::new(),
            api_id: String::new(),
        }];
        assert!(create_custom_channel(&db, input)
            .unwrap_err()
            .contains("empty id"));
    }

    #[test]
    fn create_rejects_a_local_gateway_plugin_loop() {
        let db = test_db();
        let settings = crate::coding::proxy_gateway::types::ProxyGatewaySettings {
            listen_host: "127.0.0.1".to_string(),
            listen_port: 38123,
            ..crate::coding::proxy_gateway::types::ProxyGatewaySettings::default()
        };
        crate::coding::proxy_gateway::settings::save_settings_to_sqlite_state(&db, settings)
            .expect("save gateway settings");

        let err = create_custom_channel(
            &db,
            create_input(
                "Loop",
                "openai-chat",
                "http://127.0.0.1:38123/plugin/custom-loop/v1",
            ),
        )
        .unwrap_err();
        assert!(err.contains("/plugin/"), "{err}");

        // A plain gateway URL (not the plugin route) is not this validation's
        // concern; the runtime self-loop guard handles it separately.
        create_custom_channel(
            &db,
            create_input("Other path", "openai-chat", "http://127.0.0.1:38123/v1"),
        )
        .expect("non-plugin local URLs stay saveable");
    }

    #[test]
    fn update_preserves_the_stored_api_key_when_omitted_or_blank() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            create_input("Channel", "openai-chat", "https://api.example.com"),
        )
        .unwrap();

        update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                name: Some("Renamed".to_string()),
                api_key: Some("   ".to_string()),
                ..update_only(&view.id)
            },
        )
        .expect("blank key keeps the stored key");

        let record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(record.api_key, "sk-test-1234567890");
        assert_eq!(record.name, "Renamed");
    }

    #[test]
    fn update_preserves_usage_query_and_views_sanitize_its_secrets() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                usage_query: Some(CustomChannelUsageQueryConfig {
                    enabled: true,
                    mode: "builtin".to_string(),
                    template_id: "deepseek".to_string(),
                    api_key: Some("sk-override-1234567890".to_string()),
                    access_token: Some("token-account-1234567890".to_string()),
                    ..Default::default()
                }),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .expect("create with usage query");
        let usage_query_view = view.usage_query.as_ref().expect("sanitized usage query");
        assert!(usage_query_view.has_override_api_key);
        assert!(usage_query_view.has_access_token);
        let serialized = serde_json::to_string(&view).unwrap();
        assert!(!serialized.contains("sk-override-1234567890"));
        assert!(!serialized.contains("token-account-1234567890"));

        update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                name: Some("Renamed".to_string()),
                ..update_only(&view.id)
            },
        )
        .expect("update without usage_query keeps it");
        let record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(
            record
                .usage_query
                .as_ref()
                .and_then(|config| config.api_key.as_deref()),
            Some("sk-override-1234567890")
        );

        let cleared = set_custom_channel_usage_query(&db, &view.id, None).expect("clear usage");
        assert!(cleared.usage_query.is_none());
        assert!(get_custom_channel_record(&db, &view.id)
            .unwrap()
            .unwrap()
            .usage_query
            .is_none());
    }

    #[test]
    fn multi_api_key_lists_parse_deduplicate_and_trim() {
        assert_eq!(
            parse_api_keys(" sk-a , sk-b，sk-c\nsk-d\r\nsk-e ,, sk-a "),
            vec!["sk-a", "sk-b", "sk-c", "sk-d", "sk-e"]
        );
        assert!(parse_api_keys(" , \n ").is_empty());
        assert_eq!(parse_api_keys("only"), vec!["only"]);
    }

    #[test]
    fn create_persists_every_key_and_the_scheduling_strategy() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                api_key: "sk-first-0001, sk-second-0002\nsk-third-0003".to_string(),
                key_strategy: Some(" Priority ".to_string()),
                ..create_input("Multi", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap();

        assert!(view.has_api_key);
        assert_eq!(view.key_count, 3);
        assert_eq!(view.api_key_preview, "sk-f...0001");
        assert_eq!(
            view.api_key_previews,
            vec!["sk-f...0001", "sk-s...0002", "sk-t...0003"]
        );
        assert_eq!(view.key_strategy, "priority");

        let record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(record.api_key, "sk-first-0001");
        assert_eq!(record.api_keys.len(), 3);
        assert_eq!(
            record.effective_api_keys(),
            vec!["sk-first-0001", "sk-second-0002", "sk-third-0003"]
        );

        let mut invalid = create_input("Bad", "openai-chat", "https://api.example.com");
        invalid.key_strategy = Some("sometimes".to_string());
        assert!(create_custom_channel(&db, invalid)
            .unwrap_err()
            .contains("scheduling strategy"));
    }

    #[test]
    fn legacy_records_without_api_keys_still_resolve_and_expose_their_keys() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            create_input("Legacy", "openai-chat", "https://api.example.com"),
        )
        .unwrap();
        let mut record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        // A row written before multi-key support only has `api_key`, possibly
        // with a comma-separated list.
        record.api_keys = vec![];
        record.api_key = "legacy-key-alpha, legacy-key-beta".to_string();
        record.key_strategy = String::new();
        write_custom_channel(&db, &record).unwrap();

        let listed = list_custom_channel_views(&db).unwrap();
        assert_eq!(listed[0].key_count, 2);
        assert_eq!(listed[0].key_strategy, "round_robin");
        assert_eq!(
            listed[0].api_key_previews,
            vec!["lega...lpha", "lega...beta"]
        );

        let endpoint =
            resolve_custom_channel_endpoint(&db, &view.id, "anything", None).expect("resolve");
        assert_eq!(endpoint.api_key, "legacy-key-alpha");
        assert_eq!(
            endpoint.api_keys,
            vec![
                "legacy-key-alpha".to_string(),
                "legacy-key-beta".to_string()
            ]
        );
        assert_eq!(endpoint.key_strategy, "round_robin");
    }

    #[test]
    fn update_blank_keys_keep_the_list_and_strategy_updates_validate() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                api_key: "sk-first-0001,sk-second-0002".to_string(),
                ..create_input("Multi", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap();

        let updated = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                api_key: Some("   ".to_string()),
                key_strategy: Some("FIXED".to_string()),
                ..update_only(&view.id)
            },
        )
        .expect("blank key keeps the stored list");
        assert_eq!(updated.key_count, 2);
        assert_eq!(updated.key_strategy, "fixed");
        assert_eq!(updated.api_key_preview, "sk-f...0001");

        let record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(record.api_key, "sk-first-0001");
        assert_eq!(record.key_strategy, "fixed");

        let invalid = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                key_strategy: Some("round_robin_on_failure".to_string()),
                ..update_only(&view.id)
            },
        )
        .unwrap_err();
        assert!(invalid.contains("scheduling strategy"), "{invalid}");

        // Replacing keys rewrites both the list and the legacy first-key field.
        let replaced = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                api_key: Some("sk-new-0003，sk-new-0004".to_string()),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert_eq!(replaced.key_count, 2);
        assert_eq!(
            replaced.api_key_previews,
            vec!["sk-n...0003", "sk-n...0004"]
        );
    }

    #[test]
    fn custom_channel_key_selection_rotates_within_one_channel() {
        let keys = vec!["slot-a".to_string(), "slot-b".to_string()];
        let scope = "custom-key-router-test";
        let first = select_custom_channel_key(scope, "round_robin", None, &keys).unwrap();
        let second = select_custom_channel_key(scope, "round_robin", None, &keys).unwrap();
        let third = select_custom_channel_key(scope, "round_robin", None, &keys).unwrap();
        assert_ne!(first, second);
        assert_eq!(first, third);
        assert!(select_custom_channel_key(scope, "round_robin", None, &[]).is_none());
    }

    #[test]
    fn api_key_preview_never_reveals_short_or_full_keys() {
        assert_eq!(api_key_preview(""), "••••");
        assert_eq!(api_key_preview("12345678"), "••••");
        assert_eq!(api_key_preview("123456789"), "1234...6789");
        assert_eq!(api_key_preview("sk-abcdefghijklmnop"), "sk-a...mnop");
    }

    #[test]
    fn view_exposes_plaintext_keys_and_disabled_keys_never_reach_the_endpoint() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                api_key: "sk-first-0001, sk-second-0002, sk-third-0003".to_string(),
                ..create_input("Multi", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap();
        assert_eq!(
            view.api_keys,
            vec!["sk-first-0001", "sk-second-0002", "sk-third-0003"]
        );
        assert!(view.disabled_api_keys.is_empty());

        let updated = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                disabled_api_keys: Some(vec!["sk-second-0002".to_string()]),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert_eq!(updated.key_count, 3, "disabled keys stay stored");
        assert_eq!(updated.disabled_api_keys, vec!["sk-second-0002"]);
        assert_eq!(
            updated.api_key_previews,
            vec!["sk-f...0001", "sk-s...0002", "sk-t...0003"]
        );

        let record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(
            record.active_api_keys(),
            vec!["sk-first-0001", "sk-third-0003"]
        );
        let endpoint = resolve_custom_channel_endpoint(&db, &view.id, "m", None).unwrap();
        assert_eq!(
            endpoint.api_keys,
            vec!["sk-first-0001", "sk-third-0003"],
            "disabled keys must never be scheduled"
        );
        assert_eq!(endpoint.api_key, "sk-first-0001");

        let err = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                disabled_api_keys: Some(vec![
                    "sk-first-0001".to_string(),
                    "sk-second-0002".to_string(),
                    "sk-third-0003".to_string(),
                ]),
                ..update_only(&view.id)
            },
        )
        .unwrap_err();
        assert!(err.contains("At least one API key"), "{err}");

        // Replacing keys prunes disabled entries that no longer exist and
        // narrows an explicit disabled list to the final key list.
        let replaced = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                api_keys: Some(vec![
                    " sk-new-0004 ".to_string(),
                    "sk-new-0005".to_string(),
                    "sk-new-0004".to_string(),
                    "  ".to_string(),
                ]),
                disabled_api_keys: Some(vec![
                    "sk-second-0002".to_string(),
                    "sk-new-0004".to_string(),
                ]),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert_eq!(replaced.api_keys, vec!["sk-new-0004", "sk-new-0005"]);
        assert_eq!(replaced.disabled_api_keys, vec!["sk-new-0004"]);

        // Removing the last enabled key is rejected.
        let err = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                api_keys: Some(vec!["sk-new-0004".to_string()]),
                ..update_only(&view.id)
            },
        )
        .unwrap_err();
        assert!(err.contains("At least one API key"), "{err}");
    }

    #[test]
    fn active_api_keys_falls_back_when_every_stored_key_is_disabled() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            create_input("Legacy", "openai-chat", "https://api.example.com"),
        )
        .unwrap();
        let mut record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        record.disabled_api_keys = record.effective_api_keys();
        write_custom_channel(&db, &record).unwrap();

        let stored = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(stored.active_api_keys(), stored.effective_api_keys());
    }

    #[test]
    fn channel_overrides_persist_and_validate() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                header_overrides: Some(vec![CustomHeaderOverride {
                    op: " set ".to_string(),
                    name: " X-Test ".to_string(),
                    value: " yes ".to_string(),
                    ..Default::default()
                }]),
                body_overrides: Some(vec![CustomBodyOverride {
                    op: "set".to_string(),
                    path: " metadata.tier ".to_string(),
                    value: Some(serde_json::json!("gold")),
                    ..Default::default()
                }]),
                transform_options: Some(CustomTransformOptions {
                    force_array_stop: true,
                    reasoning_effort_mapping: vec![ReasoningEffortMappingRule {
                        from: " HIGH ".to_string(),
                        to: " low ".to_string(),
                    }],
                    ..Default::default()
                }),
                ..create_input("Overrides", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap();

        assert_eq!(view.header_overrides.len(), 1);
        assert_eq!(view.header_overrides[0].op, "set");
        assert_eq!(view.header_overrides[0].name, "X-Test");
        assert_eq!(view.header_overrides[0].value, "yes");
        assert_eq!(view.body_overrides[0].path, "metadata.tier");
        assert!(view.transform_options.force_array_stop);
        assert_eq!(
            view.transform_options.reasoning_effort_mapping,
            vec![ReasoningEffortMappingRule {
                // Trimmed, but the user's spelling is preserved; matching is
                // case-insensitive at runtime.
                from: "HIGH".to_string(),
                to: "low".to_string()
            }]
        );
        assert_eq!(
            effective_set_headers(&view.header_overrides),
            Some(HashMap::from([("X-Test".to_string(), "yes".to_string())]))
        );

        let err = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                body_overrides: Some(vec![CustomBodyOverride {
                    op: "explode".to_string(),
                    path: "a".to_string(),
                    ..Default::default()
                }]),
                ..update_only(&view.id)
            },
        )
        .unwrap_err();
        assert!(err.contains("Unsupported body override op"), "{err}");

        let err = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                body_overrides: Some(vec![CustomBodyOverride {
                    op: "rename".to_string(),
                    from: "a".to_string(),
                    ..Default::default()
                }]),
                ..update_only(&view.id)
            },
        )
        .unwrap_err();
        assert!(err.contains("missing a required"), "{err}");

        let err = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                transform_options: Some(CustomTransformOptions {
                    reasoning_effort_mapping: vec![
                        ReasoningEffortMappingRule {
                            from: "high".to_string(),
                            to: "low".to_string(),
                        },
                        ReasoningEffortMappingRule {
                            from: "HIGH".to_string(),
                            to: "max".to_string(),
                        },
                    ],
                    ..Default::default()
                }),
                ..update_only(&view.id)
            },
        )
        .unwrap_err();
        assert!(err.contains("Duplicate reasoning effort"), "{err}");
    }

    #[test]
    fn effective_set_headers_flattens_set_rows_case_insensitively() {
        let overrides = vec![
            CustomHeaderOverride {
                op: "set".to_string(),
                name: "X-Test".to_string(),
                value: "one".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "delete".to_string(),
                name: "X-Test".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "SET".to_string(),
                name: "x-test".to_string(),
                value: "two".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "set".to_string(),
                name: " ".to_string(),
                value: "ignored".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "set".to_string(),
                name: "X-Empty".to_string(),
                value: "  ".to_string(),
                ..Default::default()
            },
        ];
        assert_eq!(
            effective_set_headers(&overrides),
            Some(HashMap::from([("x-test".to_string(), "two".to_string())]))
        );
        assert_eq!(effective_set_headers(&[]), None);
    }

    #[test]
    fn custom_transform_options_rewrite_protocol_shapes() {
        let options = CustomTransformOptions {
            force_array_instructions: true,
            force_array_inputs: true,
            force_array_stop: true,
            replace_developer_role_with_system: true,
            reasoning_effort_mapping: vec![ReasoningEffortMappingRule {
                from: "HIGH".to_string(),
                to: "low".to_string(),
            }],
        };

        let mut chat = serde_json::json!({
            "messages": [
                {"role": "developer", "content": "be terse"},
                {"role": "user", "content": [{"type": "text", "text": "hi"}]}
            ],
            "stop": "END",
            "reasoning_effort": "high"
        });
        apply_custom_transform_options(&options, AiProtocol::OpenAiChat, &mut chat);
        assert_eq!(chat["messages"][0]["role"], "system");
        assert_eq!(
            chat["messages"][0]["content"],
            serde_json::json!([{ "type": "text", "text": "be terse" }])
        );
        assert_eq!(
            chat["messages"][1]["content"],
            serde_json::json!([{ "type": "text", "text": "hi" }]),
            "array content is left untouched"
        );
        assert_eq!(chat["stop"], serde_json::json!(["END"]));
        assert_eq!(chat["reasoning_effort"], "low");

        let mut responses = serde_json::json!({
            "instructions": "be nice",
            "input": "hello",
            "reasoning": {"effort": "high"}
        });
        apply_custom_transform_options(&options, AiProtocol::OpenAiResponses, &mut responses);
        assert_eq!(
            responses["instructions"], "be nice",
            "OpenAI Responses requires instructions to stay a string; coercing it \
             to an array makes the upstream reject the request"
        );
        assert_eq!(
            responses["input"],
            serde_json::json!([
                {
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "hello" }]
                }
            ])
        );
        assert_eq!(responses["reasoning"]["effort"], "low");

        let mut anthropic = serde_json::json!({
            "system": "sys",
            "stop_sequences": "STOP",
            "output_config": {"effort": "high"},
            "messages": [{"role": "developer", "content": "be terse"}]
        });
        apply_custom_transform_options(&options, AiProtocol::AnthropicMessages, &mut anthropic);
        assert_eq!(
            anthropic["system"],
            serde_json::json!([{ "type": "text", "text": "sys" }])
        );
        assert_eq!(anthropic["stop_sequences"], serde_json::json!(["STOP"]));
        assert_eq!(anthropic["output_config"]["effort"], "low");
        assert_eq!(anthropic["messages"][0]["role"], "system");

        let mut gemini = serde_json::json!({
            "generationConfig": {
                "thinkingConfig": {"thinkingLevel": "high"},
                "stopSequences": "STOP"
            },
            "systemInstruction": {"parts": [{"text": "sys"}]}
        });
        apply_custom_transform_options(&options, AiProtocol::GeminiNative, &mut gemini);
        assert_eq!(
            gemini["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "low"
        );
        assert_eq!(
            gemini["generationConfig"]["stopSequences"],
            serde_json::json!(["STOP"]),
            "forceArrayStop must also wrap Gemini generationConfig.stopSequences"
        );
        assert_eq!(
            gemini["systemInstruction"],
            serde_json::json!({"parts": [{"text": "sys"}]}),
            "Gemini native fields are not array-coerced"
        );

        let original = serde_json::json!({
            "instructions": "x",
            "stop": "y",
            "messages": [{"role": "developer", "content": "z"}]
        });
        let mut untouched = original.clone();
        apply_custom_transform_options(
            &CustomTransformOptions::default(),
            AiProtocol::OpenAiChat,
            &mut untouched,
        );
        assert_eq!(untouched, original, "default options are a no-op");
    }

    #[test]
    fn custom_body_overrides_support_every_operation() {
        let overrides = vec![
            CustomBodyOverride {
                op: "set".to_string(),
                path: "metadata.tier".to_string(),
                value: Some(serde_json::json!("gold")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "set_if_absent".to_string(),
                path: "metadata.owner".to_string(),
                value: Some(serde_json::json!("bob")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "set_if_absent".to_string(),
                path: "metadata.keep".to_string(),
                value: Some(serde_json::json!("new")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "delete".to_string(),
                path: "metadata.drop".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "rename".to_string(),
                from: "model".to_string(),
                to: "upstream.model".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "copy".to_string(),
                from: "metadata.owner".to_string(),
                to: "metadata.copy".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "array_append".to_string(),
                path: "tags".to_string(),
                value: Some(serde_json::json!("tail")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "array_prepend".to_string(),
                path: "tags".to_string(),
                value: Some(serde_json::json!("head")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "array_insert".to_string(),
                path: "tags".to_string(),
                value: Some(serde_json::json!("mid")),
                index: Some(1),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "array_remove".to_string(),
                path: "items".to_string(),
                r#match: Some(CustomBodyOverrideMatch {
                    path: "kind".to_string(),
                    eq: "drop".to_string(),
                }),
                ..Default::default()
            },
        ];
        let mut body = serde_json::json!({
            "model": "public",
            "metadata": {"owner": "alice", "keep": "old", "drop": true},
            "tags": ["a"],
            "items": [
                {"kind": "keep", "id": 1},
                {"kind": "drop", "id": 2},
                {"kind": "keep", "id": 3}
            ]
        });
        apply_custom_body_overrides(&overrides, &mut body);

        assert_eq!(body["metadata"]["tier"], "gold");
        assert_eq!(
            body["metadata"]["owner"], "alice",
            "set_if_absent must not overwrite an existing value"
        );
        assert_eq!(body["metadata"]["keep"], "old");
        assert!(body["metadata"].get("drop").is_none());
        assert_eq!(body["upstream"]["model"], "public");
        assert!(body.get("model").is_none());
        assert_eq!(body["metadata"]["copy"], "alice");
        assert_eq!(
            body["tags"],
            serde_json::json!(["head", "mid", "a", "tail"])
        );
        assert_eq!(
            body["items"],
            serde_json::json!([
                {"kind": "keep", "id": 1},
                {"kind": "keep", "id": 3}
            ])
        );
    }

    #[test]
    fn custom_body_overrides_skip_inapplicable_rows() {
        let overrides = vec![
            // Parent is a string: cannot descend, the op is skipped.
            CustomBodyOverride {
                op: "set".to_string(),
                path: "name.first".to_string(),
                value: Some(serde_json::json!("x")),
                ..Default::default()
            },
            // Missing rename source.
            CustomBodyOverride {
                op: "rename".to_string(),
                from: "missing".to_string(),
                to: "other".to_string(),
                ..Default::default()
            },
            // Target is not an array.
            CustomBodyOverride {
                op: "array_append".to_string(),
                path: "name".to_string(),
                value: Some(serde_json::json!("x")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "unknown".to_string(),
                path: "name".to_string(),
                ..Default::default()
            },
        ];
        let original = serde_json::json!({"name": "value"});
        let mut body = original.clone();
        apply_custom_body_overrides(&overrides, &mut body);
        assert_eq!(body, original);
    }

    #[test]
    fn custom_body_overrides_support_array_index_paths() {
        let overrides = vec![
            CustomBodyOverride {
                op: "set".to_string(),
                path: "messages.0.content".to_string(),
                value: Some(serde_json::json!("first")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "set".to_string(),
                path: "messages[1].content".to_string(),
                value: Some(serde_json::json!("second")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "set".to_string(),
                path: "messages[-2].role".to_string(),
                value: Some(serde_json::json!("system")),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "set_if_absent".to_string(),
                path: "messages[0].cache".to_string(),
                value: Some(serde_json::json!(true)),
                ..Default::default()
            },
        ];
        let mut body = serde_json::json!({
            "messages": [
                {"role": "user", "content": "a"},
                {"role": "user", "content": "b"},
                {"role": "assistant", "content": "c"}
            ]
        });
        apply_custom_body_overrides(&overrides, &mut body);
        assert_eq!(body["messages"][0]["content"], "first");
        assert_eq!(body["messages"][0]["cache"], true);
        assert_eq!(
            body["messages"][1]["role"], "system",
            "messages[-2] counts from the end"
        );
        assert_eq!(body["messages"][1]["content"], "second");
        assert_eq!(body["messages"][2]["content"], "c");
    }

    #[test]
    fn custom_body_overrides_support_wildcard_paths() {
        let overrides = vec![
            CustomBodyOverride {
                op: "set".to_string(),
                path: "tools[*].strict".to_string(),
                value: Some(serde_json::json!(true)),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "delete".to_string(),
                path: "messages[*].cache_control".to_string(),
                ..Default::default()
            },
        ];
        let mut body = serde_json::json!({
            "tools": [{"name": "a", "strict": false}, {"name": "b"}],
            "messages": [
                {"role": "user", "cache_control": {"type": "ephemeral"}},
                {"role": "user"}
            ]
        });
        apply_custom_body_overrides(&overrides, &mut body);
        assert_eq!(body["tools"][0]["strict"], true);
        assert_eq!(
            body["tools"][1]["strict"], true,
            "the wildcard creates a missing member on every element"
        );
        assert!(
            body["messages"][0].get("cache_control").is_none(),
            "wildcard delete removes the member from every element"
        );
        assert!(body["messages"][1].get("cache_control").is_none());
    }

    #[test]
    fn custom_body_overrides_delete_never_creates_parents() {
        let overrides = vec![
            CustomBodyOverride {
                op: "delete".to_string(),
                path: "metadata.drop".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "delete".to_string(),
                path: "existing.missing.deep".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "delete".to_string(),
                path: "missing[0].x".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "delete".to_string(),
                path: "missing[-1].x".to_string(),
                ..Default::default()
            },
        ];
        let original = serde_json::json!({"existing": {"kept": true}});
        let mut body = original.clone();
        apply_custom_body_overrides(&overrides, &mut body);
        assert_eq!(
            body, original,
            "delete must never create empty parent objects or arrays"
        );
    }

    #[test]
    fn custom_body_overrides_array_insert_supports_negative_index() {
        let overrides = vec![
            CustomBodyOverride {
                op: "array_insert".to_string(),
                path: "tags".to_string(),
                value: Some(serde_json::json!("before-last")),
                index: Some(-1),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "array_insert".to_string(),
                path: "tags".to_string(),
                value: Some(serde_json::json!("clamped-start")),
                index: Some(-10),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "array_insert".to_string(),
                path: "tags".to_string(),
                value: Some(serde_json::json!("clamped-end")),
                index: Some(99),
                ..Default::default()
            },
        ];
        let mut body = serde_json::json!({"tags": ["a", "b", "c"]});
        apply_custom_body_overrides(&overrides, &mut body);
        assert_eq!(
            body["tags"],
            serde_json::json!(["clamped-start", "a", "b", "before-last", "c", "clamped-end"]),
            "negative indices count from the end and clamp to 0..=len"
        );
    }

    #[test]
    fn custom_body_overrides_never_rewrite_the_stream_field() {
        let overrides = vec![
            CustomBodyOverride {
                op: "set".to_string(),
                path: "stream".to_string(),
                value: Some(serde_json::json!(false)),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "set_if_absent".to_string(),
                path: "stream".to_string(),
                value: Some(serde_json::json!(false)),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "delete".to_string(),
                path: "stream".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "rename".to_string(),
                from: "stream".to_string(),
                to: "stream_copy".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "rename".to_string(),
                from: "keep".to_string(),
                to: "stream".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "copy".to_string(),
                from: "keep".to_string(),
                to: "stream".to_string(),
                ..Default::default()
            },
            CustomBodyOverride {
                op: "array_append".to_string(),
                path: "stream".to_string(),
                value: Some(serde_json::json!("x")),
                ..Default::default()
            },
        ];
        let mut body = serde_json::json!({"stream": true, "keep": "value"});
        apply_custom_body_overrides(&overrides, &mut body);
        assert_eq!(
            body,
            serde_json::json!({"stream": true, "keep": "value"}),
            "the streaming decision must never be rewritten by body overrides"
        );

        // An absent stream stays absent even for set_if_absent.
        let mut absent = serde_json::json!({"keep": "value"});
        apply_custom_body_overrides(&overrides, &mut absent);
        assert_eq!(absent, serde_json::json!({"keep": "value"}));
    }

    #[test]
    fn normalize_body_overrides_rejects_array_remove_without_a_match_value() {
        let missing_eq = vec![CustomBodyOverride {
            op: "array_remove".to_string(),
            path: "items".to_string(),
            r#match: Some(CustomBodyOverrideMatch {
                path: "kind".to_string(),
                eq: "   ".to_string(),
            }),
            ..Default::default()
        }];
        let error = normalize_body_overrides(missing_eq).unwrap_err();
        assert!(error.contains("missing a required"), "{error}");

        let missing_match = vec![CustomBodyOverride {
            op: "array_remove".to_string(),
            path: "items".to_string(),
            ..Default::default()
        }];
        let error = normalize_body_overrides(missing_match).unwrap_err();
        assert!(error.contains("missing a required"), "{error}");
    }

    #[test]
    fn apply_header_overrides_to_vec_applies_all_four_operations() {
        let overrides = vec![
            CustomHeaderOverride {
                op: "set".to_string(),
                name: "authorization".to_string(),
                value: "Bearer custom".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "copy".to_string(),
                from: "Authorization".to_string(),
                to: "X-Copied".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "rename".to_string(),
                from: "x-copied".to_string(),
                to: "X-Renamed".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "set".to_string(),
                name: "X-Delete-Me".to_string(),
                value: "yes".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "delete".to_string(),
                name: "x-delete-me".to_string(),
                ..Default::default()
            },
            CustomHeaderOverride {
                op: "set".to_string(),
                name: "X-Empty".to_string(),
                value: "  ".to_string(),
                ..Default::default()
            },
        ];
        let mut headers = vec![
            ("Authorization".to_string(), "Bearer original".to_string()),
            ("X-Keep".to_string(), "1".to_string()),
        ];
        apply_header_overrides_to_vec(&mut headers, &overrides);

        let authorization: Vec<&String> = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value)
            .collect();
        assert_eq!(
            authorization,
            vec![&"Bearer custom".to_string()],
            "set must replace every same-name (case-variant) header exactly once"
        );
        assert_eq!(
            headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("x-renamed"))
                .map(|(_, value)| value.as_str()),
            Some("Bearer custom")
        );
        assert!(
            !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("x-copied")),
            "rename removes the source"
        );
        assert!(
            !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("x-delete-me")),
            "delete removes matching headers case-insensitively"
        );
        assert!(
            !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("x-empty")),
            "blank set values are ignored"
        );
        assert_eq!(
            headers
                .iter()
                .find(|(name, _)| name == "X-Keep")
                .map(|(_, value)| value.as_str()),
            Some("1")
        );
    }

    #[test]
    fn is_custom_provider_honors_the_spec_then_the_prefix() {
        assert!(is_custom_provider(
            "custom-abc",
            Some(CUSTOM_CHANNEL_PLUGIN_SPEC)
        ));
        assert!(is_custom_provider("custom-abc", None));
        assert!(is_custom_provider("custom-abc", Some("  ")));
        assert!(is_custom_provider("custom-abc", Some("")));
        assert!(!is_custom_provider("custom-abc", Some("plugin-other")));
        assert!(!is_custom_provider("channel-a", None));
        assert!(!is_custom_provider("customx", None));
    }

    #[test]
    fn endpoint_resolution_maps_protocols_and_vendor_model_ids() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                models: vec![CustomChannelModel {
                    id: "public-model".to_string(),
                    name: "Public".to_string(),
                    api_id: "vendor-model".to_string(),
                }],
                ..create_input("Anthropic Channel", "anthropic", "https://api.example.com")
            },
        )
        .unwrap();

        let endpoint =
            resolve_custom_channel_endpoint(&db, &view.id, "public-model", None).expect("resolve");
        assert_eq!(endpoint.provider_id, view.id);
        assert_eq!(endpoint.provider_name, "Anthropic Channel");
        assert_eq!(endpoint.base_url, "https://api.example.com");
        assert_eq!(endpoint.api_key, "sk-test-1234567890");
        assert_eq!(endpoint.target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(endpoint.npm, "@ai-sdk/anthropic");
        assert_eq!(endpoint.upstream_model_id.as_deref(), Some("vendor-model"));

        let by_api_id = resolve_custom_channel_endpoint(&db, &view.id, "vendor-model", None)
            .expect("by api id");
        assert_eq!(by_api_id.upstream_model_id.as_deref(), Some("vendor-model"));

        update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                enabled: Some(false),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert!(
            resolve_custom_channel_endpoint(&db, &view.id, "public-model", None)
                .unwrap_err()
                .contains("disabled")
        );
        assert!(
            resolve_custom_channel_endpoint(&db, "custom-missing", "m", None)
                .unwrap_err()
                .contains("not found")
        );
    }

    #[test]
    fn provider_row_for_cli_uses_the_plugin_row_shape_and_preset_friendly_models() {
        let db = test_db();
        assert!(provider_row_for_cli(&db, "custom-missing")
            .unwrap_err()
            .contains("不存在"));

        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                models: vec![CustomChannelModel {
                    id: "model-a".to_string(),
                    name: String::new(),
                    api_id: "vendor-a".to_string(),
                }],
                ..create_input("Channel A", "gemini", "https://api.example.com")
            },
        )
        .unwrap();

        let row = provider_row_for_cli(&db, &view.id).expect("provider row");
        assert_eq!(row.id, view.id);
        assert_eq!(row.spec, CUSTOM_CHANNEL_PLUGIN_SPEC);
        assert_eq!(row.name, "Channel A");
        assert_eq!(row.api, "https://api.example.com");
        assert_eq!(row.npm, "@ai-sdk/google");
        assert_eq!(row.models.len(), 1);
        assert_eq!(row.models[0].name, "model-a");
        assert!(row.models[0].outputs_said);
        assert_eq!(row.models[0].outputs, vec!["text".to_string()]);

        let empty = create_custom_channel(
            &db,
            create_input("No models", "openai-chat", "https://api2.example.com"),
        )
        .unwrap();
        assert!(provider_row_for_cli(&db, &empty.id)
            .unwrap_err()
            .contains("模型"));

        update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                enabled: Some(false),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert!(provider_row_for_cli(&db, &view.id)
            .unwrap_err()
            .contains("停用"));
    }

    // ---- discovery / connectivity ------------------------------------------

    fn header_end_index(bytes: &[u8]) -> Option<usize> {
        bytes
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|index| index + 4)
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
        use std::io::Read;

        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        let mut header_end: Option<(usize, usize)> = None;
        loop {
            let read = match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => break,
            };
            request.extend_from_slice(&buffer[..read]);
            if header_end.is_none() {
                if let Some(end) = header_end_index(&request) {
                    let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            if name.trim() == "content-length" {
                                value.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    header_end = Some((end, length));
                }
            }
            if header_end.is_some_and(|(end, length)| request.len() >= end + length) {
                break;
            }
        }
        request
    }

    fn mock_json_response(status_line: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// Every value sent for `name` in the captured request head, in wire order.
    fn header_values(request: &str, name: &str) -> Vec<String> {
        let head = request.split("\r\n\r\n").next().unwrap_or(request);
        head.lines()
            .filter_map(|line| {
                let (header_name, value) = line.split_once(':')?;
                header_name
                    .trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_string())
            })
            .collect()
    }

    fn spawn_mock_json_server(
        status_line: &'static str,
        body: &'static str,
    ) -> (String, std::sync::Arc<std::sync::Mutex<String>>) {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("mock address");
        let captured = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let sink = captured.clone();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let request = read_http_request(&mut stream);
            *sink.lock().unwrap() = String::from_utf8_lossy(&request).to_string();
            let response = mock_json_response(status_line, body);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (format!("http://{addr}"), captured)
    }

    /// Serve the same JSON response to `requests` sequential connections.
    fn spawn_mock_json_server_repeated(
        status_line: &'static str,
        body: &'static str,
        requests: usize,
    ) -> String {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("mock address");
        std::thread::spawn(move || {
            for _ in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = read_http_request(&mut stream);
                let response = mock_json_response(status_line, body);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn fetch_models_uses_the_stored_record_and_key() {
        let (base_url, captured) = spawn_mock_json_server(
            "200 OK",
            r#"{"object":"list","data":[{"id":"model-a"},{"id":"model-b"}]}"#,
        );
        let db = test_db();
        let view =
            create_custom_channel(&db, create_input("Channel", "openai-chat", &base_url)).unwrap();

        let response = fetch_custom_channel_models(
            &db,
            FetchCustomChannelModelsInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: None,
                api_key: None,
            },
        )
        .await
        .expect("fetch models");
        assert_eq!(
            response
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["model-a", "model-b"]
        );

        let request = captured.lock().unwrap().clone();
        assert!(
            request.starts_with("GET /v1/models"),
            "the OpenAI-compatible version segment must be added: {request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-test-1234567890"),
            "the stored API key must be used when the request omits it: {request}"
        );
    }

    #[tokio::test]
    async fn fetch_models_uses_the_first_key_of_a_multi_key_channel() {
        let (base_url, captured) =
            spawn_mock_json_server("200 OK", r#"{"object":"list","data":[{"id":"model-a"}]}"#);
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                api_key: "sk-primary-1111, sk-secondary-2222".to_string(),
                ..create_input("Multi", "openai-chat", &base_url)
            },
        )
        .unwrap();

        fetch_custom_channel_models(
            &db,
            FetchCustomChannelModelsInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: None,
                api_key: None,
            },
        )
        .await
        .expect("fetch models");

        let request = captured.lock().unwrap().clone();
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-primary-1111"),
            "the first stored key must authorize discovery: {request}"
        );
    }

    #[tokio::test]
    async fn fetch_models_uses_active_keys_and_applies_set_headers() {
        let (base_url, captured) =
            spawn_mock_json_server("200 OK", r#"{"object":"list","data":[{"id":"model-a"}]}"#);
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                api_key: "sk-disabled-1111, sk-active-2222".to_string(),
                header_overrides: Some(vec![CustomHeaderOverride {
                    op: "set".to_string(),
                    name: "X-Discovery".to_string(),
                    value: "on".to_string(),
                    ..Default::default()
                }]),
                ..create_input("Headers", "openai-chat", &base_url)
            },
        )
        .unwrap();
        update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                disabled_api_keys: Some(vec!["sk-disabled-1111".to_string()]),
                ..update_only(&view.id)
            },
        )
        .unwrap();

        fetch_custom_channel_models(
            &db,
            FetchCustomChannelModelsInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: None,
                api_key: None,
            },
        )
        .await
        .expect("fetch models");

        let request = captured.lock().unwrap().clone();
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-active-2222"),
            "disabled keys must not authorize discovery: {request}"
        );
        assert!(
            request.to_ascii_lowercase().contains("x-discovery: on"),
            "set header overrides must apply to discovery: {request}"
        );
    }

    #[tokio::test]
    async fn connectivity_test_uses_active_key_and_applies_overrides() {
        let (base_url, captured) = spawn_mock_json_server(
            "200 OK",
            r#"{"id":"msg_test","type":"message","role":"assistant","model":"model-a","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                api_key: "sk-disabled-1111, sk-active-2222".to_string(),
                header_overrides: Some(vec![CustomHeaderOverride {
                    op: "set".to_string(),
                    name: "X-Probe".to_string(),
                    value: "yes".to_string(),
                    ..Default::default()
                }]),
                body_overrides: Some(vec![CustomBodyOverride {
                    op: "set".to_string(),
                    path: "metadata.probe".to_string(),
                    value: Some(serde_json::json!("on")),
                    ..Default::default()
                }]),
                ..create_input("Probe", "anthropic", &base_url)
            },
        )
        .unwrap();
        update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                disabled_api_keys: Some(vec!["sk-disabled-1111".to_string()]),
                ..update_only(&view.id)
            },
        )
        .unwrap();

        let result = test_custom_channel_model(
            &db,
            None,
            TestCustomChannelModelInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: None,
                api_key: None,
                model_id: "model-a".to_string(),
                api_id: None,
            },
        )
        .await
        .expect("connectivity test");
        assert!(result.success, "{:?}", result.error);

        let request = captured.lock().unwrap().clone();
        let request_lower = request.to_ascii_lowercase();
        assert!(
            request_lower.contains("x-api-key: sk-active-2222"),
            "disabled keys must not authorize probes: {request}"
        );
        assert!(
            !request_lower.contains("authorization: bearer"),
            "anthropic probes must not send bearer auth: {request}"
        );
        assert!(
            request_lower.contains("x-probe: yes"),
            "set header overrides must apply to probes: {request}"
        );
        let body = request.split("\r\n\r\n").nth(1).expect("request body");
        let sent: Value = serde_json::from_str(body).expect("request json");
        assert_eq!(sent["metadata"]["probe"], "on");
    }

    #[tokio::test]
    async fn fetch_models_applies_all_header_override_operations() {
        let (base_url, captured) =
            spawn_mock_json_server("200 OK", r#"{"object":"list","data":[{"id":"model-a"}]}"#);
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                header_overrides: Some(vec![
                    CustomHeaderOverride {
                        op: "set".to_string(),
                        name: "authorization".to_string(),
                        value: "Bearer override-key".to_string(),
                        ..Default::default()
                    },
                    CustomHeaderOverride {
                        op: "copy".to_string(),
                        from: "Authorization".to_string(),
                        to: "X-Copied".to_string(),
                        ..Default::default()
                    },
                    CustomHeaderOverride {
                        op: "rename".to_string(),
                        from: "x-copied".to_string(),
                        to: "X-Renamed".to_string(),
                        ..Default::default()
                    },
                    CustomHeaderOverride {
                        op: "set".to_string(),
                        name: "X-Delete-Me".to_string(),
                        value: "on".to_string(),
                        ..Default::default()
                    },
                    CustomHeaderOverride {
                        op: "delete".to_string(),
                        name: "x-delete-me".to_string(),
                        ..Default::default()
                    },
                ]),
                ..create_input("Headers", "openai-chat", &base_url)
            },
        )
        .unwrap();

        fetch_custom_channel_models(
            &db,
            FetchCustomChannelModelsInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: None,
                api_key: None,
            },
        )
        .await
        .expect("fetch models");

        let request = captured.lock().unwrap().clone();
        assert_eq!(
            header_values(&request, "authorization"),
            vec!["Bearer override-key".to_string()],
            "a lowercase set must replace the default Authorization, not duplicate it: {request}"
        );
        assert_eq!(
            header_values(&request, "x-renamed"),
            vec!["Bearer override-key".to_string()],
            "copy + rename must reach the wire: {request}"
        );
        assert!(header_values(&request, "x-copied").is_empty());
        assert!(header_values(&request, "x-delete-me").is_empty());
    }

    #[tokio::test]
    async fn connectivity_test_applies_all_header_override_operations() {
        let (base_url, captured) = spawn_mock_json_server(
            "200 OK",
            r#"{"id":"msg_test","type":"message","role":"assistant","model":"model-a","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                header_overrides: Some(vec![
                    CustomHeaderOverride {
                        op: "set".to_string(),
                        name: "authorization".to_string(),
                        value: "Bearer probe-key".to_string(),
                        ..Default::default()
                    },
                    CustomHeaderOverride {
                        op: "copy".to_string(),
                        from: "Authorization".to_string(),
                        to: "X-Copied".to_string(),
                        ..Default::default()
                    },
                    CustomHeaderOverride {
                        op: "rename".to_string(),
                        from: "x-copied".to_string(),
                        to: "X-Renamed".to_string(),
                        ..Default::default()
                    },
                    CustomHeaderOverride {
                        op: "set".to_string(),
                        name: "X-Delete-Me".to_string(),
                        value: "on".to_string(),
                        ..Default::default()
                    },
                    CustomHeaderOverride {
                        op: "delete".to_string(),
                        name: "x-delete-me".to_string(),
                        ..Default::default()
                    },
                ]),
                ..create_input("Probe", "anthropic", &base_url)
            },
        )
        .unwrap();

        let result = test_custom_channel_model(
            &db,
            None,
            TestCustomChannelModelInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: None,
                api_key: None,
                model_id: "model-a".to_string(),
                api_id: None,
            },
        )
        .await
        .expect("connectivity test");
        assert!(result.success, "{:?}", result.error);

        let request = captured.lock().unwrap().clone();
        assert_eq!(
            header_values(&request, "authorization"),
            vec!["Bearer probe-key".to_string()],
            "a lowercase set must replace the default Authorization, not duplicate it: {request}"
        );
        assert_eq!(
            header_values(&request, "x-renamed"),
            vec!["Bearer probe-key".to_string()],
            "copy + rename must reach the probe: {request}"
        );
        assert!(header_values(&request, "x-copied").is_empty());
        assert!(header_values(&request, "x-delete-me").is_empty());
    }

    #[tokio::test]
    async fn connectivity_test_uses_the_stored_vendor_model_id() {
        let (base_url, captured) = spawn_mock_json_server(
            "200 OK",
            r#"{"id":"msg_test","type":"message","role":"assistant","model":"vendor-model","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                models: vec![CustomChannelModel {
                    id: "public-model".to_string(),
                    name: "Public".to_string(),
                    api_id: "vendor-model".to_string(),
                }],
                ..create_input("Channel", "anthropic", &base_url)
            },
        )
        .unwrap();

        let result = test_custom_channel_model(
            &db,
            None,
            TestCustomChannelModelInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: None,
                api_key: None,
                model_id: "public-model".to_string(),
                api_id: None,
            },
        )
        .await
        .expect("connectivity test");
        assert!(result.success, "{:?}", result.error);
        assert_eq!(result.model_id, "public-model");

        let request = captured.lock().unwrap().clone();
        assert!(
            request.starts_with("POST /v1/messages"),
            "anthropic connectivity path expected: {request}"
        );
        assert!(request
            .to_ascii_lowercase()
            .contains("x-api-key: sk-test-1234567890"));
        assert!(!request
            .to_ascii_lowercase()
            .contains("authorization: bearer"));
        let body = request.split("\r\n\r\n").nth(1).expect("request body");
        let sent: Value = serde_json::from_str(body).expect("request json");
        assert_eq!(sent["model"], "vendor-model");
    }

    // ---- auto-sync models --------------------------------------------------

    #[test]
    fn legacy_records_without_auto_sync_fields_default_them() {
        let legacy = serde_json::json!({
            "id": "custom-legacy",
            "name": "Legacy",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-legacy-1234567890",
            "models": [{"id": "model-a", "name": "Model A", "apiId": ""}],
            "enabled": true,
            "remark": "",
            "createdAt": "",
            "updatedAt": ""
        });
        let record: CustomChannelRecord =
            serde_json::from_value(legacy).expect("legacy record decodes");
        assert!(!record.auto_sync_models);
        assert_eq!(record.auto_sync_model_pattern, "");
        assert_eq!(record.last_auto_sync_at, None);
        assert_eq!(record.models.len(), 1);
    }

    #[test]
    fn model_filter_patterns_validate_and_trim() {
        assert_eq!(validate_model_filter_pattern("  ").unwrap(), "");
        assert_eq!(
            validate_model_filter_pattern(" (?i)^gpt-4 ").unwrap(),
            "(?i)^gpt-4"
        );
        let error = validate_model_filter_pattern("[").unwrap_err();
        assert!(error.contains("Invalid model filter regex"), "{error}");
    }

    #[test]
    fn fetched_models_are_filtered_by_pattern_case_insensitively() {
        let fetched = vec![
            CustomChannelFetchedModel {
                id: "GPT-4o".to_string(),
                name: Some("GPT-4o".to_string()),
                owned_by: None,
                created: None,
            },
            CustomChannelFetchedModel {
                id: "claude-3-opus".to_string(),
                name: Some("Claude 3 Opus".to_string()),
                owned_by: None,
                created: None,
            },
            CustomChannelFetchedModel {
                id: "gemini-2.0".to_string(),
                name: Some("Gemini 2.0".to_string()),
                owned_by: None,
                created: None,
            },
        ];

        let all = filter_fetched_models_by_pattern(&fetched, "   ").expect("blank pattern");
        assert_eq!(all.len(), 3);

        let matched =
            filter_fetched_models_by_pattern(&fetched, "(?i)^gpt-4|claude-3").expect("filter");
        assert_eq!(
            matched
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["GPT-4o", "claude-3-opus"]
        );

        assert!(filter_fetched_models_by_pattern(&fetched, "[").is_err());
    }

    #[test]
    fn sync_merge_keeps_existing_models_and_custom_ids() {
        let existing = vec![
            CustomChannelModel {
                id: "manual-model".to_string(),
                name: "Manual".to_string(),
                api_id: "vendor-manual".to_string(),
            },
            CustomChannelModel {
                id: "shared-model".to_string(),
                name: "My alias".to_string(),
                api_id: String::new(),
            },
        ];
        let matched = vec![
            CustomChannelFetchedModel {
                id: "shared-model".to_string(),
                name: Some("Upstream shared".to_string()),
                owned_by: None,
                created: None,
            },
            CustomChannelFetchedModel {
                id: "new-model".to_string(),
                name: Some("New Model".to_string()),
                owned_by: None,
                created: None,
            },
            CustomChannelFetchedModel {
                id: "new-model".to_string(),
                name: Some("New Model duplicate".to_string()),
                owned_by: None,
                created: None,
            },
            CustomChannelFetchedModel {
                id: "unnamed-model".to_string(),
                name: None,
                owned_by: None,
                created: None,
            },
        ];

        let (merged, added_count) = merge_synced_channel_models(&existing, &matched);
        assert_eq!(added_count, 2);
        assert_eq!(
            merged
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["manual-model", "shared-model", "new-model", "unnamed-model"]
        );
        assert_eq!(merged[0].api_id, "vendor-manual");
        assert_eq!(merged[0].name, "Manual");
        assert_eq!(merged[1].name, "My alias", "existing aliases win");
        assert_eq!(merged[2].name, "New Model");
        assert_eq!(merged[2].api_id, "");
        assert_eq!(
            merged[3].name, "unnamed-model",
            "missing names fall back to id"
        );
    }

    #[test]
    fn auto_sync_settings_persist_and_update_keeps_the_last_sync_timestamp() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                auto_sync_models: Some(true),
                auto_sync_model_pattern: Some(" (?i)^gpt ".to_string()),
                ..create_input("Auto", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap();
        assert!(view.auto_sync_models);
        assert_eq!(view.auto_sync_model_pattern, "(?i)^gpt");
        assert_eq!(view.last_auto_sync_at, None);

        let mut bad = create_input("Bad", "openai-chat", "https://api.example.com");
        bad.auto_sync_model_pattern = Some("[".to_string());
        assert!(create_custom_channel(&db, bad)
            .unwrap_err()
            .contains("Invalid model filter regex"));
        assert!(update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                auto_sync_model_pattern: Some("(".to_string()),
                ..update_only(&view.id)
            },
        )
        .unwrap_err()
        .contains("Invalid model filter regex"));

        // The backend owns `lastAutoSyncAt`; a normal UI update must keep it.
        let mut record = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        record.last_auto_sync_at = Some("2026-12-03T00:00:00Z".to_string());
        write_custom_channel(&db, &record).unwrap();

        let updated = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                name: Some("Renamed".to_string()),
                auto_sync_models: Some(false),
                ..update_only(&view.id)
            },
        )
        .unwrap();
        assert_eq!(updated.name, "Renamed");
        assert!(!updated.auto_sync_models);
        assert_eq!(updated.auto_sync_model_pattern, "(?i)^gpt");
        assert_eq!(
            updated.last_auto_sync_at.as_deref(),
            Some("2026-12-03T00:00:00Z")
        );
    }

    #[tokio::test]
    async fn sync_filters_merges_and_persists_models() {
        let base_url = spawn_mock_json_server_repeated(
            "200 OK",
            r#"{"object":"list","data":[{"id":"gpt-4o","name":"GPT-4o"},{"id":"claude-3-opus"}]}"#,
            3,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                models: vec![CustomChannelModel {
                    id: "manual-model".to_string(),
                    name: "Manual".to_string(),
                    api_id: "vendor-manual".to_string(),
                }],
                auto_sync_model_pattern: Some("(?i)^gpt-4|claude-3".to_string()),
                ..create_input("Sync", "openai-chat", &base_url)
            },
        )
        .unwrap();
        let client = reqwest::Client::new();

        // Without `persist` the result is informational only.
        let preview = sync_custom_channel_models(
            &db,
            &client,
            SyncCustomChannelModelsInput {
                id: Some(view.id.clone()),
                ..SyncCustomChannelModelsInput::default()
            },
        )
        .await
        .expect("preview sync");
        assert_eq!(preview.fetched_count, 2);
        assert_eq!(preview.matched_count, 2);
        assert_eq!(preview.added_count, 2);
        assert!(preview.channel.is_none());
        assert_eq!(
            preview
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["manual-model", "gpt-4o", "claude-3-opus"]
        );
        assert!(get_custom_channel_record(&db, &view.id)
            .unwrap()
            .unwrap()
            .last_auto_sync_at
            .is_none());

        let persisted = sync_custom_channel_models(
            &db,
            &client,
            SyncCustomChannelModelsInput {
                id: Some(view.id.clone()),
                persist: true,
                ..SyncCustomChannelModelsInput::default()
            },
        )
        .await
        .expect("persisted sync");
        assert_eq!(persisted.added_count, 2);
        let channel = persisted.channel.expect("channel view");
        assert!(channel.last_auto_sync_at.is_some());
        assert_eq!(channel.models.len(), 3);
        let stored = get_custom_channel_record(&db, &view.id).unwrap().unwrap();
        assert_eq!(stored.models[0].api_id, "vendor-manual");
        assert!(stored.last_auto_sync_at.is_some());

        // A second sync sees the already stored ids and adds nothing.
        let again = sync_custom_channel_models(
            &db,
            &client,
            SyncCustomChannelModelsInput {
                id: Some(view.id.clone()),
                persist: true,
                ..SyncCustomChannelModelsInput::default()
            },
        )
        .await
        .expect("repeat sync");
        assert_eq!(again.added_count, 0);
        assert_eq!(again.matched_count, 2);
    }

    #[tokio::test]
    async fn sync_validates_the_pattern_before_any_network_request() {
        let db = test_db();
        // Port 9 is never listening here; reaching the network would yield a
        // connection error instead of the regex error asserted below.
        let view = create_custom_channel(
            &db,
            create_input("Offline", "openai-chat", "https://127.0.0.1:9"),
        )
        .unwrap();
        let client = reqwest::Client::new();
        let error = sync_custom_channel_models(
            &db,
            &client,
            SyncCustomChannelModelsInput {
                id: Some(view.id),
                pattern: Some("[".to_string()),
                ..SyncCustomChannelModelsInput::default()
            },
        )
        .await
        .unwrap_err();
        assert!(error.contains("Invalid model filter regex"), "{error}");
    }

    // ---- endpoint overrides / model protocols ------------------------------

    fn endpoint_override(
        protocol: &str,
        base_url: &str,
        path: &str,
    ) -> CustomChannelEndpointOverride {
        CustomChannelEndpointOverride {
            protocol: protocol.to_string(),
            base_url: base_url.to_string(),
            path: path.to_string(),
        }
    }

    fn model_rule(model: &str, protocols: &[&str], enabled: bool) -> CustomChannelModelProtocol {
        CustomChannelModelProtocol {
            model: model.to_string(),
            protocols: protocols
                .iter()
                .map(|protocol| protocol.to_string())
                .collect(),
            enabled,
        }
    }

    fn probe_model(id: &str, api_id: &str) -> CustomChannelModel {
        CustomChannelModel {
            id: id.to_string(),
            name: String::new(),
            api_id: api_id.to_string(),
        }
    }

    #[test]
    fn endpoint_overrides_and_model_protocols_normalize_and_roundtrip() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![
                    endpoint_override(
                        " Anthropic ",
                        " https://anth.example.com/ ",
                        " /v1/messages ",
                    ),
                    endpoint_override("gemini", "", "/v1beta"),
                ]),
                model_protocols: Some(vec![model_rule(
                    " claude-3 ",
                    &[" Anthropic ", "openai-chat", "anthropic"],
                    true,
                )]),
                ..create_input("Endpoints", "openai-chat", "https://api.example.com")
            },
        )
        .expect("create channel");

        assert_eq!(view.endpoints.len(), 2);
        assert_eq!(view.endpoints[0].protocol, PROTOCOL_ANTHROPIC);
        assert_eq!(view.endpoints[0].base_url, "https://anth.example.com");
        assert_eq!(view.endpoints[0].path, "/v1/messages");
        assert_eq!(view.endpoints[1].protocol, PROTOCOL_GEMINI);
        assert_eq!(view.endpoints[1].base_url, "");
        assert_eq!(view.model_protocols.len(), 1);
        assert_eq!(view.model_protocols[0].model, "claude-3");
        assert_eq!(
            view.model_protocols[0].protocols,
            vec![
                PROTOCOL_ANTHROPIC.to_string(),
                PROTOCOL_OPENAI_CHAT.to_string()
            ]
        );
        assert!(view.model_protocols[0].enabled);

        let stored = get_custom_channel_record(&db, &view.id)
            .unwrap()
            .expect("stored record");
        assert_eq!(stored.endpoints, view.endpoints);
        assert_eq!(stored.model_protocols, view.model_protocols);
    }

    #[test]
    fn endpoint_overrides_reject_duplicates_bad_paths_and_urls() {
        let db = test_db();

        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![
                    endpoint_override("anthropic", "", ""),
                    endpoint_override("anthropic", "", ""),
                ]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("more than once"), "{error}");

        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override("grpc", "", "")]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("protocol"), "{error}");

        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override("anthropic", "", "messages")]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("must start with '/'"), "{error}");

        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override(
                    "anthropic",
                    "",
                    "https://evil.example.com/v1/messages",
                )]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("must not be a full URL"), "{error}");

        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override(
                    "anthropic",
                    "ftp://api.example.com",
                    "",
                )]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("http"), "{error}");
    }

    #[test]
    fn model_protocols_require_configured_protocols_and_unique_models() {
        let db = test_db();

        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                model_protocols: Some(vec![model_rule("model-a", &["anthropic"], true)]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("model-a"), "{error}");
        assert!(error.contains("anthropic"), "{error}");

        // A disabled draft may keep protocols the channel no longer exposes.
        let disabled = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                model_protocols: Some(vec![model_rule("model-a", &["anthropic"], false)]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .expect("disabled drafts are allowed");
        assert!(!disabled.model_protocols[0].enabled);

        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                model_protocols: Some(vec![
                    model_rule("model-a", &["openai-chat"], true),
                    model_rule("model-a", &["openai-chat"], true),
                ]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("more than once"), "{error}");

        let error = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                model_protocols: Some(vec![model_rule("model-a", &[], true)]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .unwrap_err();
        assert!(error.contains("at least one protocol"), "{error}");
    }

    #[test]
    fn removing_an_endpoint_referenced_by_an_enabled_rule_is_rejected() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override("anthropic", "", "/v1/messages")]),
                model_protocols: Some(vec![model_rule("model-a", &["anthropic"], true)]),
                ..create_input("Channel", "openai-chat", "https://api.example.com")
            },
        )
        .expect("create channel");

        let error = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                endpoints: Some(Vec::new()),
                ..update_only(&view.id)
            },
        )
        .unwrap_err();
        assert!(error.contains("model-a"), "{error}");
        assert!(error.contains("anthropic"), "{error}");

        // The rule survives as a disabled draft, which unblocks the removal.
        let updated = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                endpoints: Some(Vec::new()),
                model_protocols: Some(vec![model_rule("model-a", &["anthropic"], false)]),
                ..update_only(&view.id)
            },
        )
        .expect("disabled rule unblocks endpoint removal");
        assert!(updated.endpoints.is_empty());
        assert_eq!(updated.model_protocols.len(), 1);
        assert!(!updated.model_protocols[0].enabled);

        // Clearing the rules explicitly also unblocks removal.
        let other = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override("anthropic", "", "/v1/messages")]),
                model_protocols: Some(vec![model_rule("model-b", &["anthropic"], true)]),
                ..create_input("Other", "openai-chat", "https://api.example.com")
            },
        )
        .expect("create second channel");
        let updated = update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                endpoints: Some(Vec::new()),
                model_protocols: Some(Vec::new()),
                ..update_only(&other.id)
            },
        )
        .expect("cleared rules unblock endpoint removal");
        assert!(updated.endpoints.is_empty());
        assert!(updated.model_protocols.is_empty());
    }

    #[test]
    fn effective_endpoints_keep_the_primary_and_inherit_its_base_url() {
        let overrides = vec![
            endpoint_override("openai-chat", "https://primary.example.com", "/custom/chat"),
            endpoint_override("anthropic", "", "/v1/messages"),
        ];
        let effective =
            resolve_effective_endpoints("openai-chat", "https://main.example.com", &overrides);
        assert_eq!(effective.len(), 2);
        assert_eq!(effective[0].protocol, PROTOCOL_OPENAI_CHAT);
        assert_eq!(effective[0].base_url, "https://primary.example.com");
        assert_eq!(effective[0].path, "/custom/chat");
        assert_eq!(effective[1].protocol, PROTOCOL_ANTHROPIC);
        assert_eq!(effective[1].base_url, "https://main.example.com");
        assert_eq!(effective[1].path, "/v1/messages");
    }

    #[test]
    fn endpoint_resolution_prefers_inbound_protocol_and_falls_back_to_primary() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override(
                    "anthropic",
                    "https://anth.example.com",
                    "/v1/messages",
                )]),
                ..create_input("Multi", "openai-chat", "https://main.example.com")
            },
        )
        .expect("create channel");

        let anthropic = resolve_custom_channel_endpoint(
            &db,
            &view.id,
            "model-a",
            Some(AiProtocol::AnthropicMessages),
        )
        .expect("anthropic passthrough");
        assert_eq!(anthropic.protocol, PROTOCOL_ANTHROPIC);
        assert_eq!(anthropic.target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(anthropic.base_url, "https://anth.example.com");
        assert_eq!(anthropic.custom_path.as_deref(), Some("/v1/messages"));

        let chat =
            resolve_custom_channel_endpoint(&db, &view.id, "model-a", Some(AiProtocol::OpenAiChat))
                .expect("chat endpoint");
        assert_eq!(chat.protocol, PROTOCOL_OPENAI_CHAT);
        assert_eq!(chat.base_url, "https://main.example.com");
        assert_eq!(chat.custom_path, None);

        // No endpoint speaks Gemini; the primary endpoint is the fallback and
        // the request goes through the existing cross-protocol conversion.
        let gemini = resolve_custom_channel_endpoint(
            &db,
            &view.id,
            "model-a",
            Some(AiProtocol::GeminiNative),
        )
        .expect("gemini fallback");
        assert_eq!(gemini.protocol, PROTOCOL_OPENAI_CHAT);
        assert_eq!(gemini.target_protocol, AiProtocol::OpenAiChat);
    }

    #[test]
    fn model_protocol_rules_narrow_and_order_endpoint_candidates() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![
                    endpoint_override("anthropic", "https://anth.example.com", ""),
                    endpoint_override("gemini", "https://gem.example.com", ""),
                ]),
                model_protocols: Some(vec![model_rule(
                    "public-model",
                    &["gemini", "anthropic"],
                    true,
                )]),
                ..create_input("Rules", "openai-chat", "https://main.example.com")
            },
        )
        .expect("create channel");

        let first = resolve_custom_channel_endpoint(&db, &view.id, "public-model", None)
            .expect("rule order");
        assert_eq!(first.protocol, PROTOCOL_GEMINI);
        assert_eq!(first.base_url, "https://gem.example.com");

        let inbound = resolve_custom_channel_endpoint(
            &db,
            &view.id,
            "public-model",
            Some(AiProtocol::AnthropicMessages),
        )
        .expect("inbound match within the narrowed set");
        assert_eq!(inbound.protocol, PROTOCOL_ANTHROPIC);

        // A disabled rule no longer narrows the endpoint list.
        update_custom_channel(
            &db,
            CustomChannelUpdateInput {
                model_protocols: Some(vec![model_rule(
                    "public-model",
                    &["gemini", "anthropic"],
                    false,
                )]),
                ..update_only(&view.id)
            },
        )
        .expect("disable rule");
        let primary = resolve_custom_channel_endpoint(&db, &view.id, "public-model", None)
            .expect("disabled rule ignored");
        assert_eq!(primary.protocol, PROTOCOL_OPENAI_CHAT);
        assert_eq!(primary.base_url, "https://main.example.com");
    }

    #[test]
    fn protocol_normalization_accepts_non_chat_protocols_and_axonhub_aliases() {
        let aliases: &[(&str, &str)] = &[
            ("openai/chat_completions", PROTOCOL_OPENAI_CHAT),
            ("openai/responses", PROTOCOL_OPENAI_RESPONSES),
            ("anthropic/messages", PROTOCOL_ANTHROPIC),
            ("gemini/contents", PROTOCOL_GEMINI),
            ("openai/embeddings", PROTOCOL_OPENAI_EMBEDDINGS),
            ("jina/embeddings", PROTOCOL_JINA_EMBEDDINGS),
            ("gemini/embeddings", PROTOCOL_GEMINI_EMBEDDINGS),
            ("jina/rerank", PROTOCOL_JINA_RERANK),
            ("typesafe/systemone", PROTOCOL_TYPESAFE_SYSTEMONE),
            ("openai/decisions", PROTOCOL_OPENAI_DECISIONS),
            ("openai/image_generation", PROTOCOL_OPENAI_IMAGE_GENERATION),
            ("openai/image_edit", PROTOCOL_OPENAI_IMAGE_EDIT),
            ("openai/video", PROTOCOL_OPENAI_VIDEO),
            ("seedance/video", PROTOCOL_SEEDANCE_VIDEO),
            ("openai/audio_speech", PROTOCOL_OPENAI_AUDIO_SPEECH),
            (
                "openai/audio_transcriptions",
                PROTOCOL_OPENAI_AUDIO_TRANSCRIPTIONS,
            ),
            (
                "openai/audio_translations",
                PROTOCOL_OPENAI_AUDIO_TRANSLATIONS,
            ),
        ];
        assert_eq!(SUPPORTED_PROTOCOLS.len(), 17);
        for canonical in SUPPORTED_PROTOCOLS {
            assert_eq!(normalize_protocol(canonical).unwrap(), *canonical);
            assert!(ChannelEndpointFormat::from_protocol(canonical).is_some());
            let is_chat = CHAT_PROTOCOLS.contains(canonical);
            assert_eq!(protocol_ai_protocol(canonical).is_some(), is_chat);
            assert_eq!(protocol_npm(canonical).is_some(), is_chat);
        }
        for (alias, canonical) in aliases {
            assert_eq!(normalize_protocol(alias).unwrap(), *canonical);
            assert_eq!(
                normalize_protocol(&format!(" {} ", alias.to_uppercase())).unwrap(),
                *canonical
            );
            let format = ChannelEndpointFormat::from_protocol(alias).expect("alias format");
            assert_eq!(format.protocol(), *canonical);
        }
        assert!(normalize_protocol("openai/unknown").is_err());
    }

    #[test]
    fn request_endpoint_resolution_filters_by_capability() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![
                    endpoint_override("openai-embeddings", "https://embed.example.com", ""),
                    endpoint_override("gemini-embeddings", "https://gem.example.com", ""),
                ]),
                ..create_input("Embeddings", "openai-chat", "https://main.example.com")
            },
        )
        .expect("create channel");

        let chat = resolve_custom_channel_endpoint_for_request(
            &db,
            &view.id,
            "model-a",
            GatewayRequestType::Chat,
            None,
        )
        .expect("chat endpoint");
        assert_eq!(chat.format, ChannelEndpointFormat::OpenAiChat);
        assert_eq!(chat.protocol, PROTOCOL_OPENAI_CHAT);

        let embedding = resolve_custom_channel_endpoint_for_request(
            &db,
            &view.id,
            "model-a",
            GatewayRequestType::Embedding,
            None,
        )
        .expect("embedding endpoint");
        assert_eq!(embedding.format, ChannelEndpointFormat::OpenAiEmbeddings);
        assert_eq!(embedding.base_url, "https://embed.example.com");

        let gemini = resolve_custom_channel_endpoint_for_request(
            &db,
            &view.id,
            "model-a",
            GatewayRequestType::Embedding,
            Some(ChannelEndpointFormat::GeminiEmbeddings),
        )
        .expect("inbound format match");
        assert_eq!(gemini.format, ChannelEndpointFormat::GeminiEmbeddings);
        assert_eq!(gemini.base_url, "https://gem.example.com");

        let rerank = resolve_custom_channel_endpoint_for_request(
            &db,
            &view.id,
            "model-a",
            GatewayRequestType::Rerank,
            None,
        )
        .expect_err("no rerank endpoint");
        match rerank {
            CustomChannelEndpointResolveError::NotCapable {
                provider_id,
                request_type,
                available_protocols,
            } => {
                assert_eq!(provider_id, view.id);
                assert_eq!(request_type, GatewayRequestType::Rerank);
                assert_eq!(
                    available_protocols,
                    vec![
                        PROTOCOL_OPENAI_CHAT.to_string(),
                        PROTOCOL_OPENAI_EMBEDDINGS.to_string(),
                        PROTOCOL_GEMINI_EMBEDDINGS.to_string(),
                    ]
                );
            }
            other => panic!("expected NotCapable, got {other:?}"),
        }
    }

    #[test]
    fn systemone_and_decisions_protocols_bridge_in_both_directions() {
        let db = test_db();
        let systemone_only = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                ..create_input(
                    "SystemOne only",
                    PROTOCOL_TYPESAFE_SYSTEMONE,
                    "https://sys.example.com",
                )
            },
        )
        .expect("create systemone channel");
        let decisions_only = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                ..create_input(
                    "Decisions only",
                    PROTOCOL_OPENAI_DECISIONS,
                    "https://dec.example.com",
                )
            },
        )
        .expect("create decisions channel");
        let both = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override(
                    PROTOCOL_TYPESAFE_SYSTEMONE,
                    "https://sys.example.com",
                    "",
                )]),
                ..create_input("Both", PROTOCOL_OPENAI_DECISIONS, "https://dec.example.com")
            },
        )
        .expect("create dual-protocol channel");
        let chat_only = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                ..create_input("Chat only", PROTOCOL_OPENAI_CHAT, "https://chat.example.com")
            },
        )
        .expect("create chat channel");

        // A Decisions request lands on a SystemOne-only channel in SystemOne
        // wire format.
        let bridged = resolve_custom_channel_endpoint_for_request(
            &db,
            &systemone_only.id,
            "model-a",
            GatewayRequestType::Decisions,
            Some(ChannelEndpointFormat::OpenAiDecisions),
        )
        .expect("decisions to systemone endpoint");
        assert_eq!(bridged.format, ChannelEndpointFormat::TypesafeSystemOne);
        assert_eq!(bridged.protocol, PROTOCOL_TYPESAFE_SYSTEMONE);

        // A System One request lands on a Decisions-only channel in Decisions
        // wire format.
        let bridged = resolve_custom_channel_endpoint_for_request(
            &db,
            &decisions_only.id,
            "model-a",
            GatewayRequestType::SystemOne,
            Some(ChannelEndpointFormat::TypesafeSystemOne),
        )
        .expect("systemone to decisions endpoint");
        assert_eq!(bridged.format, ChannelEndpointFormat::OpenAiDecisions);
        assert_eq!(bridged.protocol, PROTOCOL_OPENAI_DECISIONS);

        // When both endpoints exist the inbound wire format wins.
        let decisions_inbound = resolve_custom_channel_endpoint_for_request(
            &db,
            &both.id,
            "model-a",
            GatewayRequestType::Decisions,
            Some(ChannelEndpointFormat::OpenAiDecisions),
        )
        .expect("pass-through decisions endpoint");
        assert_eq!(
            decisions_inbound.format,
            ChannelEndpointFormat::OpenAiDecisions
        );
        let systemone_inbound = resolve_custom_channel_endpoint_for_request(
            &db,
            &both.id,
            "model-a",
            GatewayRequestType::SystemOne,
            Some(ChannelEndpointFormat::TypesafeSystemOne),
        )
        .expect("pass-through systemone endpoint");
        assert_eq!(
            systemone_inbound.format,
            ChannelEndpointFormat::TypesafeSystemOne
        );
        let decisions_without_inbound_hint = resolve_custom_channel_endpoint_for_request(
            &db,
            &both.id,
            "model-a",
            GatewayRequestType::Decisions,
            None,
        )
        .expect("default capable endpoint");
        assert_eq!(
            decisions_without_inbound_hint.format,
            ChannelEndpointFormat::OpenAiDecisions
        );

        // A chat-only channel remains incapable of both.
        for request_type in [
            GatewayRequestType::SystemOne,
            GatewayRequestType::Decisions,
        ] {
            let error = resolve_custom_channel_endpoint_for_request(
                &db,
                &chat_only.id,
                "model-a",
                request_type,
                None,
            )
            .expect_err("chat-only channel is not capable");
            assert!(matches!(
                error,
                CustomChannelEndpointResolveError::NotCapable { .. }
            ));
        }
    }

    #[test]
    fn provider_row_for_cli_uses_first_chat_endpoint_and_rejects_non_chat_only() {
        let db = test_db();
        let models = vec![probe_model("embed-1", "")];
        let chat_with_override = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![
                    endpoint_override("openai-embeddings", "https://embed.example.com", ""),
                    endpoint_override("anthropic", "https://anth.example.com", ""),
                ]),
                models: models.clone(),
                ..create_input("Mixed", "openai-embeddings", "https://main.example.com")
            },
        )
        .expect("create mixed channel");
        let row = provider_row_for_cli(&db, &chat_with_override.id).expect("chat endpoint row");
        assert_eq!(row.npm, "@ai-sdk/anthropic");

        let non_chat = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                models,
                ..create_input("Embeddings only", "openai-embeddings", "https://embed.example.com")
            },
        )
        .expect("create non-chat channel");
        let error = provider_row_for_cli(&db, &non_chat.id).expect_err("non-chat rejected");
        assert!(error.contains("对话协议"), "unexpected error: {error}");
    }

    #[tokio::test]
    async fn connectivity_test_uses_the_model_protocol_endpoint() {
        let (override_base, override_captured) = spawn_mock_json_server(
            "200 OK",
            r#"{"id":"msg_test","type":"message","role":"assistant","model":"claude-3","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override(
                    "anthropic",
                    &override_base,
                    "/custom/messages",
                )]),
                model_protocols: Some(vec![model_rule("claude-3", &["anthropic"], true)]),
                models: vec![CustomChannelModel {
                    id: "claude-3".to_string(),
                    name: String::new(),
                    api_id: String::new(),
                }],
                ..create_input("Probe", "openai-chat", "https://main.example.com")
            },
        )
        .expect("create channel");

        // No explicit protocol: the model rule picks Anthropic and the selected
        // endpoint's base URL override is reused.
        let result = test_custom_channel_model(
            &db,
            None,
            TestCustomChannelModelInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: None,
                api_key: None,
                model_id: "claude-3".to_string(),
                api_id: None,
            },
        )
        .await
        .expect("connectivity test");
        assert!(result.success, "{:?}", result.error);

        let request = override_captured.lock().unwrap().clone();
        assert!(
            request.starts_with("POST /custom/messages"),
            "the endpoint's custom path must replace the default path: {request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-api-key: sk-test-1234567890"),
            "anthropic probes must authenticate like the gateway: {request}"
        );
        assert!(!request
            .to_ascii_lowercase()
            .contains("authorization: bearer"));
    }

    #[tokio::test]
    async fn connectivity_test_uses_an_explicit_protocol_endpoint_path() {
        let (override_base, override_captured) = spawn_mock_json_server(
            "200 OK",
            r#"{"id":"msg_test","type":"message","role":"assistant","model":"model-a","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override(
                    "anthropic",
                    &override_base,
                    "/custom/explicit/{model}",
                )]),
                models: vec![CustomChannelModel {
                    id: "model-a".to_string(),
                    name: String::new(),
                    api_id: String::new(),
                }],
                ..create_input("Probe", "openai-chat", "https://main.example.com")
            },
        )
        .expect("create channel");

        // An explicit protocol also reuses the configured endpoint base URL
        // and path; `{model}` expands to the probe model id.
        let result = test_custom_channel_model(
            &db,
            None,
            TestCustomChannelModelInput {
                id: Some(view.id.clone()),
                base_url: None,
                protocol: Some("anthropic".to_string()),
                api_key: None,
                model_id: "model-a".to_string(),
                api_id: None,
            },
        )
        .await
        .expect("connectivity test");
        assert!(result.success, "{:?}", result.error);

        let request = override_captured.lock().unwrap().clone();
        assert!(
            request.starts_with("POST /custom/explicit/model-a"),
            "the explicit protocol's endpoint path must be used: {request}"
        );
        assert!(request
            .to_ascii_lowercase()
            .contains("x-api-key: sk-test-1234567890"));
    }

    #[tokio::test]
    async fn connectivity_test_prefers_a_caller_base_url_but_keeps_the_endpoint_path() {
        let (endpoint_base, endpoint_captured) = spawn_mock_json_server(
            "200 OK",
            r#"{"id":"msg_test","type":"message","role":"assistant","model":"model-a","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        );
        let (caller_base, caller_captured) = spawn_mock_json_server(
            "200 OK",
            r#"{"id":"msg_test","type":"message","role":"assistant","model":"model-a","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override(
                    "anthropic",
                    &endpoint_base,
                    "/endpoint/messages/{model}",
                )]),
                models: vec![CustomChannelModel {
                    id: "model-a".to_string(),
                    name: String::new(),
                    api_id: String::new(),
                }],
                ..create_input("Probe", "openai-chat", "https://main.example.com")
            },
        )
        .expect("create channel");

        // A caller-supplied base URL wins for the host, while the endpoint's
        // path still decides the request path.
        let result = test_custom_channel_model(
            &db,
            None,
            TestCustomChannelModelInput {
                id: Some(view.id.clone()),
                base_url: Some(caller_base.clone()),
                protocol: Some("anthropic".to_string()),
                api_key: None,
                model_id: "model-a".to_string(),
                api_id: None,
            },
        )
        .await
        .expect("connectivity test");
        assert!(result.success, "{:?}", result.error);

        let request = caller_captured.lock().unwrap().clone();
        assert!(
            request.starts_with("POST /endpoint/messages/model-a"),
            "the endpoint path must survive a caller base URL: {request}"
        );
        assert!(
            endpoint_captured.lock().unwrap().is_empty(),
            "the stored endpoint base URL must not be contacted"
        );
    }

    // ---- endpoint detection -------------------------------------------------

    fn spawn_detect_server(
        routes: Vec<(&'static str, &'static str, &'static str)>,
        requests: usize,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind detect server");
        let addr = listener.local_addr().expect("detect address");
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let sink = captured.clone();
        std::thread::spawn(move || {
            for _ in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let request = read_http_request(&mut stream);
                let text = String::from_utf8_lossy(&request).to_string();
                let path = text
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .split('?')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                sink.lock().unwrap().push(text);
                let (status_line, body) = routes
                    .iter()
                    .find(|(route_path, _, _)| *route_path == path)
                    .map(|(_, status_line, body)| (*status_line, *body))
                    .unwrap_or(("500 Internal Server Error", "{}"));
                let response = mock_json_response(status_line, body);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), captured)
    }

    fn detected(
        result: &DetectCustomChannelEndpointsResult,
        protocol: &str,
    ) -> DetectedCustomChannelEndpoint {
        result
            .endpoints
            .iter()
            .find(|endpoint| endpoint.protocol == protocol)
            .cloned()
            .unwrap_or_else(|| panic!("missing detection result for {protocol}"))
    }

    #[tokio::test]
    async fn detection_classifies_statuses_and_derives_protocol_paths() {
        let (base_url, captured) = spawn_detect_server(
            vec![
                ("/v1/chat/completions", "200 OK", "{}"),
                ("/v1/responses", "400 Bad Request", "{}"),
                ("/v1/messages", "401 Unauthorized", "{}"),
                (
                    "/v1beta/models/gemini-2.0-flash:generateContent",
                    "429 Too Many Requests",
                    "{}",
                ),
            ],
            4,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                models: vec![
                    CustomChannelModel {
                        id: "claude-3-5-sonnet".to_string(),
                        name: String::new(),
                        api_id: String::new(),
                    },
                    CustomChannelModel {
                        id: "gemini-2.0-flash".to_string(),
                        name: String::new(),
                        api_id: String::new(),
                    },
                ],
                ..create_input("Detect", "openai-chat", &format!("{base_url}/v1"))
            },
        )
        .expect("create channel");

        let result = detect_custom_channel_endpoints(
            &db,
            DetectCustomChannelEndpointsInput {
                id: Some(view.id),
                ..DetectCustomChannelEndpointsInput::default()
            },
        )
        .await
        .expect("detect endpoints");
        assert_eq!(
            result
                .endpoints
                .iter()
                .map(|endpoint| endpoint.protocol.as_str())
                .collect::<Vec<_>>(),
            vec![
                PROTOCOL_OPENAI_CHAT,
                PROTOCOL_OPENAI_RESPONSES,
                PROTOCOL_ANTHROPIC,
                PROTOCOL_GEMINI
            ]
        );

        let chat = detected(&result, PROTOCOL_OPENAI_CHAT);
        assert!(chat.supported);
        assert_eq!(chat.status_code, 200);
        assert_eq!(chat.reason, DETECT_REASON_SUPPORTED);

        let responses = detected(&result, PROTOCOL_OPENAI_RESPONSES);
        assert!(responses.supported, "a 400 proves the route exists");
        assert_eq!(responses.status_code, 400);
        assert_eq!(responses.reason, DETECT_REASON_SUPPORTED);

        let anthropic = detected(&result, PROTOCOL_ANTHROPIC);
        assert!(!anthropic.supported);
        assert_eq!(anthropic.status_code, 401);
        assert_eq!(anthropic.reason, DETECT_REASON_AUTH_ERROR);

        let gemini = detected(&result, PROTOCOL_GEMINI);
        assert!(gemini.supported);
        assert_eq!(gemini.status_code, 429);
        assert_eq!(gemini.reason, DETECT_REASON_RATE_LIMITED);

        let requests = captured.lock().unwrap().clone();
        let gemini_request = requests
            .iter()
            .find(|request| {
                request.starts_with("POST /v1beta/models/gemini-2.0-flash:generateContent")
            })
            .cloned()
            .unwrap_or_else(|| panic!("missing gemini probe: {requests:?}"));
        assert!(
            !gemini_request.contains("/v1/v1beta/"),
            "the /v1 base suffix must be stripped before /v1beta: {gemini_request}"
        );
        let chat_request = requests
            .iter()
            .find(|request| request.starts_with("POST /v1/chat/completions"))
            .cloned()
            .expect("chat probe");
        assert!(chat_request
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-test-1234567890"));
        let chat_body: Value =
            serde_json::from_str(chat_request.split("\r\n\r\n").nth(1).expect("chat body"))
                .expect("chat body json");
        assert_eq!(chat_body["max_tokens"], 1);
        assert_eq!(chat_body["stream"], false);

        let anthropic_request = requests
            .iter()
            .find(|request| request.starts_with("POST /v1/messages"))
            .cloned()
            .expect("anthropic probe");
        assert!(anthropic_request
            .to_ascii_lowercase()
            .contains("x-api-key: sk-test-1234567890"));
        assert!(anthropic_request
            .to_ascii_lowercase()
            .contains("anthropic-version:"));

        let gemini_body: Value = serde_json::from_str(
            gemini_request
                .split("\r\n\r\n")
                .nth(1)
                .expect("gemini body"),
        )
        .expect("gemini body json");
        assert_eq!(gemini_body["generationConfig"]["maxOutputTokens"], 1);
        assert!(gemini_request
            .to_ascii_lowercase()
            .contains("x-goog-api-key: sk-test-1234567890"));
    }

    #[tokio::test]
    async fn detection_reuses_configured_endpoint_base_url_and_path() {
        let (override_base, override_captured) =
            spawn_detect_server(vec![("/custom/chat", "200 OK", "{}")], 1);
        let (base_url, captured) = spawn_detect_server(
            vec![
                ("/v1/responses", "404 Not Found", "{}"),
                ("/v1/messages", "404 Not Found", "{}"),
                (
                    "/v1beta/models/gemini-2.0-flash:generateContent",
                    "404 Not Found",
                    "{}",
                ),
            ],
            3,
        );
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                endpoints: Some(vec![endpoint_override(
                    "openai-chat",
                    &override_base,
                    "/custom/chat",
                )]),
                ..create_input("Reuse", "openai-chat", &base_url)
            },
        )
        .expect("create channel");

        let result = detect_custom_channel_endpoints(
            &db,
            DetectCustomChannelEndpointsInput {
                id: Some(view.id),
                ..DetectCustomChannelEndpointsInput::default()
            },
        )
        .await
        .expect("detect endpoints");
        assert!(detected(&result, PROTOCOL_OPENAI_CHAT).supported);

        let override_requests = override_captured.lock().unwrap().clone();
        assert_eq!(override_requests.len(), 1);
        assert!(
            override_requests[0].starts_with("POST /custom/chat"),
            "the override path must be probed as-is: {}",
            override_requests[0]
        );
        let skipped = captured.lock().unwrap().clone();
        assert_eq!(skipped.len(), 3);
        assert!(!skipped
            .iter()
            .any(|request| request.starts_with("POST /v1/chat/completions")));
    }

    #[test]
    fn detect_probe_model_prefers_the_requested_model() {
        let models = vec![probe_model("claude-3", ""), probe_model("gpt-4o", "")];
        assert_eq!(
            detect_probe_model(PROTOCOL_ANTHROPIC, &models, Some(" custom-model ")),
            "custom-model"
        );
    }

    #[test]
    fn detect_probe_model_matches_the_protocol_family() {
        let anthropic_models = vec![
            probe_model("deepseek-chat", ""),
            probe_model("claude-3-5-sonnet", "vendor-claude"),
        ];
        assert_eq!(
            detect_probe_model(PROTOCOL_ANTHROPIC, &anthropic_models, None),
            "vendor-claude"
        );

        let gemini_models = vec![probe_model("gpt-4o", ""), probe_model("gemini-2.5-pro", "")];
        assert_eq!(
            detect_probe_model(PROTOCOL_GEMINI, &gemini_models, None),
            "gemini-2.5-pro"
        );

        let openai_models = vec![
            probe_model("deepseek-chat", ""),
            probe_model("gpt-4o-mini", "vendor-gpt"),
        ];
        assert_eq!(
            detect_probe_model(PROTOCOL_OPENAI_RESPONSES, &openai_models, None),
            "vendor-gpt"
        );
    }

    #[test]
    fn detect_probe_model_uses_the_placeholder_without_a_family_model() {
        let foreign = vec![probe_model("gpt-4o", ""), probe_model("deepseek-chat", "")];
        assert_eq!(
            detect_probe_model(PROTOCOL_ANTHROPIC, &foreign, None),
            "claude-3-5-haiku-latest"
        );
        assert_eq!(
            detect_probe_model(PROTOCOL_GEMINI, &foreign, None),
            "gemini-2.0-flash"
        );
        assert_eq!(
            detect_probe_model(PROTOCOL_ANTHROPIC, &[], None),
            "claude-3-5-haiku-latest"
        );
    }

    #[test]
    fn detect_probe_model_keeps_the_first_model_for_openai_relays() {
        let relay = vec![
            probe_model("claude-3-5-sonnet", ""),
            probe_model("deepseek-chat", ""),
        ];
        assert_eq!(
            detect_probe_model(PROTOCOL_OPENAI_CHAT, &relay, None),
            "claude-3-5-sonnet"
        );
    }

    #[tokio::test]
    async fn detection_reports_not_found_and_server_errors() {
        let (base_404, _) = spawn_detect_server(
            vec![
                ("/v1/chat/completions", "404 Not Found", "{}"),
                ("/v1/responses", "404 Not Found", "{}"),
                ("/v1/messages", "405 Method Not Allowed", "{}"),
                (
                    "/v1beta/models/gemini-2.0-flash:generateContent",
                    "404 Not Found",
                    "{}",
                ),
            ],
            4,
        );
        let db = test_db();
        let not_found = detect_custom_channel_endpoints(
            &db,
            DetectCustomChannelEndpointsInput {
                base_url: Some(base_404),
                api_key: Some("sk-test-1234567890".to_string()),
                ..DetectCustomChannelEndpointsInput::default()
            },
        )
        .await
        .expect("detect 404");
        for endpoint in &not_found.endpoints {
            assert!(!endpoint.supported, "{endpoint:?}");
            assert_eq!(endpoint.reason, DETECT_REASON_NOT_FOUND, "{endpoint:?}");
            assert!(endpoint.status_code == 404 || endpoint.status_code == 405);
        }

        let (base_500, _) = spawn_detect_server(
            vec![
                ("/v1/chat/completions", "500 Internal Server Error", "{}"),
                ("/v1/responses", "502 Bad Gateway", "{}"),
                ("/v1/messages", "503 Service Unavailable", "{}"),
                (
                    "/v1beta/models/gemini-2.0-flash:generateContent",
                    "500 Internal Server Error",
                    "{}",
                ),
            ],
            4,
        );
        let server_error = detect_custom_channel_endpoints(
            &db,
            DetectCustomChannelEndpointsInput {
                base_url: Some(base_500),
                api_key: Some("sk-test-1234567890".to_string()),
                ..DetectCustomChannelEndpointsInput::default()
            },
        )
        .await
        .expect("detect 5xx");
        for endpoint in &server_error.endpoints {
            assert!(!endpoint.supported, "{endpoint:?}");
            assert_eq!(endpoint.reason, DETECT_REASON_SERVER_ERROR, "{endpoint:?}");
        }
    }

    #[tokio::test]
    async fn detection_reports_invalid_probe_requests() {
        let db = test_db();
        let view = create_custom_channel(
            &db,
            CustomChannelCreateInput {
                // A newline survives normalization but is not a legal header
                // value, so request construction must fail before any send.
                header_overrides: Some(vec![CustomHeaderOverride {
                    op: "set".to_string(),
                    name: "x-test".to_string(),
                    value: "bad\nvalue".to_string(),
                    ..Default::default()
                }]),
                ..create_input("Invalid", "openai-chat", "https://api.example.com")
            },
        )
        .expect("create channel");
        let result = detect_custom_channel_endpoints(
            &db,
            DetectCustomChannelEndpointsInput {
                id: Some(view.id),
                ..DetectCustomChannelEndpointsInput::default()
            },
        )
        .await
        .expect("detect invalid requests");
        for endpoint in &result.endpoints {
            assert!(!endpoint.supported, "{endpoint:?}");
            assert_eq!(endpoint.status_code, 0);
            assert_eq!(endpoint.reason, DETECT_REASON_INVALID_REQUEST);
        }
    }

    #[tokio::test]
    async fn detection_reports_unreachable_upstreams() {
        let db = test_db();
        // Port 9 is never listening here; a refused connection must surface as
        // `unreachable` with no HTTP status instead of a protocol verdict.
        let result = detect_custom_channel_endpoints(
            &db,
            DetectCustomChannelEndpointsInput {
                base_url: Some("http://127.0.0.1:9".to_string()),
                api_key: Some("sk-test-1234567890".to_string()),
                ..DetectCustomChannelEndpointsInput::default()
            },
        )
        .await
        .expect("detect unreachable");
        for endpoint in &result.endpoints {
            assert!(!endpoint.supported, "{endpoint:?}");
            assert_eq!(endpoint.status_code, 0);
            assert_eq!(endpoint.reason, DETECT_REASON_UNREACHABLE);
        }
    }

    #[test]
    fn join_probe_url_dedups_generic_api_version_segments() {
        for (base, path, expected) in [
            (
                "https://copilot.tencent.com/v2",
                "/v1/chat/completions",
                "https://copilot.tencent.com/v2/chat/completions",
            ),
            (
                "https://ark.cn-beijing.volces.com/api/v3",
                "/v1/responses",
                "https://ark.cn-beijing.volces.com/api/v3/responses",
            ),
            (
                "https://open.bigmodel.cn/api/coding/paas/v4",
                "/v1/chat/completions",
                "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
            ),
            (
                "https://open.bigmodel.cn/api/anthropic",
                "/v1/messages",
                "https://open.bigmodel.cn/api/anthropic/v1/messages",
            ),
            (
                "https://host.example/v2ray",
                "/v1/chat/completions",
                "https://host.example/v2ray/v1/chat/completions",
            ),
            (
                "http://v2",
                "/v1/chat/completions",
                "http://v2/v1/chat/completions",
            ),
        ] {
            assert_eq!(join_probe_url(base, path), expected, "{base}");
        }
    }
}
