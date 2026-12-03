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

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{AppHandle, Emitter, State};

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
use crate::plugins::PluginManagerState;

/// Plugin spec every custom channel is published under.
pub const CUSTOM_CHANNEL_PLUGIN_SPEC: &str = "builtin:custom-channel";
/// Every custom channel id starts with this prefix.
pub const CUSTOM_CHANNEL_ID_PREFIX: &str = "custom-";

const PROTOCOL_OPENAI_CHAT: &str = "openai-chat";
const PROTOCOL_OPENAI_RESPONSES: &str = "openai-responses";
const PROTOCOL_ANTHROPIC: &str = "anthropic";
const PROTOCOL_GEMINI: &str = "gemini";

const SUPPORTED_PROTOCOLS: &[&str] = &[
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
    #[serde(default)]
    pub models: Vec<CustomChannelModel>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub remark: String,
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
    /// Canonical scheduling strategy of the keys.
    pub key_strategy: String,
    pub models: Vec<CustomChannelModel>,
    pub enabled: bool,
    pub remark: String,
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
    #[serde(default)]
    pub models: Vec<CustomChannelModel>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub remark: Option<String>,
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
    #[serde(default)]
    pub models: Option<Vec<CustomChannelModel>>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub remark: Option<String>,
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
    /// The vendor's own model id, when the record maps the requested model to
    /// a different upstream id.
    pub upstream_model_id: Option<String>,
    pub models: Vec<CustomChannelModel>,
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
}

impl CustomChannelKeyPlan {
    pub fn from_endpoint(endpoint: &CustomChannelEndpoint) -> Self {
        Self {
            provider_id: endpoint.provider_id.clone(),
            key_strategy: endpoint.key_strategy.clone(),
            api_keys: endpoint.api_keys.clone(),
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
pub fn normalize_protocol(protocol: &str) -> Result<&'static str, String> {
    let normalized = protocol.trim().to_ascii_lowercase();
    match normalized.as_str() {
        PROTOCOL_OPENAI_CHAT => Ok(PROTOCOL_OPENAI_CHAT),
        PROTOCOL_OPENAI_RESPONSES => Ok(PROTOCOL_OPENAI_RESPONSES),
        PROTOCOL_ANTHROPIC => Ok(PROTOCOL_ANTHROPIC),
        PROTOCOL_GEMINI => Ok(PROTOCOL_GEMINI),
        other => Err(format!(
            "Unsupported custom channel protocol '{other}'; expected {}",
            SUPPORTED_PROTOCOLS.join(", ")
        )),
    }
}

/// npm package the selected wire protocol runs on.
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
pub fn protocol_ai_protocol(protocol: &str) -> Option<AiProtocol> {
    match normalize_protocol(protocol).ok()? {
        PROTOCOL_OPENAI_CHAT => Some(AiProtocol::OpenAiChat),
        PROTOCOL_OPENAI_RESPONSES => Some(AiProtocol::OpenAiResponses),
        PROTOCOL_ANTHROPIC => Some(AiProtocol::AnthropicMessages),
        PROTOCOL_GEMINI => Some(AiProtocol::GeminiNative),
        _ => None,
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
fn normalize_header_overrides(overrides: Vec<CustomHeaderOverride>) -> Vec<CustomHeaderOverride> {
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
fn normalize_body_overrides(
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
                        && matcher
                            .as_ref()
                            .is_some_and(|matcher| !matcher.path.is_empty())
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
fn normalize_transform_options(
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
        if let Some(Value::String(text)) = body.get("system") {
            let text = text.clone();
            body["system"] = serde_json::json!([{ "type": "text", "text": text }]);
        }
        if let Some(Value::String(text)) = body.get("instructions") {
            let text = text.clone();
            body["instructions"] = serde_json::json!([{ "type": "input_text", "text": text }]);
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

/// Split a dot-separated override path into non-empty segments.
fn split_override_path(path: &str) -> Vec<&str> {
    path.split('.')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect()
}

/// Borrow the object that owns the final path segment, creating missing
/// intermediate objects. Returns `None` when an intermediate is not an object.
fn parent_object_mut<'a>(
    root: &'a mut Value,
    segments: &[&str],
) -> Option<&'a mut Map<String, Value>> {
    let (_, parents) = segments.split_last()?;
    let mut current = root;
    for segment in parents {
        if !current.is_object() {
            return None;
        }
        let object = current.as_object_mut()?;
        current = object
            .entry((*segment).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    current.as_object_mut()
}

/// Read a value (including `null`) at a dot-separated object path.
fn value_at_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let segments = split_override_path(path);
    let mut current = root;
    for segment in segments {
        current = current.get(segment)?;
    }
    Some(current)
}

/// Borrow the value at a dot-separated object path.
fn value_at_path_mut<'a>(root: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    let segments = split_override_path(path);
    let (leaf, parents) = segments.split_last()?;
    let mut current = root;
    for segment in parents {
        current = current.get_mut(*segment)?;
    }
    current.get_mut(*leaf)
}

/// Borrow (or create) the array at a dot-separated object path. A path that
/// already holds a non-array value is left untouched.
fn array_at_path_mut<'a>(root: &'a mut Value, path: &str) -> Option<&'a mut Vec<Value>> {
    let segments = split_override_path(path);
    if segments.is_empty() {
        return None;
    }
    let parent = parent_object_mut(root, &segments)?;
    let leaf = segments[segments.len() - 1];
    parent
        .entry(leaf.to_string())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
}

/// Set a value at a dot-separated object path, creating missing parents.
fn set_value_at_path(root: &mut Value, path: &str, value: Value) {
    let segments = split_override_path(path);
    let Some(&leaf) = segments.last() else {
        return;
    };
    let Some(parent) = parent_object_mut(root, &segments) else {
        return;
    };
    parent.insert(leaf.to_string(), value);
}

/// Whether an array element matches an `array_remove` condition: the string at
/// `match_path` equals `expected` (numbers/booleans compare by their text).
fn matches_remove_condition(element: &Value, match_path: &str, expected: &str) -> bool {
    match value_at_path(element, match_path) {
        Some(Value::String(actual)) => actual == expected,
        Some(Value::Number(actual)) => actual.to_string() == expected,
        Some(Value::Bool(actual)) => actual.to_string() == expected,
        _ => false,
    }
}

/// Apply the channel's body overrides in order to an upstream JSON body.
///
/// Paths are dot-separated object paths (`a.b.c`). Ops that cannot be applied
/// (missing source, non-object parent, non-array target, malformed match) are
/// silently skipped, mirroring the header-override injector.
pub fn apply_custom_body_overrides(overrides: &[CustomBodyOverride], body: &mut Value) {
    for entry in overrides {
        let op = entry.op.trim().to_ascii_lowercase();
        match op.as_str() {
            "set" => {
                set_value_at_path(
                    body,
                    entry.path.trim(),
                    entry.value.clone().unwrap_or(Value::Null),
                );
            }
            "set_if_absent" => {
                let absent = match value_at_path(body, entry.path.trim()) {
                    None | Some(Value::Null) => true,
                    Some(_) => false,
                };
                if absent {
                    set_value_at_path(
                        body,
                        entry.path.trim(),
                        entry.value.clone().unwrap_or(Value::Null),
                    );
                }
            }
            "delete" => {
                let segments = split_override_path(entry.path.trim());
                if let Some(parent) = parent_object_mut(body, &segments) {
                    parent.remove(segments[segments.len() - 1]);
                }
            }
            "rename" | "copy" => {
                let Some(value) = value_at_path(body, entry.from.trim()).cloned() else {
                    continue;
                };
                if op == "rename" {
                    let from_segments = split_override_path(entry.from.trim());
                    if let Some(parent) = parent_object_mut(body, &from_segments) {
                        parent.remove(from_segments[from_segments.len() - 1]);
                    }
                }
                set_value_at_path(body, entry.to.trim(), value);
            }
            "array_append" => {
                if let Some(array) = array_at_path_mut(body, entry.path.trim()) {
                    array.push(entry.value.clone().unwrap_or(Value::Null));
                }
            }
            "array_prepend" => {
                if let Some(array) = array_at_path_mut(body, entry.path.trim()) {
                    array.insert(0, entry.value.clone().unwrap_or(Value::Null));
                }
            }
            "array_insert" => {
                if let Some(array) = array_at_path_mut(body, entry.path.trim()) {
                    let index = entry.index.unwrap_or(array.len()).min(array.len());
                    array.insert(index, entry.value.clone().unwrap_or(Value::Null));
                }
            }
            "array_remove" => {
                let Some(matcher) = entry.r#match.as_ref() else {
                    continue;
                };
                let match_path = matcher.path.trim();
                if match_path.is_empty() {
                    continue;
                }
                let Some(Value::Array(array)) = value_at_path_mut(body, entry.path.trim()) else {
                    continue;
                };
                array.retain(|element| !matches_remove_condition(element, match_path, &matcher.eq));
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

pub fn get_custom_channel_record(
    db: &SqliteDbState,
    id: &str,
) -> Result<Option<CustomChannelRecord>, String> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    db.with_conn(|conn| db_get(conn, table(), id))?
        .map(record_from_value)
        .transpose()
}

fn write_custom_channel(db: &SqliteDbState, record: &CustomChannelRecord) -> Result<(), String> {
    let value = record_to_value(record)?;
    db.with_conn(|conn| db_put(conn, table(), &record.id, &value))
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
        key_strategy: super::credential_schedule::schedule_strategy_or_default(
            &record.key_strategy,
        )
        .to_string(),
        models: record.models.clone(),
        enabled: record.enabled,
        remark: record.remark.clone(),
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
        models: normalize_models(input.models)?,
        enabled: input.enabled.unwrap_or(true),
        remark: input.remark.unwrap_or_default().trim().to_string(),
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
    if let Some(models) = input.models {
        record.models = normalize_models(models)?;
    }
    if let Some(enabled) = input.enabled {
        record.enabled = enabled;
    }
    if let Some(remark) = input.remark {
        record.remark = remark.trim().to_string();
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
    let stored = get_custom_channel_record(db, &id)?
        .ok_or_else(|| format!("Custom channel '{id}' disappeared after write"))?;
    Ok(view_from_record(
        &stored,
        referenced_route_count(db, &stored.id)?,
    ))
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
    let npm = protocol_npm(&record.protocol).ok_or_else(|| {
        format!(
            "自定义渠道 '{}' 使用了不支持的协议 '{}'",
            record.id, record.protocol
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

/// Resolve one custom channel into the native endpoint the gateway sends to.
pub fn resolve_custom_channel_endpoint(
    db: &SqliteDbState,
    provider_id: &str,
    requested_model: &str,
) -> Result<CustomChannelEndpoint, String> {
    let id = provider_id.trim();
    let record = get_custom_channel_record(db, id)?
        .ok_or_else(|| format!("Custom channel '{id}' was not found"))?;
    if !record.enabled {
        return Err(format!("Custom channel '{id}' is disabled"));
    }
    let target_protocol = protocol_ai_protocol(&record.protocol).ok_or_else(|| {
        format!(
            "Custom channel '{}' has unsupported protocol '{}'",
            record.id, record.protocol
        )
    })?;
    let npm = protocol_npm(&record.protocol).ok_or_else(|| {
        format!(
            "Custom channel '{}' has unsupported protocol '{}'",
            record.id, record.protocol
        )
    })?;
    let model = find_channel_model(&record.models, requested_model);
    let upstream_model_id = model.and_then(|model| {
        let api_id = model.api_id.trim();
        (!api_id.is_empty() && api_id != model.id).then(|| api_id.to_string())
    });
    let api_keys = record.active_api_keys();
    Ok(CustomChannelEndpoint {
        provider_id: record.id.clone(),
        provider_name: if record.name.trim().is_empty() {
            record.id.clone()
        } else {
            record.name.clone()
        },
        base_url: record.base_url.clone(),
        api_key: api_keys.first().cloned().unwrap_or_default(),
        api_keys,
        key_strategy: super::credential_schedule::schedule_strategy_or_default(
            &record.key_strategy,
        )
        .to_string(),
        header_overrides: record.header_overrides.clone(),
        body_overrides: record.body_overrides.clone(),
        transform_options: record.transform_options.clone(),
        protocol: record.protocol.clone(),
        target_protocol,
        npm: npm.to_string(),
        upstream_model_id,
        models: record.models.clone(),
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
    fallback_protocol: AiProtocol,
) -> Result<ChannelEndpoint, String> {
    if is_custom_provider(provider_id, plugin_spec) {
        return Ok(ChannelEndpoint::DirectHttp(
            resolve_custom_channel_endpoint(db, provider_id, requested_model)?,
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
    base_url: String,
    protocol: String,
    api_key: Option<String>,
    header_overrides: Vec<CustomHeaderOverride>,
    body_overrides: Vec<CustomBodyOverride>,
    transform_options: CustomTransformOptions,
    models: Vec<CustomChannelModel>,
}

/// Convert a flattened `set`-header map into the JSON object shape the shared
/// model-discovery / connectivity requests accept.
fn header_overrides_as_json(headers: Option<HashMap<String, String>>) -> Option<Value> {
    headers.map(|headers| {
        Value::Object(
            headers
                .into_iter()
                .map(|(name, value)| (name, Value::String(value)))
                .collect(),
        )
    })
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
        base_url,
        protocol,
        api_key,
        header_overrides,
        body_overrides,
        transform_options,
        models: record.map(|record| record.models).unwrap_or_default(),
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
    models_api::fetch_provider_models_with_db(
        db,
        FetchModelsRequest {
            provider_id: None,
            base_url: channel_api_base_url(&channel.protocol, &channel.base_url),
            api_key: channel.api_key.clone(),
            headers: header_overrides_as_json(effective_set_headers(&channel.header_overrides)),
            api_type,
            sdk_type: sdk_type.map(str::to_string),
            custom_url: None,
            config_value_mode: None,
        },
    )
    .await
}

pub async fn test_custom_channel_model(
    db: &SqliteDbState,
    input: TestCustomChannelModelInput,
) -> Result<CustomChannelModelTestResult, String> {
    let model_id = input.model_id.trim().to_string();
    if model_id.is_empty() {
        return Err("Model id cannot be empty".to_string());
    }
    let channel = resolve_channel_input(
        db,
        input.id.as_deref(),
        input.base_url.as_deref(),
        input.protocol.as_deref(),
        input.api_key.as_deref(),
    )?;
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

    let client = http_client::client_with_timeout(db, 30).await?;
    let target_protocol = protocol_ai_protocol(&channel.protocol).unwrap_or(AiProtocol::OpenAiChat);
    let request = ConnectivityTestRequest {
        npm: npm.to_string(),
        api_format: Some(api_format),
        provider_id: channel.id.clone(),
        base_url: channel_api_base_url(&channel.protocol, &channel.base_url),
        api_key: channel.api_key.filter(|key| !key.trim().is_empty()),
        reasoning_effort: None,
        headers: header_overrides_as_json(effective_set_headers(&channel.header_overrides)),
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
    let result = models_api::run_connectivity_test_for_model_with_body_transform(
        &client,
        &request,
        &test_model_id,
        Some(&body_transform),
    )
    .await;
    Ok(CustomChannelModelTestResult {
        model_id,
        success: result.status == "success",
        latency_ms: result.total_ms,
        error: result.error_message,
    })
}

// ---- Tauri commands ---------------------------------------------------------

#[tauri::command]
pub fn plugins_list_custom_channels(
    db: State<'_, SqliteDbState>,
) -> Result<Vec<CustomChannelView>, String> {
    list_custom_channel_views(db.inner())
}

#[tauri::command]
pub fn plugins_create_custom_channel<R: tauri::Runtime>(
    app: AppHandle<R>,
    db: State<'_, SqliteDbState>,
    input: CustomChannelCreateInput,
) -> Result<CustomChannelView, String> {
    let view = create_custom_channel(db.inner(), input)?;
    let _ = app.emit("config-changed", "window");
    Ok(view)
}

#[tauri::command]
pub fn plugins_update_custom_channel<R: tauri::Runtime>(
    app: AppHandle<R>,
    db: State<'_, SqliteDbState>,
    input: CustomChannelUpdateInput,
) -> Result<CustomChannelView, String> {
    let view = update_custom_channel(db.inner(), input)?;
    let _ = app.emit("config-changed", "window");
    Ok(view)
}

#[tauri::command]
pub fn plugins_delete_custom_channel<R: tauri::Runtime>(
    app: AppHandle<R>,
    db: State<'_, SqliteDbState>,
    id: String,
) -> Result<DeleteCustomChannelResult, String> {
    let result = delete_custom_channel(db.inner(), &id)?;
    let _ = app.emit("config-changed", "window");
    Ok(result)
}

#[tauri::command]
pub async fn plugins_fetch_custom_channel_models(
    db: State<'_, SqliteDbState>,
    input: FetchCustomChannelModelsInput,
) -> Result<FetchModelsResponse, String> {
    fetch_custom_channel_models(db.inner(), input).await
}

#[tauri::command]
pub async fn plugins_test_custom_channel_model(
    db: State<'_, SqliteDbState>,
    input: TestCustomChannelModelInput,
) -> Result<CustomChannelModelTestResult, String> {
    test_custom_channel_model(db.inner(), input).await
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
            models: None,
            enabled: None,
            remark: None,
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
            models: vec![],
            enabled: None,
            remark: None,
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

        let endpoint = resolve_custom_channel_endpoint(&db, &view.id, "anything").expect("resolve");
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
        let endpoint = resolve_custom_channel_endpoint(&db, &view.id, "m").unwrap();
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
            responses["instructions"],
            serde_json::json!([{ "type": "input_text", "text": "be nice" }])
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
            "generationConfig": {"thinkingConfig": {"thinkingLevel": "high"}},
            "systemInstruction": {"parts": [{"text": "sys"}]}
        });
        apply_custom_transform_options(&options, AiProtocol::GeminiNative, &mut gemini);
        assert_eq!(
            gemini["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "low"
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
            resolve_custom_channel_endpoint(&db, &view.id, "public-model").expect("resolve");
        assert_eq!(endpoint.provider_id, view.id);
        assert_eq!(endpoint.provider_name, "Anthropic Channel");
        assert_eq!(endpoint.base_url, "https://api.example.com");
        assert_eq!(endpoint.api_key, "sk-test-1234567890");
        assert_eq!(endpoint.target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(endpoint.npm, "@ai-sdk/anthropic");
        assert_eq!(endpoint.upstream_model_id.as_deref(), Some("vendor-model"));

        let by_api_id =
            resolve_custom_channel_endpoint(&db, &view.id, "vendor-model").expect("by api id");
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
            resolve_custom_channel_endpoint(&db, &view.id, "public-model")
                .unwrap_err()
                .contains("disabled")
        );
        assert!(resolve_custom_channel_endpoint(&db, "custom-missing", "m")
            .unwrap_err()
            .contains("not found"));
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

    fn spawn_mock_json_server(
        status_line: &'static str,
        body: &'static str,
    ) -> (String, std::sync::Arc<std::sync::Mutex<String>>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("mock address");
        let captured = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let sink = captured.clone();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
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
            *sink.lock().unwrap() = String::from_utf8_lossy(&request).to_string();
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (format!("http://{addr}"), captured)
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
            request_lower.contains("authorization: bearer sk-active-2222"),
            "disabled keys must not authorize probes: {request}"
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
            .contains("authorization: bearer sk-test-1234567890"));
        let body = request.split("\r\n\r\n").nth(1).expect("request body");
        let sent: Value = serde_json::from_str(body).expect("request json");
        assert_eq!(sent["model"], "vendor-model");
    }
}
