//! Built-in model router (`model-router`).
//!
//! A model route maps one public model id onto an ordered set of plugin
//! channels (`provider_id` + `target_model`). CLIs point at
//! `http://<host>:<port>/plugin/model-router/v1`, fetch the enabled route list
//! as a model catalog, and every inference request is expanded here into the
//! route's channel chain: sticky session preference first, then priority
//! layers ordered by the configured load-balancer strategy, with failures
//! falling through to the next channel.
//!
//! Routes live in the existing `plugin_entity` table under the
//! [`PluginEntityKind::ModelRoute`] kind; there is no new physical table and
//! no migration. The runtime selection state (sticky cache, recent attempts,
//! smooth weighted round-robin cursors) is in-memory only.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::host::State;

use crate::db::helpers::{db_delete, db_get, db_list, db_patch_fields, db_put};
use crate::db::schema::{DbTable, OrderDirection, OrderField, OrderSpec, PluginEntityKind};
use crate::db::SqliteDbState;

use super::gateway_bridge::{PluginModelInfo, PluginProviderRow};
use super::model_router_conditions::normalize_target_when;
use super::store;
use super::types::PluginSettings;
use super::PluginManagerState;

pub use super::model_router_conditions::{
    matches_target_when, route_has_enabled_conditions, ModelRouteCondition, ModelRouteEvalContext,
    ModelRouteTargetWhen,
};

/// Provider id the built-in router is published under.
pub const MODEL_ROUTER_PROVIDER_ID: &str = "model-router";
/// Plugin spec the router is published under (built-in, not installed).
pub const MODEL_ROUTER_PLUGIN_SPEC: &str = "builtin:model-router";
/// Display name shown in CLI provider lists.
pub const MODEL_ROUTER_DISPLAY_NAME: &str = "模型路由";
/// npm package the router's virtual models run on.
const MODEL_ROUTER_MODEL_NPM: &str = "@ai-sdk/openai-compatible";

const DEFAULT_TARGET_WEIGHT: u32 = 100;
const MIN_TARGET_WEIGHT: u32 = 1;
const MAX_TARGET_WEIGHT: u32 = 1000;
const DEFAULT_STICKY_TTL_SECS: u64 = 1800;
const MIN_STICKY_TTL_SECS: u64 = 60;
const MAX_STICKY_TTL_SECS: u64 = 86_400;

const LOAD_BALANCER_STRATEGIES: &[&str] = &["adaptive", "weighted_round_robin", "failover"];
const ROUTE_LOAD_BALANCER_STRATEGIES: &[&str] =
    &["default", "adaptive", "weighted_round_robin", "failover"];
const STICKY_MODES: &[&str] = &[
    "disabled",
    "prefer_previous_channel",
    "prefer_previous_within_priority",
];
const ROUTE_STICKY_MODES: &[&str] = &[
    "default",
    "disabled",
    "prefer_previous_channel",
    "prefer_previous_within_priority",
];
const POLICY_INHERIT: &str = "default";
const MODEL_ROUTE_TYPES: &[&str] = &[
    "chat",
    "embedding",
    "rerank",
    "image",
    "video",
    "audio",
    "systemone",
    "decisions",
];
const DEFAULT_MODEL_TYPE: &str = "chat";
const ALLOWED_INPUT_MODALITIES: &[&str] = &["text", "image", "audio", "video", "pdf"];
const ALLOWED_OUTPUT_MODALITIES: &[&str] = &["text", "image", "audio", "video"];
/// Canonical ordering matches the row order the UI offers. `ultra` is not
/// user-selectable here; only the Codex writer's own catalogue knows it.
pub(crate) const ALLOWED_REASONING_EFFORTS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Sticky cache capacity; expired entries are purged first, then the entry
/// that expires soonest is evicted.
const STICKY_CAPACITY: usize = 2048;
/// Sliding window shared by the adaptive strategy's attempt counter and the
/// error-aware failure decay.
const ADAPTIVE_WINDOW: Duration = Duration::from_secs(300);
const ERROR_AWARE_BASE_SCORE: f64 = 200.0;
const ERROR_AWARE_FAILURE_PENALTY: f64 = 30.0;
const ERROR_AWARE_LAST_FAILURE_PENALTY: f64 = 40.0;
const WEIGHT_ROUND_ROBIN_SCALE: f64 = 150.0;
/// Maximum adaptive score penalty for a channel whose rate limit is fully
/// loaded (`load_ratio == 1.0`). Coordinated with `ERROR_AWARE_BASE_SCORE` so
/// a loaded channel still loses to an idle one of the same weight.
const RATE_LIMIT_LOAD_PENALTY: f64 = 100.0;
/// Additional adaptive score penalty for a concurrency-busy channel, scaled by
/// queue depth (`1 - 1 / (1 + waiting)`): shallower queues keep a higher score
/// so a busy layer prefers the channel that will free up soonest.
const RATE_LIMIT_QUEUE_WAITING_PENALTY: f64 = 50.0;
/// Routing tiers ordered from most to least preferred. The tier is also part of
/// the smooth weighted round-robin key so busy/cooling/exhausted layers never
/// disturb the ready layer's cursor.
const ROUTE_TIER_READY: u8 = 0;
const ROUTE_TIER_BUSY: u8 = 1;
const ROUTE_TIER_COOLING: u8 = 2;
const ROUTE_TIER_EXHAUSTED: u8 = 3;

fn default_target_weight() -> u32 {
    DEFAULT_TARGET_WEIGHT
}

fn default_true() -> bool {
    true
}

fn default_policy_inherit() -> String {
    POLICY_INHERIT.to_string()
}

fn default_model_type() -> String {
    DEFAULT_MODEL_TYPE.to_string()
}

/// Whether a CLI provider id / plugin spec denotes the built-in router.
pub fn is_model_router_provider(provider_id: &str, plugin_spec: Option<&str>) -> bool {
    provider_id.trim() == MODEL_ROUTER_PROVIDER_ID
        || plugin_spec.is_some_and(|spec| spec.trim() == MODEL_ROUTER_PLUGIN_SPEC)
}

// ---- DTOs -------------------------------------------------------------------

/// One channel a route may route to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteTarget {
    pub id: String,
    #[serde(default)]
    pub plugin_spec: String,
    pub provider_id: String,
    pub target_model: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_target_weight")]
    pub weight: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional condition tree evaluated against the inbound request. `None`
    /// and disabled trees always match, so older records keep routing exactly
    /// as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<ModelRouteTargetWhen>,
}

/// Resolved per-million token prices for one model id, in USD.
///
/// Prices always come from the gateway's `model_pricing` table; this DTO only
/// adds which row matched so the editor can explain a prefix/alias hit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouteResolvedPricing {
    pub matched_model_id: String,
    /// `"exact"` or `"fallback"`.
    pub match_kind: String,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// Capability metadata shown on the model-center card.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouteCard {
    #[serde(default)]
    pub context_limit: Option<u64>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub tool_call: bool,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub temperature: bool,
    #[serde(default)]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub output_modalities: Vec<String>,
    /// Thinking / reasoning effort levels the model accepts. When non-empty the
    /// CLI integration projects exactly these levels into each CLI's own
    /// reasoning configuration; older records deserialize as empty.
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
}

impl PluginModelRouteCard {
    /// Whether every capability field is still at its deserialized default,
    /// meaning the card was never edited after channel import. Preset data must
    /// fill capabilities for such a card instead of its `false` defaults masking
    /// them.
    pub fn is_unconfigured(&self) -> bool {
        self.context_limit.is_none()
            && self.max_output_tokens.is_none()
            && !self.tool_call
            && !self.vision
            && !self.reasoning
            && !self.temperature
            && self.input_modalities.is_empty()
            && self.output_modalities.is_empty()
            && self.reasoning_efforts.is_empty()
    }
}

/// One enabled model-router route as an agent gateway catalog entry: the
/// published model info plus the route card's thinking semantics. Agent
/// gateway catalogs use these fields to expand effort variants without reading
/// the provider's static model snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnabledModelRouteCatalogEntry {
    pub info: PluginModelInfo,
    pub reasoning_efforts: Vec<String>,
    pub supports_thinking: bool,
}

/// One persisted model route.
///
/// The card fields are additive JSON payload fields on the existing
/// `plugin_entity` row; older records deserialize with the documented
/// defaults, so no migration is needed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouteRecord {
    pub id: String,
    pub model_id: String,
    #[serde(default)]
    pub developer: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default = "default_model_type")]
    pub model_type: String,
    #[serde(default)]
    pub remark: String,
    #[serde(default)]
    pub model_card: PluginModelRouteCard,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_policy_inherit")]
    pub load_balancer_strategy: String,
    #[serde(default = "default_policy_inherit")]
    pub sticky_mode: String,
    #[serde(default)]
    pub targets: Vec<ModelRouteTarget>,
    #[serde(default)]
    pub sort_order: Option<i64>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

/// One target of an upsert request. Absent fields keep their defaults.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteTargetInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub plugin_spec: Option<String>,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub target_model: String,
    #[serde(default)]
    pub priority: Option<i32>,
    #[serde(default)]
    pub weight: Option<u32>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<ModelRouteTargetWhen>,
}

/// Create-or-update payload for one route.
///
/// On update every absent field keeps its stored value, so the "model info"
/// and "channel targets" dialogs can each send only the fields they own.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouteUpsertInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub developer: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub remark: Option<String>,
    #[serde(default)]
    pub model_card: Option<PluginModelRouteCard>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub load_balancer_strategy: Option<String>,
    #[serde(default)]
    pub sticky_mode: Option<String>,
    #[serde(default)]
    pub targets: Option<Vec<ModelRouteTargetInput>>,
}

/// One route entry from a bulk import.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouteImportItem {
    pub model_id: String,
    #[serde(default)]
    pub developer: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub plugin_spec: Option<String>,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub target_model: String,
    #[serde(default)]
    pub priority: Option<i32>,
    #[serde(default)]
    pub weight: Option<u32>,
    #[serde(default)]
    pub when: Option<ModelRouteTargetWhen>,
}

/// Summary of one bulk import plus the resulting route list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouteImportResult {
    pub created: usize,
    pub updated: usize,
    pub skipped: usize,
    pub routes: Vec<PluginModelRouteRecord>,
}

/// Model router policy plus the endpoint a CLI should be pointed at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouterSettings {
    pub load_balancer_strategy: String,
    pub sticky_mode: String,
    pub sticky_ttl_secs: u64,
    /// Whether the short root paths (`/v1`, `/v1beta`, `/mcp`) serve the
    /// model router and the plugin tools MCP server.
    #[serde(default)]
    pub root_compat_enabled: bool,
    pub endpoint_url: String,
    pub gateway_running: bool,
}

/// Editable part of [`PluginModelRouterSettings`].
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouterSettingsInput {
    pub load_balancer_strategy: String,
    pub sticky_mode: String,
    pub sticky_ttl_secs: u64,
    /// `None` keeps the stored root-compat switch unchanged.
    #[serde(default)]
    pub root_compat_enabled: Option<bool>,
}

/// One route target a sticky session may be rebound to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouterStickyRebindCandidate {
    pub target_id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub target_model: String,
    pub priority: i32,
    pub weight: u32,
    pub cooling: bool,
    pub rate_limit_exhausted: bool,
}

/// One live sticky-session binding as the management UI sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouterStickySessionView {
    pub session_key: String,
    pub session_source: String,
    pub model_id: String,
    pub model_display_name: String,
    pub route_id: Option<String>,
    pub effective_sticky_mode: String,
    pub target_id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub target_model: String,
    pub account_key: Option<String>,
    pub account_display_name: Option<String>,
    pub api_key_id: Option<String>,
    pub api_key_name: Option<String>,
    pub hit_count: u64,
    pub last_used_at: i64,
    pub remaining_secs: u64,
    pub rebind_candidates: Vec<ModelRouterStickyRebindCandidate>,
}

/// Snapshot of every live model-router sticky session (optionally one model).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelRouterStickySnapshot {
    pub sticky_mode: String,
    pub sticky_ttl_secs: u64,
    pub total_count: usize,
    pub sessions: Vec<ModelRouterStickySessionView>,
}

/// Rebind one sticky session to another target of the same route.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouterStickyRebindInput {
    pub session_key: String,
    pub model_id: String,
    pub target_id: String,
}

/// Identify one sticky session of a route.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouterStickySessionKeyInput {
    pub session_key: String,
    pub model_id: String,
}

// ---- storage ----------------------------------------------------------------

fn table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::ModelRoute)
}

fn record_to_value(record: &PluginModelRouteRecord) -> Result<Value, String> {
    let mut value = serde_json::to_value(record)
        .map_err(|error| format!("Failed to serialize model route: {error}"))?;
    if let Some(object) = value.as_object_mut() {
        // The row columns own these; keeping stale copies in the payload would
        // freeze `updated_at` and let a write reuse an old creation time.
        object.remove("id");
        object.remove("createdAt");
        object.remove("updatedAt");
    }
    Ok(value)
}

fn record_from_value(value: Value) -> Result<PluginModelRouteRecord, String> {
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
    let mut record: PluginModelRouteRecord = serde_json::from_value(value)
        .map_err(|error| format!("Failed to decode model route: {error}"))?;
    record.created_at = created_at;
    record.updated_at = updated_at;
    Ok(record)
}

pub fn list_model_routes(db: &SqliteDbState) -> Result<Vec<PluginModelRouteRecord>, String> {
    let order = OrderSpec::single(OrderField::created_at(OrderDirection::Asc));
    let values = db.with_conn(|conn| db_list(conn, table(), Some(&order)))?;
    let mut records = values
        .into_iter()
        .map(record_from_value)
        .collect::<Result<Vec<_>, _>>()?;
    // Explicit `sortOrder` first, creation order for rows the user never
    // reordered. `sort_by_key` is stable, so equal values keep query order.
    records.sort_by_key(|record| {
        (
            record.sort_order.is_none(),
            record.sort_order.unwrap_or(i64::MAX),
        )
    });
    Ok(records)
}

pub fn get_model_route(
    db: &SqliteDbState,
    id: &str,
) -> Result<Option<PluginModelRouteRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, table(), id))?;
    value.map(record_from_value).transpose()
}

/// The enabled or disabled route serving one public model id.
pub fn get_model_route_by_model_id(
    db: &SqliteDbState,
    model_id: &str,
) -> Result<Option<PluginModelRouteRecord>, String> {
    let model_id = model_id.trim();
    if model_id.is_empty() {
        return Ok(None);
    }
    Ok(list_model_routes(db)?
        .into_iter()
        .find(|route| route.model_id.trim() == model_id))
}

fn write_model_route(db: &SqliteDbState, record: &PluginModelRouteRecord) -> Result<(), String> {
    let value = record_to_value(record)?;
    db.with_conn(|conn| db_put(conn, table(), &record.id, &value))
}

/// A middleware strategy ID `<short plugin name>/<strategy name>`, matching
/// the routing key shape `middleware_rt` registers.
fn is_custom_strategy_id(value: &str) -> bool {
    let Some((prefix, name)) = value.split_once('/') else {
        return false;
    };
    if prefix.is_empty()
        || name.is_empty()
        || name.contains('/')
        || !prefix
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return false;
    }
    let mut name_chars = name.chars();
    match name_chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    name_chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

fn normalize_route_strategy(value: Option<&str>) -> Result<String, String> {
    let trimmed = value.unwrap_or_default().trim();
    if trimmed.is_empty() {
        return Ok(POLICY_INHERIT.to_string());
    }
    let lowered = trimmed.to_ascii_lowercase();
    if ROUTE_LOAD_BALANCER_STRATEGIES.contains(&lowered.as_str()) {
        return Ok(lowered);
    }
    if is_custom_strategy_id(trimmed) {
        return Ok(trimmed.to_string());
    }
    Err(format!(
        "Invalid model route load balancer strategy '{lowered}'; expected default, adaptive, weighted_round_robin, failover or a middleware strategy id like '<plugin>/<name>'"
    ))
}

fn normalize_route_sticky_mode(value: Option<&str>) -> Result<String, String> {
    let trimmed = value.unwrap_or_default().trim().to_ascii_lowercase();
    let value = if trimmed.is_empty() {
        POLICY_INHERIT.to_string()
    } else {
        trimmed
    };
    if ROUTE_STICKY_MODES.contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(format!(
            "Invalid model route sticky mode '{value}'; expected default, disabled, prefer_previous_channel or prefer_previous_within_priority"
        ))
    }
}

fn normalize_model_type(value: &str) -> Result<String, String> {
    let trimmed = value.trim().to_ascii_lowercase();
    let value = if trimmed.is_empty() {
        DEFAULT_MODEL_TYPE
    } else {
        match trimmed.as_str() {
            "system_one" => "systemone",
            "image_generation" => "image",
            "video_generation" => "video",
            other => other,
        }
    };
    if MODEL_ROUTE_TYPES.contains(&value) {
        Ok(value.to_string())
    } else {
        Err(format!(
            "Invalid model route model type '{value}'; expected chat, embedding, rerank, image, video, audio, systemone or decisions"
        ))
    }
}

fn normalize_modalities(values: Vec<String>, allowed: &[&str]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for value in values {
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty() || !allowed.contains(&value.as_str()) {
            continue;
        }
        if seen.insert(value.clone()) {
            normalized.push(value);
        }
    }
    normalized
}

fn normalize_model_card(mut card: PluginModelRouteCard) -> PluginModelRouteCard {
    // `0` is how form inputs spell "not set"; keep it out of the stored card.
    card.context_limit = card.context_limit.filter(|limit| *limit > 0);
    card.max_output_tokens = card.max_output_tokens.filter(|limit| *limit > 0);
    card.input_modalities = normalize_modalities(card.input_modalities, ALLOWED_INPUT_MODALITIES);
    card.output_modalities =
        normalize_modalities(card.output_modalities, ALLOWED_OUTPUT_MODALITIES);
    // Same trim / lowercase / allowed-value / first-seen dedupe as modalities.
    card.reasoning_efforts =
        normalize_modalities(card.reasoning_efforts, ALLOWED_REASONING_EFFORTS);
    card
}

/// Keep only finite non-negative prices. `0.0` is a real (free) price and must
/// survive; `-0.0` is normalized to its positive zero.
fn normalize_route_price(value: f64) -> Option<f64> {
    value
        .is_finite()
        .then_some(value)
        .filter(|price| *price >= 0.0)
        .map(|price| if price == 0.0 { 0.0 } else { price })
}

/// Resolve the pricing table's per-million prices for one model id, plus the
/// matched row's context tiers, from one pricing lookup.
pub fn resolve_model_route_cost_with_tiers(
    db: &SqliteDbState,
    model_id: &str,
) -> Result<
    Option<(
        PluginModelRouteResolvedPricing,
        Vec<crate::coding::proxy_gateway::types::ModelPricingContextTier>,
    )>,
    String,
> {
    let Some(lookup) =
        crate::coding::proxy_gateway::usage_stats::find_model_pricing_lookup(db, model_id)?
    else {
        return Ok(None);
    };
    let input = normalize_route_price(lookup.input);
    let output = normalize_route_price(lookup.output);
    let cache_read = normalize_route_price(lookup.cache_read);
    let cache_write = normalize_route_price(lookup.cache_write);
    if input.is_none() && output.is_none() && cache_read.is_none() && cache_write.is_none() {
        return Ok(None);
    }
    Ok(Some((
        PluginModelRouteResolvedPricing {
            matched_model_id: lookup.matched_model_id,
            match_kind: lookup.match_kind.as_str().to_string(),
            input: input.unwrap_or(0.0),
            output: output.unwrap_or(0.0),
            cache_read: cache_read.unwrap_or(0.0),
            cache_write: cache_write.unwrap_or(0.0),
        },
        lookup.context_tiers,
    )))
}

/// Resolve the pricing table's per-million prices for one model id.
///
/// Reuses the gateway's single pricing matcher and reports the matched row and
/// match kind. An empty id, an unpriced model, or prices that are all invalid
/// yield `None`; a single unusable field falls back to `0.0` so one corrupt
/// cell cannot hide the other three.
pub fn resolve_model_route_cost(
    db: &SqliteDbState,
    model_id: &str,
) -> Result<Option<PluginModelRouteResolvedPricing>, String> {
    Ok(resolve_model_route_cost_with_tiers(db, model_id)?.map(|(pricing, _)| pricing))
}

fn build_route_targets(
    targets: Vec<ModelRouteTargetInput>,
) -> Result<Vec<ModelRouteTarget>, String> {
    let mut seen_target_ids: HashSet<String> = HashSet::new();
    let mut built = Vec::with_capacity(targets.len());
    for target in targets {
        let provider_id = target.provider_id.trim().to_string();
        if provider_id.is_empty() {
            return Err("Model route target provider_id cannot be empty".to_string());
        }
        if provider_id == MODEL_ROUTER_PROVIDER_ID {
            return Err("Model route targets cannot point at the model router itself".to_string());
        }
        let target_model = target.target_model.trim().to_string();
        if target_model.is_empty() {
            return Err("Model route target target_model cannot be empty".to_string());
        }
        let target_id = target
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .filter(|id| seen_target_ids.insert(id.clone()))
            .unwrap_or_else(|| {
                let id = uuid::Uuid::new_v4().to_string();
                seen_target_ids.insert(id.clone());
                id
            });
        built.push(ModelRouteTarget {
            id: target_id,
            plugin_spec: target.plugin_spec.unwrap_or_default().trim().to_string(),
            provider_id,
            target_model,
            priority: target.priority.unwrap_or(0),
            weight: target
                .weight
                .unwrap_or(DEFAULT_TARGET_WEIGHT)
                .clamp(MIN_TARGET_WEIGHT, MAX_TARGET_WEIGHT),
            enabled: target.enabled.unwrap_or(true),
            when: normalize_target_when(target.when)?,
        });
    }
    Ok(built)
}

fn build_route_record(
    input: PluginModelRouteUpsertInput,
    existing: Option<&PluginModelRouteRecord>,
    routes: &[PluginModelRouteRecord],
) -> Result<PluginModelRouteRecord, String> {
    let model_id = input.model_id.trim().to_string();
    if model_id.is_empty() {
        return Err("Model route model_id cannot be empty".to_string());
    }
    if model_id.chars().any(char::is_control) {
        return Err("Model route model_id cannot contain control characters".to_string());
    }
    let record_id = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .or_else(|| existing.map(|record| record.id.clone()))
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if routes
        .iter()
        .any(|route| route.id != record_id && route.model_id.trim() == model_id)
    {
        return Err(format!("Model route '{model_id}' already exists"));
    }

    let developer = match input.developer {
        Some(value) => {
            let value = value.trim().to_string();
            if value.chars().any(char::is_control) {
                return Err("Model route developer cannot contain control characters".to_string());
            }
            value
        }
        None => existing
            .map(|record| record.developer.clone())
            .unwrap_or_default(),
    };
    let display_name = match input.display_name {
        Some(value) => value.trim().to_string(),
        None => existing
            .map(|record| record.display_name.clone())
            .unwrap_or_default(),
    };
    let model_type = match input.model_type {
        Some(value) => normalize_model_type(&value)?,
        None => existing
            .map(|record| record.model_type.clone())
            .unwrap_or_else(default_model_type),
    };
    let remark = match input.remark {
        Some(value) => value.trim().to_string(),
        None => existing
            .map(|record| record.remark.clone())
            .unwrap_or_default(),
    };
    let model_card = match input.model_card {
        Some(card) => normalize_model_card(card),
        None => existing
            .map(|record| record.model_card.clone())
            .unwrap_or_default(),
    };
    let enabled = match input.enabled {
        Some(value) => value,
        None => existing.map(|record| record.enabled).unwrap_or(true),
    };
    let load_balancer_strategy = match input.load_balancer_strategy.as_deref() {
        Some(value) => normalize_route_strategy(Some(value))?,
        None => existing
            .map(|record| record.load_balancer_strategy.clone())
            .unwrap_or_else(default_policy_inherit),
    };
    let sticky_mode = match input.sticky_mode.as_deref() {
        Some(value) => normalize_route_sticky_mode(Some(value))?,
        None => existing
            .map(|record| record.sticky_mode.clone())
            .unwrap_or_else(default_policy_inherit),
    };
    // `None` keeps the stored channel chain; `Some(vec![])` deliberately
    // clears it (a route without targets is a valid, not-yet-configured
    // model).
    let targets = match input.targets {
        Some(targets) => build_route_targets(targets)?,
        None => existing
            .map(|record| record.targets.clone())
            .unwrap_or_default(),
    };

    Ok(PluginModelRouteRecord {
        id: record_id,
        model_id,
        developer,
        display_name,
        model_type,
        remark,
        model_card,
        enabled,
        load_balancer_strategy,
        sticky_mode,
        targets,
        sort_order: existing.and_then(|record| record.sort_order),
        created_at: String::new(),
        updated_at: String::new(),
    })
}

pub fn upsert_model_route(
    db: &SqliteDbState,
    input: PluginModelRouteUpsertInput,
) -> Result<PluginModelRouteRecord, String> {
    let routes = list_model_routes(db)?;
    let existing = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(|id| routes.iter().find(|route| route.id == id).cloned());
    let record = build_route_record(input, existing.as_ref(), &routes)?;
    write_model_route(db, &record)?;
    get_model_route(db, &record.id)?
        .ok_or_else(|| format!("Model route '{}' disappeared after write", record.id))
}

pub fn delete_model_route(db: &SqliteDbState, id: &str) -> Result<bool, String> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(false);
    }
    db.with_conn(|conn| db_delete(conn, table(), id))
}

pub fn set_model_route_enabled(
    db: &SqliteDbState,
    id: &str,
    enabled: bool,
) -> Result<PluginModelRouteRecord, String> {
    let id = id.trim();
    let patched = db.with_conn(|conn| {
        db_patch_fields(conn, table(), id, &[("enabled", Value::Bool(enabled))])
    })?;
    patched
        .map(record_from_value)
        .transpose()?
        .ok_or_else(|| format!("Model route '{id}' was not found"))
}

/// Replace one target's condition tree.
///
/// The tree is validated and normalized with the same rules the upsert path
/// uses, so the Control API and CLI can reuse this without duplicating logic.
pub fn set_model_route_target_when(
    db: &SqliteDbState,
    route_id: &str,
    target_id: &str,
    when: Option<ModelRouteTargetWhen>,
) -> Result<PluginModelRouteRecord, String> {
    let route_id = route_id.trim();
    if route_id.is_empty() {
        return Err("Model route id cannot be empty".to_string());
    }
    let mut record = get_model_route(db, route_id)?
        .ok_or_else(|| format!("Model route '{route_id}' was not found"))?;
    let target_id = target_id.trim();
    if target_id.is_empty() {
        return Err("Model route target id cannot be empty".to_string());
    }
    let target = record
        .targets
        .iter_mut()
        .find(|target| target.id.trim() == target_id)
        .ok_or_else(|| format!("Model route target '{target_id}' was not found"))?;
    target.when = normalize_target_when(when)?;
    write_model_route(db, &record)?;
    get_model_route(db, &record.id)?
        .ok_or_else(|| format!("Model route '{}' disappeared after write", record.id))
}

/// Merge a bulk import into the stored routes.
///
/// Items whose `model_id` already exists are skipped unless `merge_existing`
/// is set (then a missing `(provider_id, target_model)` pair is appended).
/// Multiple items for the same new `model_id` in one batch merge into a single
/// new route.
pub fn import_model_routes(
    db: &SqliteDbState,
    items: &[PluginModelRouteImportItem],
    merge_existing: bool,
) -> Result<PluginModelRouteImportResult, String> {
    let mut routes = list_model_routes(db)?;
    let mut created = 0_usize;
    let mut updated = 0_usize;
    let mut skipped = 0_usize;
    // Routes added by this batch merge their own later items without needing
    // `merge_existing`; only routes that already existed before the batch are
    // subject to the skip rule.
    let mut created_in_batch: HashSet<String> = HashSet::new();

    for item in items {
        let model_id = item.model_id.trim();
        let provider_id = item.provider_id.trim();
        let target_model = item.target_model.trim();
        if model_id.is_empty()
            || provider_id.is_empty()
            || target_model.is_empty()
            || provider_id == MODEL_ROUTER_PROVIDER_ID
            || model_id.chars().any(char::is_control)
        {
            skipped += 1;
            continue;
        }
        // An import item with an invalid condition tree is skipped exactly
        // like any other malformed item; it never aborts the whole batch.
        let Ok(when) = normalize_target_when(item.when.clone()) else {
            skipped += 1;
            continue;
        };
        let target = ModelRouteTarget {
            id: uuid::Uuid::new_v4().to_string(),
            plugin_spec: item
                .plugin_spec
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .to_string(),
            provider_id: provider_id.to_string(),
            target_model: target_model.to_string(),
            priority: item.priority.unwrap_or(0),
            weight: item
                .weight
                .unwrap_or(DEFAULT_TARGET_WEIGHT)
                .clamp(MIN_TARGET_WEIGHT, MAX_TARGET_WEIGHT),
            enabled: true,
            when,
        };
        if let Some(route) = routes
            .iter_mut()
            .find(|route| route.model_id.trim() == model_id)
        {
            let created_by_this_batch = created_in_batch.contains(&route.id);
            if !merge_existing && !created_by_this_batch {
                skipped += 1;
                continue;
            }
            if route.targets.iter().any(|existing| {
                existing.provider_id == target.provider_id
                    && existing.target_model == target.target_model
            }) {
                skipped += 1;
                continue;
            }
            route.targets.push(target);
            write_model_route(db, route)?;
            if !created_by_this_batch {
                updated += 1;
            }
        } else {
            let record = PluginModelRouteRecord {
                id: uuid::Uuid::new_v4().to_string(),
                model_id: model_id.to_string(),
                developer: item
                    .developer
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string(),
                display_name: item
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string(),
                model_type: default_model_type(),
                remark: String::new(),
                model_card: PluginModelRouteCard::default(),
                enabled: true,
                load_balancer_strategy: POLICY_INHERIT.to_string(),
                sticky_mode: POLICY_INHERIT.to_string(),
                targets: vec![target],
                sort_order: None,
                created_at: String::new(),
                updated_at: String::new(),
            };
            write_model_route(db, &record)?;
            created_in_batch.insert(record.id.clone());
            routes.push(record);
            created += 1;
        }
    }

    Ok(PluginModelRouteImportResult {
        created,
        updated,
        skipped,
        routes: list_model_routes(db)?,
    })
}

/// Whether a plugin channel's declared model list still contains `target_model`.
///
/// An empty list means the channel has no declared catalogue (a pass-through
/// provider or a plugin whose listing has not been probed yet), so it
/// conservatively counts as a match. Otherwise a model matches by its trimmed
/// public `id` or its non-empty trimmed vendor `api_id`.
pub(crate) fn plugin_models_contain_target(
    models: &[PluginModelInfo],
    target_model: &str,
) -> bool {
    if models.is_empty() {
        return true;
    }
    let target_model = target_model.trim();
    models.iter().any(|model| {
        model.id.trim() == target_model
            || (!model.api_id.trim().is_empty() && model.api_id.trim() == target_model)
    })
}

/// Custom-channel counterpart of [`plugin_models_contain_target`].
pub(crate) fn custom_models_contain_target(
    models: &[super::custom_channels::CustomChannelModel],
    target_model: &str,
) -> bool {
    if models.is_empty() {
        return true;
    }
    let target_model = target_model.trim();
    models.iter().any(|model| {
        model.id.trim() == target_model
            || (!model.api_id.trim().is_empty() && model.api_id.trim() == target_model)
    })
}

/// Channel availability snapshot used while publishing routes.
///
/// Only enabled channels with a matching declared model may keep a target
/// visible: a custom channel must still exist, be enabled and declare the
/// target model; an installed plugin channel must not be disabled, a provider
/// whose every signed-in account is turned off cannot serve, and a plugin
/// channel whose cached provider listing no longer declares the target model
/// is skipped. Saved route records are never modified. The snapshot is built
/// once per catalog read; it only reads the provider cache and never starts
/// the Bun host.
struct RouteChannelAvailability {
    /// Custom channel id -> (enabled, declared models).
    custom_channels: HashMap<String, (bool, Vec<super::custom_channels::CustomChannelModel>)>,
    /// Installed plugin spec / package name -> enabled.
    installed_plugins: HashMap<String, bool>,
    /// Provider id -> (total signed-in accounts, enabled accounts).
    provider_accounts: HashMap<String, (usize, usize)>,
    /// Last cached plugin provider rows; empty until a host probe fills them.
    cached_provider_rows: Vec<PluginProviderRow>,
}

impl RouteChannelAvailability {
    fn load(db: &SqliteDbState, manager: Option<&PluginManagerState>) -> Result<Self, String> {
        let custom_channels = super::custom_channels::list_custom_channel_records(db)?
            .into_iter()
            .map(|record| (record.id, (record.enabled, record.models)))
            .collect();
        let mut installed_plugins = HashMap::new();
        for plugin in store::list_installed_plugins(db)? {
            let spec = plugin.spec.trim();
            if !spec.is_empty() {
                installed_plugins.insert(spec.to_string(), plugin.enabled);
            }
            let package_name = plugin.package_name.trim();
            if !package_name.is_empty() {
                installed_plugins.insert(package_name.to_string(), plugin.enabled);
            }
        }
        // A broken auth file must not hide every route, so read failures fall
        // back to "no accounts" instead of failing the catalog.
        let accounts = match manager {
            Some(manager) => {
                super::gateway_bridge::list_account_summaries(manager).unwrap_or_else(|error| {
                    log::warn!("Failed to read plugin accounts for model routes: {error}");
                    Vec::new()
                })
            }
            None => Vec::new(),
        };
        let mut provider_accounts: HashMap<String, (usize, usize)> = HashMap::new();
        for account in accounts {
            let entry = provider_accounts
                .entry(account.provider.trim().to_string())
                .or_insert((0, 0));
            entry.0 += 1;
            if account.enabled {
                entry.1 += 1;
            }
        }
        // Only the already-cached listing is consulted; an empty cache means
        // the host has not probed the plugins yet, so routes stay published.
        let cached_provider_rows = manager
            .map(|manager| manager.gateway().cached_provider_rows())
            .unwrap_or_default();
        Ok(Self {
            custom_channels,
            installed_plugins,
            provider_accounts,
            cached_provider_rows,
        })
    }

    fn target_available(&self, target: &ModelRouteTarget) -> bool {
        if !target.enabled {
            return false;
        }
        let provider_id = target.provider_id.trim();
        if super::custom_channels::is_custom_provider(
            provider_id,
            Some(target.plugin_spec.as_str()),
        ) {
            return self
                .custom_channels
                .get(provider_id)
                .is_some_and(|(enabled, models)| {
                    *enabled && custom_models_contain_target(models, &target.target_model)
                });
        }
        let plugin_spec = target.plugin_spec.trim();
        if !plugin_spec.is_empty()
            && self.installed_plugins.get(plugin_spec).copied() == Some(false)
        {
            return false;
        }
        if self
            .provider_accounts
            .get(provider_id)
            .is_some_and(|(total, enabled)| *total > 0 && *enabled == 0)
        {
            return false;
        }
        // A cold cache has not observed this provider yet: keep it available
        // until a probe reports the current model list.
        let Some(row) = self.cached_provider_rows.iter().find(|row| {
            row.id == provider_id && (plugin_spec.is_empty() || row.spec == plugin_spec)
        }) else {
            return true;
        };
        plugin_models_contain_target(&row.models, &target.target_model)
    }
}

/// Every enabled route that has at least one enabled target whose channel is
/// still available.
///
/// A route whose targets are all disabled, removed or disabled channels (or
/// that has no targets yet) can only answer `model_not_found`, so it never
/// reaches a CLI catalog or an Agent CLI model list.
pub fn list_enabled_routable_routes(
    db: &SqliteDbState,
) -> Result<Vec<PluginModelRouteRecord>, String> {
    list_enabled_routable_routes_with_manager(db, None)
}

/// Same as [`list_enabled_routable_routes`], additionally hiding routes whose
/// only remaining targets belong to channels that are currently unusable.
pub fn list_enabled_routable_routes_with_manager(
    db: &SqliteDbState,
    manager: Option<&PluginManagerState>,
) -> Result<Vec<PluginModelRouteRecord>, String> {
    list_enabled_routable_routes_filtered(db, manager, None)
}

/// Same as [`list_enabled_routable_routes_with_manager`], additionally
/// requiring at least one enabled target whose provider passes
/// `allowed_channel`.
///
/// API-key scoped `GET /v1/models` uses this so a key that may only use one
/// channel never sees models that would answer `403`.
pub fn list_enabled_routable_routes_filtered(
    db: &SqliteDbState,
    manager: Option<&PluginManagerState>,
    allowed_channel: Option<&dyn Fn(&str) -> bool>,
) -> Result<Vec<PluginModelRouteRecord>, String> {
    let availability = RouteChannelAvailability::load(db, manager)?;
    Ok(list_model_routes(db)?
        .into_iter()
        .filter(|route| {
            route.enabled
                && route.targets.iter().any(|target| {
                    target.enabled
                        && availability.target_available(target)
                        && allowed_channel
                            .map_or(true, |allowed| allowed(target.provider_id.trim()))
                })
        })
        .collect())
}

/// Every enabled route with at least one available target as a gateway model
/// catalog entry.
pub fn list_enabled_model_infos(db: &SqliteDbState) -> Result<Vec<PluginModelInfo>, String> {
    list_enabled_model_infos_with_manager(db, None)
}

/// Same as [`list_enabled_model_infos`], with channel availability checks that
/// need the plugin manager (signed-in account state).
pub fn list_enabled_model_infos_with_manager(
    db: &SqliteDbState,
    manager: Option<&PluginManagerState>,
) -> Result<Vec<PluginModelInfo>, String> {
    list_enabled_model_infos_filtered(db, manager, None)
}

/// Same as [`list_enabled_model_infos_with_manager`], restricted to routes
/// with at least one enabled target on a provider the caller may use.
pub fn list_enabled_model_infos_filtered(
    db: &SqliteDbState,
    manager: Option<&PluginManagerState>,
    allowed_channel: Option<&dyn Fn(&str) -> bool>,
) -> Result<Vec<PluginModelInfo>, String> {
    Ok(
        collect_enabled_model_infos_filtered(db, manager, allowed_channel)?
            .into_iter()
            .map(|entry| entry.info)
            .collect(),
    )
}

/// Every enabled routable model as a gateway catalog entry, carrying the live
/// route card's normalized reasoning efforts and thinking capability. Agent
/// gateway catalogs use these fields to expand effort variants, so they must
/// come from the live route rather than the stored provider snapshot.
///
/// Thinking capability mirrors `cli_integration::resolve_cli_model_profiles`:
/// a configured card decides with `reasoning || !reasoning_efforts.is_empty()`,
/// while an unconfigured card falls back to the bundled preset catalog.
pub fn list_enabled_model_infos_with_reasoning_efforts(
    db: &SqliteDbState,
    manager: Option<&PluginManagerState>,
) -> Result<Vec<EnabledModelRouteCatalogEntry>, String> {
    collect_enabled_model_infos_filtered(db, manager, None)
}

fn collect_enabled_model_infos_filtered(
    db: &SqliteDbState,
    manager: Option<&PluginManagerState>,
    allowed_channel: Option<&dyn Fn(&str) -> bool>,
) -> Result<Vec<EnabledModelRouteCatalogEntry>, String> {
    Ok(
        list_enabled_routable_routes_filtered(db, manager, allowed_channel)?
            .into_iter()
            .filter_map(|route| {
                let model_id = route.model_id.trim().to_string();
                if model_id.is_empty() {
                    return None;
                }
                let display_name = route.display_name.trim();
                let name = if display_name.is_empty() {
                    model_id.clone()
                } else {
                    display_name.to_string()
                };
                let reasoning_efforts =
                    crate::plugins::agent_rt::store::normalize_reasoning_efforts(
                        route.model_card.reasoning_efforts.iter(),
                    );
                let supports_thinking = if route.model_card.is_unconfigured() {
                    crate::coding::preset_models::supports_reasoning_for_model_id(&model_id)
                } else {
                    route.model_card.reasoning || !route.model_card.reasoning_efforts.is_empty()
                };
                Some(EnabledModelRouteCatalogEntry {
                    info: PluginModelInfo {
                        id: model_id,
                        name,
                        npm: MODEL_ROUTER_MODEL_NPM.to_string(),
                        ..PluginModelInfo::default()
                    },
                    reasoning_efforts,
                    supports_thinking,
                })
            })
            .collect(),
    )
}

/// The virtual plugin provider row the CLI integration publishes for the
/// router. Errors when no enabled route would be offered.
pub fn provider_row_from_enabled_routes(db: &SqliteDbState) -> Result<PluginProviderRow, String> {
    provider_row_from_enabled_routes_with_manager(db, None)
}

/// Same as [`provider_row_from_enabled_routes`], with channel availability
/// checks that need the plugin manager.
pub fn provider_row_from_enabled_routes_with_manager(
    db: &SqliteDbState,
    manager: Option<&PluginManagerState>,
) -> Result<PluginProviderRow, String> {
    let models = list_enabled_model_infos_with_manager(db, manager)?;
    if models.is_empty() {
        return Err("请先在模型路由中至少启用一个模型".to_string());
    }
    Ok(PluginProviderRow {
        id: MODEL_ROUTER_PROVIDER_ID.to_string(),
        spec: MODEL_ROUTER_PLUGIN_SPEC.to_string(),
        name: MODEL_ROUTER_DISPLAY_NAME.to_string(),
        npm: MODEL_ROUTER_MODEL_NPM.to_string(),
        models,
        ..PluginProviderRow::default()
    })
}

// ---- runtime selection ------------------------------------------------------

/// Effective gateway-wide policy for one routing decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRouterPolicy {
    pub load_balancer_strategy: String,
    pub sticky_mode: String,
    pub sticky_ttl_secs: u64,
}

impl Default for ModelRouterPolicy {
    fn default() -> Self {
        Self {
            load_balancer_strategy: "adaptive".to_string(),
            sticky_mode: "prefer_previous_channel".to_string(),
            sticky_ttl_secs: DEFAULT_STICKY_TTL_SECS,
        }
    }
}

impl ModelRouterPolicy {
    pub fn from_settings(settings: &PluginSettings) -> Self {
        let strategy = settings.model_router_load_balancer_strategy.trim();
        let lowered = strategy.to_ascii_lowercase();
        let sticky_mode = settings.model_router_sticky_mode.trim();
        Self {
            load_balancer_strategy: if LOAD_BALANCER_STRATEGIES.contains(&lowered.as_str()) {
                lowered
            } else if is_custom_strategy_id(strategy) {
                strategy.to_string()
            } else {
                "adaptive".to_string()
            },
            sticky_mode: if STICKY_MODES.contains(&sticky_mode) {
                sticky_mode.to_string()
            } else {
                "prefer_previous_channel".to_string()
            },
            sticky_ttl_secs: settings
                .model_router_sticky_ttl_secs
                .clamp(MIN_STICKY_TTL_SECS, MAX_STICKY_TTL_SECS),
        }
    }

    pub fn sticky_ttl(&self) -> Duration {
        Duration::from_secs(
            self.sticky_ttl_secs
                .clamp(MIN_STICKY_TTL_SECS, MAX_STICKY_TTL_SECS),
        )
    }

    fn effective_strategy<'a>(&'a self, route: &'a PluginModelRouteRecord) -> &'a str {
        let route_value = route.load_balancer_strategy.trim();
        if route_value.is_empty() || route_value == POLICY_INHERIT {
            self.load_balancer_strategy.as_str()
        } else {
            route_value
        }
    }

    fn effective_sticky_mode<'a>(&'a self, route: &'a PluginModelRouteRecord) -> &'a str {
        let route_value = route.sticky_mode.trim();
        if route_value.is_empty() || route_value == POLICY_INHERIT {
            self.sticky_mode.as_str()
        } else {
            route_value
        }
    }
}

#[derive(Clone, Debug)]
struct StickyEntry {
    target_id: String,
    provider_id: String,
    target_model: String,
    /// Plugin account key that served the request (`None` for custom
    /// channels). Never stores a custom-channel API key.
    account_key: Option<String>,
    session_source: String,
    api_key_id: Option<String>,
    api_key_name: Option<String>,
    hit_count: u64,
    /// Unix milliseconds of the last successful request on this binding.
    last_used_at: i64,
    expires_at: Instant,
}

impl StickyEntry {
    fn snapshot(&self, session_key: &str, model_id: &str, now: Instant) -> StickyEntrySnapshot {
        StickyEntrySnapshot {
            session_key: session_key.to_string(),
            model_id: model_id.to_string(),
            target_id: self.target_id.clone(),
            provider_id: self.provider_id.clone(),
            target_model: self.target_model.clone(),
            account_key: self.account_key.clone(),
            session_source: self.session_source.clone(),
            api_key_id: self.api_key_id.clone(),
            api_key_name: self.api_key_name.clone(),
            hit_count: self.hit_count,
            last_used_at: self.last_used_at,
            remaining_secs: self
                .expires_at
                .saturating_duration_since(now)
                .as_secs(),
            previous_provider_id: None,
        }
    }
}

/// Read-only snapshot of one live sticky-session binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StickyEntrySnapshot {
    pub session_key: String,
    pub model_id: String,
    pub target_id: String,
    pub provider_id: String,
    pub target_model: String,
    pub account_key: Option<String>,
    pub session_source: String,
    pub api_key_id: Option<String>,
    pub api_key_name: Option<String>,
    pub hit_count: u64,
    pub last_used_at: i64,
    pub remaining_secs: u64,
    /// Set by [`ModelRouterRuntime::rebind_sticky`] to the provider the
    /// session was bound to before the rebind, so the caller can clear the old
    /// channel's credential-level sticky binding. Always `None` in listings.
    pub previous_provider_id: Option<String>,
}

/// Metadata recorded alongside a successful model-router attempt.
#[derive(Clone, Copy, Debug, Default)]
pub struct StickyRecordMeta<'a> {
    pub provider_id: &'a str,
    pub target_model: &'a str,
    pub account_key: Option<&'a str>,
    pub session_source: &'a str,
    pub api_key_id: Option<&'a str>,
    pub api_key_name: Option<&'a str>,
    pub sticky_hit: bool,
}

fn unix_millis_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Default)]
struct TargetRuntimeStats {
    consecutive_failures: u32,
    last_failure_at: Option<Instant>,
    recent_attempts: VecDeque<Instant>,
}

#[derive(Default)]
struct ModelRouterState {
    sticky: HashMap<(String, String), StickyEntry>,
    targets: HashMap<String, TargetRuntimeStats>,
    /// Smooth weighted round-robin current weights per `(route id, priority, tier)`.
    smooth_weights: HashMap<(String, i32, u8), HashMap<String, i64>>,
}

/// Channel rate-limit hint for one route target, supplied by the gateway's
/// rate-limit pre-evaluation before the target chain is ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModelRouteRateLimitHint {
    pub exhausted: bool,
    pub concurrency_busy: bool,
    pub load_ratio: f64,
    pub concurrency_waiting: u32,
}

/// In-memory routing state shared by every gateway request.
#[derive(Default)]
pub struct ModelRouterRuntime {
    state: Mutex<ModelRouterState>,
    /// Hot-switchable copy of `PluginSettings.model_router_root_compat`.
    root_compat_enabled: AtomicBool,
}

impl ModelRouterRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the short root compatibility paths are currently served by the
    /// model router.
    pub fn root_compat_enabled(&self) -> bool {
        self.root_compat_enabled.load(Ordering::Relaxed)
    }

    /// Hot-apply the root compatibility switch without a gateway restart.
    pub fn set_root_compat_enabled(&self, enabled: bool) {
        self.root_compat_enabled.store(enabled, Ordering::Relaxed);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ModelRouterState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Pin the channel that served a request to its session. The failure
    /// counters reset here; a sticky entry is only written when a session key
    /// is known.
    ///
    /// Kept as a metadata-free compatibility wrapper for existing callers and
    /// unit tests; gateway traffic uses [`Self::record_success_with_meta`].
    pub fn record_success(
        &self,
        session_key: Option<&str>,
        model_id: &str,
        target_id: &str,
        ttl: Duration,
    ) {
        self.record_success_with_meta(
            session_key,
            model_id,
            target_id,
            ttl,
            StickyRecordMeta::default(),
        );
    }

    /// Pin the channel that served a request to its session and record the
    /// management metadata (provider, upstream model, account, API key, ...).
    ///
    /// When the same `(session_key, model_id)` already points at `target_id`,
    /// `hit_count` advances only for a real sticky hit and the previous
    /// `session_source` survives an empty update. A new binding or a switch to
    /// a different target starts at `hit_count = 0`.
    pub fn record_success_with_meta(
        &self,
        session_key: Option<&str>,
        model_id: &str,
        target_id: &str,
        ttl: Duration,
        meta: StickyRecordMeta<'_>,
    ) {
        let mut state = self.lock();
        let stats = state.targets.entry(target_id.to_string()).or_default();
        stats.consecutive_failures = 0;
        stats.last_failure_at = None;
        let Some(model_id) = Some(model_id.trim()).filter(|id| !id.is_empty()) else {
            return;
        };
        let Some(session_key) = session_key.map(str::trim).filter(|key| !key.is_empty()) else {
            return;
        };
        let now = Instant::now();
        let now_millis = unix_millis_now();
        state.sticky.retain(|_, entry| entry.expires_at > now);
        if state.sticky.len() >= STICKY_CAPACITY {
            if let Some(oldest) = state
                .sticky
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone())
            {
                state.sticky.remove(&oldest);
            }
        }
        let key = (session_key.to_string(), model_id.to_string());
        let (hit_count, session_source) = match state.sticky.get(&key) {
            Some(existing) if existing.target_id == target_id => (
                if meta.sticky_hit {
                    existing.hit_count.saturating_add(1)
                } else {
                    existing.hit_count
                },
                if meta.session_source.trim().is_empty() {
                    existing.session_source.clone()
                } else {
                    meta.session_source.to_string()
                },
            ),
            _ => (0, meta.session_source.to_string()),
        };
        state.sticky.insert(
            key,
            StickyEntry {
                target_id: target_id.to_string(),
                provider_id: meta.provider_id.trim().to_string(),
                target_model: meta.target_model.trim().to_string(),
                account_key: meta
                    .account_key
                    .map(str::trim)
                    .filter(|key| !key.is_empty())
                    .map(str::to_string),
                session_source,
                api_key_id: meta
                    .api_key_id
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string),
                api_key_name: meta
                    .api_key_name
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string),
                hit_count,
                last_used_at: now_millis,
                expires_at: now + ttl,
            },
        );
    }

    /// Live sticky entries, optionally filtered to one model id, ordered by
    /// most recently used first. Expired entries are purged before listing.
    pub fn list_sticky_entries(&self, model_id: Option<&str>) -> Vec<StickyEntrySnapshot> {
        let mut state = self.lock();
        let now = Instant::now();
        state.sticky.retain(|_, entry| entry.expires_at > now);
        let model_filter = model_id.map(str::trim).filter(|id| !id.is_empty());
        let mut snapshots: Vec<StickyEntrySnapshot> = state
            .sticky
            .iter()
            .filter(|((_, entry_model), _)| {
                model_filter.is_none_or(|filter| entry_model.trim() == filter)
            })
            .map(|((session_key, entry_model), entry)| {
                entry.snapshot(session_key, entry_model, now)
            })
            .collect();
        snapshots.sort_by(|left, right| {
            right
                .last_used_at
                .cmp(&left.last_used_at)
                .then_with(|| left.session_key.cmp(&right.session_key))
                .then_with(|| left.model_id.cmp(&right.model_id))
        });
        snapshots
    }

    /// Move one live sticky binding to `new_target` and refresh its TTL.
    ///
    /// The account binding is cleared (the new channel's account is picked
    /// again), `hit_count` resets to 0, and the session identity metadata
    /// (`session_source`, `api_key_id`, `api_key_name`) is preserved. The
    /// returned snapshot carries the previous provider id so the caller can
    /// clear the old channel's credential-level sticky binding.
    pub fn rebind_sticky(
        &self,
        session_key: &str,
        model_id: &str,
        new_target: &ModelRouteTarget,
        ttl: Duration,
    ) -> Result<StickyEntrySnapshot, String> {
        let session_key = session_key.trim();
        let model_id = model_id.trim();
        if session_key.is_empty() || model_id.is_empty() {
            return Err(
                "Sticky session not found: session_key and model_id are required".to_string(),
            );
        }
        let target_id = new_target.id.trim();
        if target_id.is_empty() {
            return Err("Model route target id cannot be empty".to_string());
        }
        let mut state = self.lock();
        let now = Instant::now();
        let key = (session_key.to_string(), model_id.to_string());
        let live = state
            .sticky
            .get(&key)
            .is_some_and(|entry| entry.expires_at > now);
        if !live {
            state.sticky.remove(&key);
            return Err(format!(
                "Sticky session for model '{model_id}' and session '{session_key}' was not found"
            ));
        }
        let existing = state.sticky.get(&key).expect("live sticky entry");
        let previous_provider_id = existing.provider_id.clone();
        let updated = StickyEntry {
            target_id: target_id.to_string(),
            provider_id: new_target.provider_id.trim().to_string(),
            target_model: new_target.target_model.trim().to_string(),
            account_key: None,
            session_source: existing.session_source.clone(),
            api_key_id: existing.api_key_id.clone(),
            api_key_name: existing.api_key_name.clone(),
            hit_count: 0,
            last_used_at: unix_millis_now(),
            expires_at: now + ttl,
        };
        let mut snapshot = updated.snapshot(session_key, model_id, now);
        snapshot.previous_provider_id = Some(previous_provider_id);
        state.sticky.insert(key, updated);
        Ok(snapshot)
    }

    /// Remove one sticky binding, returning the provider id it was bound to.
    /// Missing or already-expired entries return `None`.
    pub fn remove_sticky(&self, session_key: &str, model_id: &str) -> Option<String> {
        let session_key = session_key.trim();
        let model_id = model_id.trim();
        if session_key.is_empty() || model_id.is_empty() {
            return None;
        }
        let mut state = self.lock();
        let entry = state
            .sticky
            .remove(&(session_key.to_string(), model_id.to_string()))?;
        (entry.expires_at > Instant::now()).then_some(entry.provider_id)
    }

    /// Remove every live sticky binding (optionally only one model id).
    ///
    /// Returns the removed `(provider_id, session_key)` pairs so the caller
    /// can clear each channel's credential-level sticky binding.
    pub fn clear_sticky(&self, model_id: Option<&str>) -> Vec<(String, String)> {
        let mut state = self.lock();
        let now = Instant::now();
        state.sticky.retain(|_, entry| entry.expires_at > now);
        let model_filter = model_id.map(str::trim).filter(|id| !id.is_empty());
        let keys: Vec<(String, String)> = state
            .sticky
            .keys()
            .filter(|(_, entry_model)| {
                model_filter.is_none_or(|filter| entry_model.trim() == filter)
            })
            .cloned()
            .collect();
        let mut cleared = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(entry) = state.sticky.remove(&key) {
                cleared.push((entry.provider_id, key.0));
            }
        }
        cleared.sort();
        cleared
    }

    /// Number of live sticky entries. Test-only: capacity is an internal
    /// invariant users never observe directly.
    #[cfg(test)]
    fn sticky_entry_count(&self) -> usize {
        self.lock().sticky.len()
    }

    /// One failed attempt against a channel.
    pub fn record_failure(&self, target_id: &str) {
        let mut state = self.lock();
        let stats = state.targets.entry(target_id.to_string()).or_default();
        stats.consecutive_failures = stats.consecutive_failures.saturating_add(1);
        stats.last_failure_at = Some(Instant::now());
    }

    /// One attempt about to be sent to a channel; feeds the adaptive
    /// strategy's recent-load window.
    pub fn record_attempt(&self, target_id: &str) {
        let mut state = self.lock();
        let now = Instant::now();
        let stats = state.targets.entry(target_id.to_string()).or_default();
        stats
            .recent_attempts
            .retain(|attempted_at| now.duration_since(*attempted_at) <= ADAPTIVE_WINDOW);
        stats.recent_attempts.push_back(now);
    }

    /// Roll back the most recent attempt recorded for `target_id` when a local
    /// channel rate-limit rejection prevents the request from reaching upstream.
    pub fn rollback_last_attempt(&self, target_id: &str) {
        let mut state = self.lock();
        if let Some(stats) = state.targets.get_mut(target_id) {
            stats.recent_attempts.pop_back();
        }
    }

    /// Ordered fallback chain for one route.
    ///
    /// Sticky selection depends on the effective sticky mode:
    /// - `prefer_previous_channel` hoists a live sticky channel to the front of
    ///   the whole chain (across priority layers).
    /// - `prefer_previous_within_priority` only hoists the sticky channel to
    ///   the front of its own priority layer, so a healthy higher-priority
    ///   channel still wins and a failed-over session returns to it.
    /// - `disabled` ignores sticky state entirely.
    ///
    /// Remaining candidates are grouped by `priority` ascending. Across all
    /// layers, healthy channels come first (ordered by the effective strategy),
    /// then cooling channels as the final fallback (also ordered by priority
    /// and the effective strategy).
    pub fn select_targets<F>(
        &self,
        route: &PluginModelRouteRecord,
        policy: &ModelRouterPolicy,
        session_key: Option<&str>,
        cooldown_checker: F,
    ) -> Vec<ModelRouteTarget>
    where
        F: Fn(&ModelRouteTarget) -> bool,
    {
        self.select_targets_matching(route, policy, session_key, |_| true, cooldown_checker)
    }

    /// Ordered fallback chain filtered by a caller-provided target predicate.
    ///
    /// The predicate runs before sticky promotion, priority grouping and
    /// load-balancer ordering: a sticky channel that no longer matches the
    /// request is simply absent from the candidate set, so the session can
    /// migrate to a channel that does.
    pub fn select_targets_matching<M, F>(
        &self,
        route: &PluginModelRouteRecord,
        policy: &ModelRouterPolicy,
        session_key: Option<&str>,
        target_matcher: M,
        cooldown_checker: F,
    ) -> Vec<ModelRouteTarget>
    where
        M: FnMut(&ModelRouteTarget) -> bool,
        F: Fn(&ModelRouteTarget) -> bool,
    {
        self.select_targets_matching_with_meta(
            route,
            policy,
            session_key,
            target_matcher,
            cooldown_checker,
        )
        .into_iter()
        .map(|selected| selected.target)
        .collect()
    }

    /// Same as [`Self::select_targets_matching`], additionally reporting
    /// whether each target was chosen through a live sticky session entry.
    pub fn select_targets_matching_with_meta<M, F>(
        &self,
        route: &PluginModelRouteRecord,
        policy: &ModelRouterPolicy,
        session_key: Option<&str>,
        target_matcher: M,
        cooldown_checker: F,
    ) -> Vec<SelectedModelRouteTarget>
    where
        M: FnMut(&ModelRouteTarget) -> bool,
        F: Fn(&ModelRouteTarget) -> bool,
    {
        self.select_targets_matching_with_meta_and_rate_limit(
            route,
            policy,
            session_key,
            target_matcher,
            cooldown_checker,
            |_| ModelRouteRateLimitHint::default(),
        )
    }

    /// Same as [`Self::select_targets_matching_with_meta`], additionally
    /// accepting a channel rate-limit hint per target.
    ///
    /// Ordering follows the four-tier plan-A layout:
    /// 1. `ready_healthy` — healthy targets with a free concurrency slot;
    /// 2. `busy_healthy` — healthy targets whose concurrency limit is saturated
    ///    (requests would queue there);
    /// 3. cooling targets;
    /// 4. exhausted targets.
    ///
    /// Every tier groups by `priority` ascending and orders each group with the
    /// effective strategy. Cross-priority overflow therefore happens: a busy P0
    /// target loses to a ready P1 target, while busy P0 still beats busy P1.
    /// Sticky promotion only applies to `ready_healthy` when any ready target
    /// exists (so a saturated sticky channel never pins a session); when every
    /// healthy target is busy, sticky applies to `busy_healthy` again. Cooling
    /// and exhausted targets never take part in sticky promotion.
    ///
    /// `load_ratio` (clamped to `0.0..=1.0`) becomes a smooth score penalty in
    /// the adaptive strategy; busy targets additionally take a queue-depth
    /// penalty proportional to `concurrency_waiting`.
    pub fn select_targets_matching_with_meta_and_rate_limit<M, F, R>(
        &self,
        route: &PluginModelRouteRecord,
        policy: &ModelRouterPolicy,
        session_key: Option<&str>,
        mut target_matcher: M,
        cooldown_checker: F,
        rate_limit_evaluator: R,
    ) -> Vec<SelectedModelRouteTarget>
    where
        M: FnMut(&ModelRouteTarget) -> bool,
        F: Fn(&ModelRouteTarget) -> bool,
        R: Fn(&ModelRouteTarget) -> ModelRouteRateLimitHint,
    {
        let matched: Vec<ModelRouteTarget> = route
            .targets
            .iter()
            .filter(|target| target.enabled && target_matcher(target))
            .cloned()
            .collect();
        if matched.is_empty() {
            return Vec::new();
        }

        let mut candidates = Vec::new();
        let mut exhausted_targets = Vec::new();
        let mut rate_limit_hints: HashMap<String, ModelRouteRateLimitHint> = HashMap::new();
        for target in matched {
            let hint = rate_limit_evaluator(&target);
            rate_limit_hints.insert(target.id.clone(), hint);
            if hint.exhausted {
                exhausted_targets.push(target);
            } else {
                candidates.push(target);
            }
        }

        let mut state = self.lock();
        let now = Instant::now();

        let sticky_mode = policy.effective_sticky_mode(route);
        let mut sticky_target_id = None;
        if matches!(
            sticky_mode,
            "prefer_previous_channel" | "prefer_previous_within_priority"
        ) {
            if let Some(session_key) = session_key.map(str::trim).filter(|key| !key.is_empty()) {
                let key = (session_key.to_string(), route.model_id.trim().to_string());
                let expired = state
                    .sticky
                    .get(&key)
                    .is_some_and(|entry| entry.expires_at <= now);
                if expired {
                    state.sticky.remove(&key);
                }
                if let Some(target_id) =
                    state.sticky.get(&key).map(|entry| entry.target_id.clone())
                {
                    if candidates.iter().any(|target| target.id == target_id) {
                        sticky_target_id = Some(target_id);
                    }
                }
            }
        }

        let strategy = policy.effective_strategy(route);
        let mut ready_layers: BTreeMap<i32, Vec<ModelRouteTarget>> = BTreeMap::new();
        let mut busy_layers: BTreeMap<i32, Vec<ModelRouteTarget>> = BTreeMap::new();
        let mut cooling_layers: BTreeMap<i32, Vec<ModelRouteTarget>> = BTreeMap::new();
        for target in candidates {
            if cooldown_checker(&target) {
                cooling_layers.entry(target.priority).or_default().push(target);
                continue;
            }
            let busy = rate_limit_hints
                .get(&target.id)
                .is_some_and(|hint| hint.concurrency_busy);
            if busy {
                busy_layers.entry(target.priority).or_default().push(target);
            } else {
                ready_layers.entry(target.priority).or_default().push(target);
            }
        }

        // Sticky only promotes within the ready tier when any ready target
        // exists; otherwise it falls back to the busy tier. Cooling and
        // exhausted targets never participate.
        let sticky_tier = sticky_target_id.as_deref().and_then(|target_id| {
            if !ready_layers.is_empty() {
                ready_layers
                    .values()
                    .any(|group| group.iter().any(|target| target.id == target_id))
                    .then_some(ROUTE_TIER_READY)
            } else {
                busy_layers
                    .values()
                    .any(|group| group.iter().any(|target| target.id == target_id))
                    .then_some(ROUTE_TIER_BUSY)
            }
        });

        let mut ordered: Vec<SelectedModelRouteTarget> = Vec::new();
        push_ordered_tier(
            &mut ordered,
            &mut state,
            &route.id,
            ROUTE_TIER_READY,
            strategy,
            ready_layers,
            &rate_limit_hints,
            sticky_mode,
            (sticky_tier == Some(ROUTE_TIER_READY))
                .then(|| sticky_target_id.as_deref())
                .flatten(),
        );
        push_ordered_tier(
            &mut ordered,
            &mut state,
            &route.id,
            ROUTE_TIER_BUSY,
            strategy,
            busy_layers,
            &rate_limit_hints,
            sticky_mode,
            (sticky_tier == Some(ROUTE_TIER_BUSY))
                .then(|| sticky_target_id.as_deref())
                .flatten(),
        );
        // Cooling channels are the last-resort fallback across every priority
        // layer: a healthy lower-priority channel always beats a cooling
        // higher-priority one.
        push_ordered_tier(
            &mut ordered,
            &mut state,
            &route.id,
            ROUTE_TIER_COOLING,
            strategy,
            cooling_layers,
            &rate_limit_hints,
            "disabled",
            None,
        );
        // Rate-limit exhausted targets are unavailable for sticky promotion
        // and follow every healthy / busy / cooling candidate as the last resort.
        if !exhausted_targets.is_empty() {
            let mut exhausted_layers: BTreeMap<i32, Vec<ModelRouteTarget>> = BTreeMap::new();
            for target in exhausted_targets {
                exhausted_layers.entry(target.priority).or_default().push(target);
            }
            push_ordered_tier(
                &mut ordered,
                &mut state,
                &route.id,
                ROUTE_TIER_EXHAUSTED,
                strategy,
                exhausted_layers,
                &rate_limit_hints,
                "disabled",
                None,
            );
        }
        ordered
    }
}

/// Append one routing tier (priority layers ascending) to `ordered`,
/// optionally hoisting the sticky target according to `sticky_mode`.
#[allow(clippy::too_many_arguments)]
fn push_ordered_tier(
    ordered: &mut Vec<SelectedModelRouteTarget>,
    state: &mut ModelRouterState,
    route_id: &str,
    tier: u8,
    strategy: &str,
    mut layers: BTreeMap<i32, Vec<ModelRouteTarget>>,
    rate_limit_hints: &HashMap<String, ModelRouteRateLimitHint>,
    sticky_mode: &str,
    sticky_target_id: Option<&str>,
) {
    if sticky_mode == "prefer_previous_channel" {
        if let Some(target_id) = sticky_target_id {
            'pin: for group in layers.values_mut() {
                let Some(index) = group.iter().position(|target| target.id == target_id) else {
                    continue;
                };
                let target = group.remove(index);
                ordered.push(SelectedModelRouteTarget {
                    target,
                    sticky_hit: true,
                });
                break 'pin;
            }
        }
    }
    for (priority, mut group) in layers {
        if sticky_mode == "prefer_previous_within_priority" {
            if let Some(target_id) = sticky_target_id {
                if let Some(index) = group.iter().position(|target| target.id == target_id) {
                    let target = group.remove(index);
                    ordered.push(SelectedModelRouteTarget {
                        target,
                        sticky_hit: true,
                    });
                }
            }
        }
        ordered.extend(
            order_group(
                state,
                route_id,
                priority,
                tier,
                strategy,
                group,
                rate_limit_hints,
            )
            .into_iter()
            .map(|target| SelectedModelRouteTarget {
                target,
                sticky_hit: false,
            }),
        );
    }
}

/// One selected route target plus whether stickiness picked it.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectedModelRouteTarget {
    pub target: ModelRouteTarget,
    pub sticky_hit: bool,
}

fn effective_weight(target: &ModelRouteTarget) -> u32 {
    target.weight.clamp(MIN_TARGET_WEIGHT, MAX_TARGET_WEIGHT)
}

fn order_group(
    state: &mut ModelRouterState,
    route_id: &str,
    priority: i32,
    tier: u8,
    strategy: &str,
    group: Vec<ModelRouteTarget>,
    rate_limit_hints: &HashMap<String, ModelRouteRateLimitHint>,
) -> Vec<ModelRouteTarget> {
    match strategy {
        "weighted_round_robin" => {
            order_weighted_round_robin(state, route_id, priority, tier, group)
        }
        "failover" => order_by_weight(group),
        "adaptive" => order_adaptive(state, tier, group, rate_limit_hints),
        custom if is_custom_strategy_id(custom) => {
            order_by_middleware_strategy(route_id, tier >= ROUTE_TIER_COOLING, custom, group)
        }
        _ => order_adaptive(state, tier, group, rate_limit_hints),
    }
}

/// Reorder one priority layer with a middleware routing strategy.
///
/// The strategy sees the layer as seats keyed by target id. Any failure
/// (plugin not loaded, throw, timeout, invalid order) fails open to the
/// listed order, which is the default priority order.
fn order_by_middleware_strategy(
    route_id: &str,
    resting: bool,
    strategy: &str,
    group: Vec<ModelRouteTarget>,
) -> Vec<ModelRouteTarget> {
    if group.len() <= 1 {
        return group;
    }
    let seats: Vec<super::middleware_rt::StrategySeat> = group
        .iter()
        .map(|target| super::middleware_rt::StrategySeat {
            key: target.id.clone(),
            weight: i32::try_from(effective_weight(target)).unwrap_or(i32::MAX),
            resting,
            ..Default::default()
        })
        .collect();
    let order = match super::middleware_rt::run_registered_strategy(
        strategy,
        route_id,
        &seats,
        &Value::Null,
    ) {
        Ok(order) => order,
        Err(error) => {
            log::debug!(
                "model router strategy '{strategy}' failed open for route '{route_id}': {error}"
            );
            return group;
        }
    };
    let mut seen = vec![false; group.len()];
    if order.len() != group.len()
        || order
            .iter()
            .any(|index| *index >= group.len() || std::mem::replace(&mut seen[*index], true))
    {
        return group;
    }
    let mut slots: Vec<Option<ModelRouteTarget>> = group.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|index| slots[index].take())
        .collect()
}

/// Highest weight first; equal weights keep their configured order.
fn order_by_weight(mut group: Vec<ModelRouteTarget>) -> Vec<ModelRouteTarget> {
    group.sort_by(|left, right| effective_weight(right).cmp(&effective_weight(left)));
    group
}

/// Smooth weighted round-robin: the next channel is picked by current weight,
/// then the rest of the chain follows by configured weight. The long-term
/// selection ratio matches the weight ratio exactly (200:100 → 2:1).
fn order_weighted_round_robin(
    state: &mut ModelRouterState,
    route_id: &str,
    priority: i32,
    tier: u8,
    group: Vec<ModelRouteTarget>,
) -> Vec<ModelRouteTarget> {
    if group.is_empty() {
        return group;
    }
    let key = (route_id.to_string(), priority, tier);
    let currents = state.smooth_weights.entry(key).or_default();
    let ids: HashSet<String> = group.iter().map(|target| target.id.clone()).collect();
    currents.retain(|id, _| ids.contains(id));
    let total: i64 = group
        .iter()
        .map(|target| i64::from(effective_weight(target)))
        .sum();
    for target in &group {
        *currents.entry(target.id.clone()).or_insert(0) += i64::from(effective_weight(target));
    }

    let mut remaining = group;
    let mut best_index = 0;
    for index in 1..remaining.len() {
        let current = currents.get(&remaining[index].id).copied().unwrap_or(0);
        let best = currents
            .get(&remaining[best_index].id)
            .copied()
            .unwrap_or(0);
        if current > best {
            best_index = index;
        }
    }
    let picked = remaining.remove(best_index);
    let current = currents.get(&picked.id).copied().unwrap_or(0);
    currents.insert(picked.id.clone(), current - total);

    let mut ordered = Vec::with_capacity(remaining.len() + 1);
    ordered.push(picked);
    ordered.extend(order_by_weight(remaining));
    ordered
}

fn order_adaptive(
    state: &mut ModelRouterState,
    tier: u8,
    group: Vec<ModelRouteTarget>,
    rate_limit_hints: &HashMap<String, ModelRouteRateLimitHint>,
) -> Vec<ModelRouteTarget> {
    let now = Instant::now();
    let mut scored: Vec<(f64, ModelRouteTarget)> = Vec::with_capacity(group.len());
    for target in group {
        let stats = state.targets.entry(target.id.clone()).or_default();
        stats
            .recent_attempts
            .retain(|attempted_at| now.duration_since(*attempted_at) <= ADAPTIVE_WINDOW);
        let hint = rate_limit_hints
            .get(&target.id)
            .copied()
            .unwrap_or_default();
        let queue_waiting = if tier == ROUTE_TIER_BUSY {
            hint.concurrency_waiting
        } else {
            0
        };
        let score = adaptive_score(&target, stats, now, hint.load_ratio, queue_waiting);
        scored.push((score, target));
    }
    // `sort_by` is stable: equal scores keep the configured order.
    scored.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    scored.into_iter().map(|(_, target)| target).collect()
}

fn adaptive_score(
    target: &ModelRouteTarget,
    stats: &TargetRuntimeStats,
    now: Instant,
    load_ratio: f64,
    queue_waiting: u32,
) -> f64 {
    let weight = f64::from(effective_weight(target));
    let recent_count = stats.recent_attempts.len() as f64;
    let weight_round_robin_score =
        WEIGHT_ROUND_ROBIN_SCALE / (1.0 + (recent_count / (weight / 100.0)) / 15.0);
    let error_aware_score = match stats.last_failure_at {
        Some(last_failure) if now.duration_since(last_failure) <= ADAPTIVE_WINDOW => {
            let elapsed = now.duration_since(last_failure).as_secs_f64();
            let decay = 1.0 - (elapsed / ADAPTIVE_WINDOW.as_secs_f64()).clamp(0.0, 1.0);
            (ERROR_AWARE_BASE_SCORE
                - f64::from(stats.consecutive_failures) * ERROR_AWARE_FAILURE_PENALTY
                - ERROR_AWARE_LAST_FAILURE_PENALTY * decay)
                .max(0.0)
        }
        _ => ERROR_AWARE_BASE_SCORE,
    };
    let queue_waiting_penalty = if queue_waiting == 0 {
        0.0
    } else {
        RATE_LIMIT_QUEUE_WAITING_PENALTY * (1.0 - 1.0 / (1.0 + f64::from(queue_waiting)))
    };
    error_aware_score + weight_round_robin_score
        - RATE_LIMIT_LOAD_PENALTY * load_ratio.clamp(0.0, 1.0)
        - queue_waiting_penalty
}

/// The session identity a request belongs to.
///
/// Header candidates are checked in a fixed order; when none is present the
/// JSON body's `prompt_cache_key` and then `metadata.user_id` are used. Only
/// non-empty strings count.
pub fn extract_session_key(headers: &[(String, String)], body: &[u8]) -> Option<String> {
    extract_session_key_with_source(headers, body).map(|(key, _)| key)
}

/// Same as [`extract_session_key`], additionally reporting where the key came
/// from (the canonical header name or JSON path).
pub fn extract_session_key_with_source(
    headers: &[(String, String)],
    body: &[u8],
) -> Option<(String, &'static str)> {
    const HEADER_NAMES: [&str; 6] = [
        "x-magpie-session",
        "x-claude-code-session-id",
        "x-session-id",
        "session_id",
        "x-openai-conversation-id",
        "conversation-id",
    ];
    for name in HEADER_NAMES {
        if let Some(value) = headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
        {
            return Some((value.to_string(), name));
        }
    }
    let value: Value = serde_json::from_slice(body).ok()?;
    if let Some(key) = value
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        return Some((key.to_string(), "prompt_cache_key"));
    }
    value
        .pointer("/metadata/user_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(|key| (key.to_string(), "metadata.user_id"))
}

// ---- commands ---------------------------------------------------------------

fn normalize_global_strategy(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    let lowered = trimmed.to_ascii_lowercase();
    if LOAD_BALANCER_STRATEGIES.contains(&lowered.as_str()) {
        return Ok(lowered);
    }
    if is_custom_strategy_id(trimmed) {
        return Ok(trimmed.to_string());
    }
    Err(format!(
        "Invalid model router load balancer strategy '{lowered}'; expected adaptive, weighted_round_robin, failover or a middleware strategy id like '<plugin>/<name>'"
    ))
}

fn normalize_global_sticky_mode(value: &str) -> Result<String, String> {
    let value = value.trim().to_ascii_lowercase();
    if STICKY_MODES.contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(format!(
            "Invalid model router sticky mode '{value}'; expected disabled, prefer_previous_channel or prefer_previous_within_priority"
        ))
    }
}

fn read_model_router_settings(
    manager: &PluginManagerState,
    gateway: Option<&crate::coding::proxy_gateway::ProxyGatewayState>,
) -> Result<PluginModelRouterSettings, String> {
    let settings = store::get_plugin_settings(manager.db())?;
    let gateway_settings =
        crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state(manager.db())?;
    let (origin, gateway_running) =
        super::cli_integration::gateway_origin(&gateway_settings, gateway);
    Ok(PluginModelRouterSettings {
        load_balancer_strategy: settings.model_router_load_balancer_strategy,
        sticky_mode: settings.model_router_sticky_mode,
        sticky_ttl_secs: settings
            .model_router_sticky_ttl_secs
            .clamp(MIN_STICKY_TTL_SECS, MAX_STICKY_TTL_SECS),
        root_compat_enabled: settings.model_router_root_compat,
        endpoint_url: format!(
            "{}/v1",
            super::cli_integration::plugin_root_url(&origin, MODEL_ROUTER_PROVIDER_ID)
        ),
        gateway_running,
    })
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_routes_list(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<PluginModelRouteRecord>, String> {
    list_model_routes(manager.db())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_routes_upsert(
    manager: State<'_, PluginManagerState>,
    input: PluginModelRouteUpsertInput,
) -> Result<PluginModelRouteRecord, String> {
    upsert_model_route(manager.db(), input)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_routes_delete(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<bool, String> {
    delete_model_route(manager.db(), &id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_routes_set_enabled(
    manager: State<'_, PluginManagerState>,
    id: String,
    enabled: bool,
) -> Result<PluginModelRouteRecord, String> {
    set_model_route_enabled(manager.db(), &id, enabled)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_routes_import(
    manager: State<'_, PluginManagerState>,
    items: Vec<PluginModelRouteImportItem>,
    merge_existing: bool,
) -> Result<PluginModelRouteImportResult, String> {
    import_model_routes(manager.db(), &items, merge_existing)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_routes_resolve_cost(
    db: State<'_, SqliteDbState>,
    model_id: String,
) -> Result<Option<PluginModelRouteResolvedPricing>, String> {
    resolve_model_route_cost(db.inner(), &model_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_router_get_settings(
    manager: State<'_, PluginManagerState>,
    gateway: State<'_, crate::coding::proxy_gateway::ProxyGatewayState>,
) -> Result<PluginModelRouterSettings, String> {
    read_model_router_settings(manager.inner(), Some(gateway.inner()))
}

/// Validate, persist and hot-apply model-router settings.
///
/// A `gateway.root_compat_updated` security-audit event is written only when
/// the root-compat switch actually changes value.
fn apply_model_router_settings(
    manager: &PluginManagerState,
    input: PluginModelRouterSettingsInput,
) -> Result<(), String> {
    let strategy = normalize_global_strategy(&input.load_balancer_strategy)?;
    let sticky_mode = normalize_global_sticky_mode(&input.sticky_mode)?;
    let db = manager.db();
    let previous_root_compat = store::get_plugin_settings(db)?.model_router_root_compat;
    let saved = store::set_model_router_settings_with_root_compat(
        db,
        &strategy,
        &sticky_mode,
        input.sticky_ttl_secs,
        input.root_compat_enabled,
    )?;
    if saved.model_router_root_compat != previous_root_compat {
        crate::db::security_audit::record_security_audit_event(
            db,
            crate::db::security_audit::SecurityAuditEvent {
                event_type: "gateway.root_compat_updated".to_string(),
                actor: None,
                client_ip: None,
                user_agent: None,
                target: Some(MODEL_ROUTER_PROVIDER_ID.to_string()),
                outcome: "success".to_string(),
                detail_json: Some(serde_json::json!({
                    "rootCompatEnabled": saved.model_router_root_compat,
                })),
            },
        );
    }
    // Hot-apply the root compatibility switch before answering so the next
    // gateway request observes it without a restart.
    manager
        .model_router()
        .set_root_compat_enabled(saved.model_router_root_compat);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_router_save_settings(
    manager: State<'_, PluginManagerState>,
    gateway: State<'_, crate::coding::proxy_gateway::ProxyGatewayState>,
    input: PluginModelRouterSettingsInput,
) -> Result<PluginModelRouterSettings, String> {
    apply_model_router_settings(&manager, input)?;
    if let Err(error) = gateway.clear_provider_cache() {
        log::warn!("Failed to clear gateway provider cache after model router settings save: {error}");
    }
    read_model_router_settings(manager.inner(), Some(gateway.inner()))
}

// ---- sticky session management ----------------------------------------------

/// Everything the sticky-session views need, loaded without starting Bun.
struct StickyViewContext {
    routes: HashMap<String, PluginModelRouteRecord>,
    availability: RouteChannelAvailability,
    provider_names: HashMap<String, String>,
    account_display_names: HashMap<(String, String), String>,
    api_keys_by_id: HashMap<String, super::api_keys::types::PluginApiKeyRecord>,
    policy: ModelRouterPolicy,
}

fn load_sticky_view_context(manager: &PluginManagerState) -> Result<StickyViewContext, String> {
    let db = manager.db();
    let settings = store::get_plugin_settings(db)?;
    let policy = ModelRouterPolicy::from_settings(&settings);
    let routes = list_model_routes(db)?
        .into_iter()
        .map(|route| (route.model_id.trim().to_string(), route))
        .collect();
    let availability = RouteChannelAvailability::load(db, Some(manager))?;
    let mut provider_names = super::checkin::store::provider_display_names(manager);
    for record in super::custom_channels::list_custom_channel_records(db)? {
        let name = record.name.trim();
        if !name.is_empty() {
            provider_names.insert(record.id.clone(), name.to_string());
        }
    }
    let mut account_display_names = HashMap::new();
    if let Ok(accounts) = super::gateway_bridge::list_account_summaries(manager) {
        for account in accounts {
            let name = account.display_name.trim();
            if !name.is_empty() {
                account_display_names.insert(
                    (
                        account.provider.trim().to_string(),
                        account.account.trim().to_string(),
                    ),
                    name.to_string(),
                );
            }
        }
    }
    let api_keys_by_id = super::api_keys::store::list_api_keys(db)?
        .into_iter()
        .map(|record| (record.id.clone(), record))
        .collect();
    Ok(StickyViewContext {
        routes,
        availability,
        provider_names,
        account_display_names,
        api_keys_by_id,
        policy,
    })
}

fn provider_display_name(provider_id: &str, names: &HashMap<String, String>) -> String {
    let provider_id = provider_id.trim();
    names
        .get(provider_id)
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| provider_id.to_string())
}

fn push_rate_limit_model_candidate(candidates: &mut Vec<String>, model: &str) {
    let trimmed = model.trim();
    if trimmed.is_empty()
        || candidates
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        return;
    }
    candidates.push(trimmed.to_string());
}

/// Read-only channel rate-limit exhaustion check for one route target.
///
/// Mirrors the gateway's pre-evaluation (channel default + matched model rule,
/// per-credential subjects when configured) without consuming any counter.
fn sticky_target_rate_limit_exhausted(
    manager: &PluginManagerState,
    db: &SqliteDbState,
    provider_id: &str,
    target_model: &str,
    route_model_id: &str,
) -> bool {
    let limiter = manager.rate_limiter();
    if !limiter.has_any_active_config(db) {
        return false;
    }
    let Some(config) = limiter.get_cached_channel_config(db, provider_id) else {
        return false;
    };
    let mut candidates = Vec::new();
    push_rate_limit_model_candidate(&mut candidates, target_model);
    push_rate_limit_model_candidate(&mut candidates, route_model_id);
    if super::custom_channels::is_custom_provider(provider_id, None) {
        let needs_record = config.needs_credential_subjects() || !config.model_rules.is_empty();
        let record = if needs_record {
            match super::custom_channels::get_custom_channel_record(db, provider_id) {
                Ok(Some(record)) => Some(record),
                _ => return false,
            }
        } else {
            None
        };
        let subjects: Vec<String> = match record.as_ref() {
            Some(record) if config.needs_credential_subjects() => {
                let keys = record.active_api_keys();
                if keys.is_empty() {
                    vec![super::channel_rate_limit::credential_subject_key(
                        &record.api_key,
                    )]
                } else {
                    keys.iter()
                        .map(|key| super::channel_rate_limit::credential_subject_key(key))
                        .collect()
                }
            }
            _ => Vec::new(),
        };
        if let Some(record) = record.as_ref().filter(|_| !config.model_rules.is_empty()) {
            for model in &record.models {
                let id = model.id.trim();
                let api_id = model.api_id.trim();
                let matched = candidates.iter().any(|candidate| {
                    (!id.is_empty() && candidate.eq_ignore_ascii_case(id))
                        || (!api_id.is_empty() && candidate.eq_ignore_ascii_case(api_id))
                });
                if matched {
                    push_rate_limit_model_candidate(&mut candidates, id);
                    push_rate_limit_model_candidate(&mut candidates, api_id);
                }
            }
        }
        let candidate_refs: Vec<&str> = candidates.iter().map(String::as_str).collect();
        return limiter
            .evaluate_channel_for_models(provider_id, &config, &subjects, &candidate_refs)
            .exhausted;
    }
    if !config.model_rules.is_empty() {
        for row in manager.gateway().cached_provider_rows() {
            if row.id.trim() != provider_id.trim() {
                continue;
            }
            for model in &row.models {
                let id = model.id.trim();
                let api_id = model.api_id.trim();
                let matched = candidates.iter().any(|candidate| {
                    (!id.is_empty() && candidate.eq_ignore_ascii_case(id))
                        || (!api_id.is_empty() && candidate.eq_ignore_ascii_case(api_id))
                });
                if matched {
                    push_rate_limit_model_candidate(&mut candidates, id);
                    push_rate_limit_model_candidate(&mut candidates, api_id);
                }
            }
        }
    }
    let subjects: Vec<String> = if config.needs_credential_subjects() {
        let accounts =
            super::gateway_bridge::enabled_accounts(manager, provider_id).unwrap_or_default();
        if accounts.is_empty() {
            vec![super::channel_rate_limit::account_subject_key(
                provider_id,
            )]
        } else {
            accounts
                .iter()
                .map(|account| super::channel_rate_limit::account_subject_key(account))
                .collect()
        }
    } else {
        Vec::new()
    };
    let candidate_refs: Vec<&str> = candidates.iter().map(String::as_str).collect();
    limiter
        .evaluate_channel_for_models(provider_id, &config, &subjects, &candidate_refs)
        .exhausted
}

fn sticky_rebind_candidates(
    entry: &StickyEntrySnapshot,
    route: &PluginModelRouteRecord,
    context: &StickyViewContext,
    manager: &PluginManagerState,
    gateway: Option<&ProxyGatewayState>,
) -> Vec<ModelRouterStickyRebindCandidate> {
    // A disabled route cannot be rebound (`model_router_rebind_sticky_session`
    // rejects it), so never advertise candidates that would only fail.
    if !route.enabled {
        return Vec::new();
    }
    let api_key_record = match entry
        .api_key_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(key_id) => match context.api_keys_by_id.get(key_id) {
            Some(record) if record.enabled => Some(record),
            // A deleted or disabled key cannot authorize any rebind target.
            _ => return Vec::new(),
        },
        None => None,
    };
    let db = manager.db();
    let mut candidates = Vec::new();
    for target in &route.targets {
        if !target.enabled {
            continue;
        }
        if target.id.trim() == entry.target_id.trim() {
            continue;
        }
        if !context.availability.target_available(target) {
            continue;
        }
        if let Some(record) = api_key_record {
            if !record.allows_channel(&target.provider_id) {
                continue;
            }
        }
        let cooling = gateway.is_some_and(|gateway| {
            gateway.is_provider_model_cooling(&target.provider_id, &target.target_model)
        });
        let rate_limit_exhausted = sticky_target_rate_limit_exhausted(
            manager,
            db,
            &target.provider_id,
            &target.target_model,
            &route.model_id,
        );
        candidates.push(ModelRouterStickyRebindCandidate {
            target_id: target.id.clone(),
            provider_id: target.provider_id.clone(),
            provider_name: provider_display_name(&target.provider_id, &context.provider_names),
            target_model: target.target_model.clone(),
            priority: target.priority,
            weight: target.weight,
            cooling,
            rate_limit_exhausted,
        });
    }
    candidates.sort_by_key(|candidate| candidate.priority);
    candidates
}

fn build_sticky_session_view(
    entry: &StickyEntrySnapshot,
    context: &StickyViewContext,
    manager: &PluginManagerState,
    gateway: Option<&ProxyGatewayState>,
) -> ModelRouterStickySessionView {
    let model_id = entry.model_id.trim();
    let route = context.routes.get(model_id);
    let model_display_name = route
        .map(|route| {
            let display = route.display_name.trim();
            if display.is_empty() {
                route.model_id.trim().to_string()
            } else {
                display.to_string()
            }
        })
        .unwrap_or_else(|| model_id.to_string());
    let effective_sticky_mode = match route {
        Some(route) => context.policy.effective_sticky_mode(route).to_string(),
        None => context.policy.sticky_mode.clone(),
    };
    let provider_id = entry.provider_id.trim().to_string();
    let account_display_name = entry
        .account_key
        .as_deref()
        .map(str::trim)
        .filter(|account| !account.is_empty())
        .and_then(|account| {
            context
                .account_display_names
                .get(&(provider_id.clone(), account.to_string()))
                .cloned()
        });
    let api_key_name = entry
        .api_key_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(|id| context.api_keys_by_id.get(id))
        .map(|record| record.name.clone())
        .or_else(|| entry.api_key_name.clone());
    let rebind_candidates = route
        .map(|route| sticky_rebind_candidates(entry, route, context, manager, gateway))
        .unwrap_or_default();
    ModelRouterStickySessionView {
        session_key: entry.session_key.clone(),
        session_source: entry.session_source.clone(),
        model_id: model_id.to_string(),
        model_display_name,
        route_id: route.map(|route| route.id.clone()),
        effective_sticky_mode,
        target_id: entry.target_id.clone(),
        provider_id: provider_id.clone(),
        provider_name: provider_display_name(&provider_id, &context.provider_names),
        target_model: entry.target_model.clone(),
        account_key: entry.account_key.clone(),
        account_display_name,
        api_key_id: entry.api_key_id.clone(),
        api_key_name,
        hit_count: entry.hit_count,
        last_used_at: entry.last_used_at,
        remaining_secs: entry.remaining_secs,
        rebind_candidates,
    }
}

fn clear_channel_credential_sticky(
    manager: &PluginManagerState,
    provider_id: &str,
    session_key: &str,
) {
    let provider_id = provider_id.trim();
    let session_key = session_key.trim();
    if provider_id.is_empty() || session_key.is_empty() {
        return;
    }
    manager
        .gateway()
        .accounts
        .clear_sticky(provider_id, session_key);
    super::custom_channels::clear_custom_channel_key_sticky(provider_id, session_key);
}

/// Snapshot of live model-router sticky sessions, optionally for one model id.
/// Every lookup reads SQLite or in-memory caches; the Bun host is never started.
pub fn model_router_sticky_snapshot(
    manager: &PluginManagerState,
    gateway: Option<&ProxyGatewayState>,
    model_id: Option<&str>,
) -> Result<PluginModelRouterStickySnapshot, String> {
    let model_filter = model_id.map(str::trim).filter(|id| !id.is_empty());
    let context = load_sticky_view_context(manager)?;
    let entries = manager.model_router().list_sticky_entries(model_filter);
    let sessions: Vec<ModelRouterStickySessionView> = entries
        .iter()
        .map(|entry| build_sticky_session_view(entry, &context, manager, gateway))
        .collect();
    Ok(PluginModelRouterStickySnapshot {
        sticky_mode: context.policy.sticky_mode.clone(),
        sticky_ttl_secs: context.policy.sticky_ttl_secs,
        total_count: sessions.len(),
        sessions,
    })
}

/// Rebind one live sticky session to another target of its route.
///
/// Validates the route, target, channel availability and (when the binding
/// came through a plugin API key) that the key still exists, is enabled and
/// may use the target channel. Clears the old channel's credential-level
/// sticky binding before returning the updated view.
pub fn model_router_rebind_sticky_session(
    manager: &PluginManagerState,
    gateway: Option<&ProxyGatewayState>,
    input: &ModelRouterStickyRebindInput,
) -> Result<ModelRouterStickySessionView, String> {
    let session_key = input.session_key.trim();
    let model_id = input.model_id.trim();
    let target_id = input.target_id.trim();
    if session_key.is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    if model_id.is_empty() {
        return Err("model_id cannot be empty".to_string());
    }
    if target_id.is_empty() {
        return Err("target_id cannot be empty".to_string());
    }
    let db = manager.db();
    let context = load_sticky_view_context(manager)?;
    let entries = manager.model_router().list_sticky_entries(Some(model_id));
    let current = entries
        .into_iter()
        .find(|entry| entry.session_key == session_key)
        .ok_or_else(|| {
            format!(
                "Sticky session for model '{model_id}' and session '{session_key}' was not found"
            )
        })?;
    let route = context
        .routes
        .get(model_id)
        .cloned()
        .ok_or_else(|| format!("Model route '{model_id}' was not found"))?;
    if !route.enabled {
        return Err(format!("Model route '{model_id}' is disabled"));
    }
    let target = route
        .targets
        .iter()
        .find(|target| target.id.trim() == target_id)
        .cloned()
        .ok_or_else(|| format!("Model route target '{target_id}' was not found"))?;
    if !target.enabled {
        return Err(format!("Model route target '{target_id}' is disabled"));
    }
    if target.id.trim() == current.target_id.trim() {
        return Err(format!(
            "Sticky session is already bound to target '{target_id}'"
        ));
    }
    if !context.availability.target_available(&target) {
        return Err(format!(
            "Model route target '{target_id}' is not available"
        ));
    }
    if let Some(key_id) = current
        .api_key_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        let record = super::api_keys::store::get_api_key(db, key_id)?
            .ok_or_else(|| format!("API key '{key_id}' was not found"))?;
        if !record.enabled {
            return Err(format!("API key '{key_id}' is disabled"));
        }
        if !record.allows_channel(&target.provider_id) {
            return Err(format!(
                "API key '{key_id}' is not allowed to use channel '{}'",
                target.provider_id.trim()
            ));
        }
    }
    let ttl = context.policy.sticky_ttl();
    let snapshot = manager
        .model_router()
        .rebind_sticky(session_key, model_id, &target, ttl)?;
    let old_provider_id = snapshot
        .previous_provider_id
        .clone()
        .unwrap_or_else(|| current.provider_id.clone());
    clear_channel_credential_sticky(manager, &old_provider_id, session_key);
    Ok(build_sticky_session_view(
        &snapshot, &context, manager, gateway,
    ))
}

/// Delete one sticky session and clear its old channel's credential sticky.
pub fn model_router_delete_sticky_session(
    manager: &PluginManagerState,
    input: &ModelRouterStickySessionKeyInput,
) -> Result<bool, String> {
    let session_key = input.session_key.trim();
    let model_id = input.model_id.trim();
    if session_key.is_empty() {
        return Err("session_key cannot be empty".to_string());
    }
    if model_id.is_empty() {
        return Err("model_id cannot be empty".to_string());
    }
    let Some(provider_id) = manager.model_router().remove_sticky(session_key, model_id) else {
        return Ok(false);
    };
    clear_channel_credential_sticky(manager, &provider_id, session_key);
    Ok(true)
}

/// Clear sticky sessions of one model (or every model) and clear each old
/// channel's credential-level sticky binding.
pub fn model_router_clear_sticky_sessions(
    manager: &PluginManagerState,
    model_id: Option<&str>,
) -> Result<usize, String> {
    let model_filter = model_id.map(str::trim).filter(|id| !id.is_empty());
    let cleared = manager.model_router().clear_sticky(model_filter);
    for (provider_id, session_key) in &cleared {
        clear_channel_credential_sticky(manager, provider_id, session_key);
    }
    Ok(cleared.len())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_router_list_sticky_sessions(
    manager: State<'_, PluginManagerState>,
    gateway: State<'_, crate::coding::proxy_gateway::ProxyGatewayState>,
    model_id: Option<String>,
) -> Result<PluginModelRouterStickySnapshot, String> {
    model_router_sticky_snapshot(manager.inner(), Some(gateway.inner()), model_id.as_deref())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_router_rebind_sticky_session(
    manager: State<'_, PluginManagerState>,
    gateway: State<'_, crate::coding::proxy_gateway::ProxyGatewayState>,
    input: ModelRouterStickyRebindInput,
) -> Result<ModelRouterStickySessionView, String> {
    model_router_rebind_sticky_session(manager.inner(), Some(gateway.inner()), &input)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_router_delete_sticky_session(
    manager: State<'_, PluginManagerState>,
    input: ModelRouterStickySessionKeyInput,
) -> Result<bool, String> {
    model_router_delete_sticky_session(manager.inner(), &input)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_model_router_clear_sticky_sessions(
    manager: State<'_, PluginManagerState>,
    model_id: Option<String>,
) -> Result<usize, String> {
    model_router_clear_sticky_sessions(manager.inner(), model_id.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    fn target(provider_id: &str, target_model: &str) -> ModelRouteTargetInput {
        ModelRouteTargetInput {
            provider_id: provider_id.to_string(),
            target_model: target_model.to_string(),
            ..ModelRouteTargetInput::default()
        }
    }

    fn route_input(
        model_id: &str,
        targets: Vec<ModelRouteTargetInput>,
    ) -> PluginModelRouteUpsertInput {
        PluginModelRouteUpsertInput {
            model_id: model_id.to_string(),
            targets: Some(targets),
            ..PluginModelRouteUpsertInput::default()
        }
    }

    fn stored_route(model_id: &str, targets: Vec<ModelRouteTarget>) -> PluginModelRouteRecord {
        PluginModelRouteRecord {
            id: format!("route-{model_id}"),
            model_id: model_id.to_string(),
            developer: String::new(),
            display_name: String::new(),
            model_type: default_model_type(),
            remark: String::new(),
            model_card: PluginModelRouteCard::default(),
            enabled: true,
            load_balancer_strategy: POLICY_INHERIT.to_string(),
            sticky_mode: POLICY_INHERIT.to_string(),
            targets,
            sort_order: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn stored_target(id: &str, provider_id: &str, weight: u32, priority: i32) -> ModelRouteTarget {
        ModelRouteTarget {
            id: id.to_string(),
            plugin_spec: String::new(),
            provider_id: provider_id.to_string(),
            target_model: "upstream".to_string(),
            priority,
            weight,
            enabled: true,
            when: None,
        }
    }

    #[test]
    fn model_route_crud_roundtrips_through_sqlite() {
        let db = test_db();
        let mut input = route_input(
            "smart-model",
            vec![
                target("channel-a", "vendor-a"),
                target("channel-b", "vendor-b"),
            ],
        );
        input.display_name = Some("Smart Model".to_string());
        input.load_balancer_strategy = Some("failover".to_string());
        let saved = upsert_model_route(&db, input).expect("create route");
        assert_eq!(saved.model_id, "smart-model");
        assert_eq!(saved.display_name, "Smart Model");
        assert_eq!(saved.load_balancer_strategy, "failover");
        assert_eq!(saved.targets.len(), 2);
        assert!(saved.targets.iter().all(|target| !target.id.is_empty()));
        assert!(!saved.created_at.is_empty());
        assert_eq!(saved.created_at, saved.updated_at);

        let listed = list_model_routes(&db).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].targets[0].provider_id, "channel-a");
        assert_eq!(listed[0].created_at, saved.created_at);

        let disabled = set_model_route_enabled(&db, &saved.id, false).unwrap();
        assert!(!disabled.enabled);
        assert!(list_enabled_model_infos(&db).unwrap().is_empty());

        // Updating keeps the creation timestamp and the target ids.
        let mut update = route_input("smart-model", vec![target("channel-b", "vendor-b")]);
        update.id = Some(saved.id.clone());
        update.enabled = Some(true);
        let updated = upsert_model_route(&db, update).unwrap();
        assert_eq!(updated.created_at, saved.created_at);
        assert_eq!(updated.id, saved.id);

        assert!(delete_model_route(&db, &saved.id).unwrap());
        assert!(list_model_routes(&db).unwrap().is_empty());
    }

    #[test]
    fn route_validation_rejects_invalid_shapes() {
        let db = test_db();

        let error = upsert_model_route(&db, route_input("  ", vec![target("a", "m")]))
            .expect_err("empty model id");
        assert!(error.contains("model_id"), "{error}");

        let error = upsert_model_route(&db, route_input("bad\u{7}model", vec![target("a", "m")]))
            .expect_err("control char");
        assert!(error.contains("control"), "{error}");

        let error = upsert_model_route(
            &db,
            route_input("loop", vec![target(MODEL_ROUTER_PROVIDER_ID, "m")]),
        )
        .expect_err("self reference");
        assert!(error.contains("itself"), "{error}");

        let error = upsert_model_route(&db, route_input("empty-target", vec![target("a", "  ")]))
            .expect_err("empty target model");
        assert!(error.contains("target_model"), "{error}");

        let error = upsert_model_route(&db, route_input("bad-strategy", vec![target("a", "m")]));
        assert!(error.is_ok(), "default strategy is valid");
        let mut bad = route_input("bad-strategy-2", vec![target("a", "m")]);
        bad.load_balancer_strategy = Some("random".to_string());
        assert!(upsert_model_route(&db, bad).is_err());
        let mut bad = route_input("bad-sticky", vec![target("a", "m")]);
        bad.sticky_mode = Some("sometimes".to_string());
        assert!(upsert_model_route(&db, bad).is_err());
    }

    #[test]
    fn route_weights_and_priorities_are_normalized() {
        let db = test_db();
        let mut light = target("a", "m");
        light.weight = Some(0);
        light.priority = Some(5);
        let mut heavy = target("b", "m");
        heavy.weight = Some(9_999);
        heavy.priority = Some(0);
        let input = route_input("weights", vec![light, heavy]);
        let saved = upsert_model_route(&db, input).unwrap();
        assert_eq!(saved.targets[0].weight, MIN_TARGET_WEIGHT);
        assert_eq!(saved.targets[1].weight, MAX_TARGET_WEIGHT);
        assert_eq!(saved.targets[0].priority, 5);
        assert_eq!(saved.targets[1].priority, 0);
        assert!(saved.targets.iter().all(|target| target.enabled));
    }

    #[test]
    fn route_model_ids_are_unique_ignoring_surrounding_whitespace() {
        let db = test_db();
        upsert_model_route(&db, route_input("shared-model", vec![target("a", "m")])).unwrap();
        let error =
            upsert_model_route(&db, route_input("  shared-model  ", vec![target("b", "m")]))
                .expect_err("duplicate model id");
        assert!(error.contains("already exists"), "{error}");

        // The route itself may be saved again under its own id.
        let existing = list_model_routes(&db).unwrap().remove(0);
        let mut update = route_input("shared-model", vec![target("a", "m")]);
        update.id = Some(existing.id.clone());
        assert!(upsert_model_route(&db, update).is_ok());
    }

    #[test]
    fn legacy_route_json_decodes_with_card_field_defaults() {
        let db = test_db();
        // Shape written before the model-center fields existed.
        let legacy_payload = serde_json::json!({
            "modelId": "legacy-model",
            "displayName": "Legacy",
            "enabled": true,
            "loadBalancerStrategy": "default",
            "stickyMode": "default",
            "targets": [{
                "id": "target-legacy",
                "pluginSpec": "",
                "providerId": "channel-a",
                "targetModel": "vendor-a",
                "priority": 0,
                "weight": 100,
                "enabled": true
            }]
        });
        db.with_conn(|conn| db_put(conn, table(), "legacy-route", &legacy_payload))
            .unwrap();

        let routes = list_model_routes(&db).unwrap();
        assert_eq!(routes.len(), 1);
        let route = &routes[0];
        assert_eq!(route.model_id, "legacy-model");
        assert_eq!(route.developer, "");
        assert_eq!(route.model_type, DEFAULT_MODEL_TYPE);
        assert_eq!(route.remark, "");
        assert_eq!(route.model_card, PluginModelRouteCard::default());
        assert_eq!(route.targets.len(), 1);
        assert_eq!(list_enabled_model_infos(&db).unwrap().len(), 1);
    }

    #[test]
    fn route_without_targets_persists_but_is_not_published() {
        let db = test_db();
        let mut input = PluginModelRouteUpsertInput {
            model_id: "draft-model".to_string(),
            developer: Some("  Acme  ".to_string()),
            model_type: Some(" Embedding ".to_string()),
            remark: Some(" Fill channels later ".to_string()),
            targets: None,
            ..PluginModelRouteUpsertInput::default()
        };
        input.display_name = Some("Draft".to_string());
        let saved = upsert_model_route(&db, input).expect("create route without targets");
        assert!(saved.targets.is_empty());
        assert_eq!(saved.developer, "Acme");
        assert_eq!(saved.model_type, "embedding");
        assert_eq!(saved.remark, "Fill channels later");
        assert_eq!(saved.load_balancer_strategy, POLICY_INHERIT);
        assert_eq!(saved.sticky_mode, POLICY_INHERIT);
        assert!(saved.enabled);

        // An explicitly empty list is equally valid.
        let empty = upsert_model_route(
            &db,
            PluginModelRouteUpsertInput {
                model_id: "draft-model-2".to_string(),
                targets: Some(Vec::new()),
                ..PluginModelRouteUpsertInput::default()
            },
        )
        .expect("create route with an empty target list");
        assert!(empty.targets.is_empty());

        assert_eq!(list_model_routes(&db).unwrap().len(), 2);
        assert!(list_enabled_model_infos(&db).unwrap().is_empty());
        assert!(list_enabled_routable_routes(&db).unwrap().is_empty());
    }

    #[test]
    fn updating_model_info_only_keeps_targets_policies_and_enabled() {
        let db = test_db();
        let mut create = route_input(
            "info-model",
            vec![
                target("channel-a", "vendor-a"),
                target("channel-b", "vendor-b"),
            ],
        );
        create.display_name = Some("Original".to_string());
        create.load_balancer_strategy = Some("failover".to_string());
        create.sticky_mode = Some("prefer_previous_channel".to_string());
        create.model_card = Some(PluginModelRouteCard {
            context_limit: Some(128_000),
            ..PluginModelRouteCard::default()
        });
        let created = upsert_model_route(&db, create).unwrap();

        let update = PluginModelRouteUpsertInput {
            id: Some(created.id.clone()),
            model_id: "info-model".to_string(),
            developer: Some("New Vendor".to_string()),
            display_name: Some("Renamed".to_string()),
            model_type: Some("rerank".to_string()),
            remark: Some("Edited model info".to_string()),
            model_card: Some(PluginModelRouteCard {
                context_limit: Some(256_000),
                reasoning: true,
                ..PluginModelRouteCard::default()
            }),
            ..PluginModelRouteUpsertInput::default()
        };
        let updated = upsert_model_route(&db, update).unwrap();

        assert_eq!(updated.targets, created.targets, "targets must survive");
        assert_eq!(updated.load_balancer_strategy, "failover");
        assert_eq!(updated.sticky_mode, "prefer_previous_channel");
        assert!(updated.enabled);
        assert_eq!(updated.developer, "New Vendor");
        assert_eq!(updated.display_name, "Renamed");
        assert_eq!(updated.model_type, "rerank");
        assert_eq!(updated.remark, "Edited model info");
        assert_eq!(updated.model_card.context_limit, Some(256_000));
        assert!(updated.model_card.reasoning);
    }

    #[test]
    fn updating_targets_and_policies_only_keeps_model_info_and_card() {
        let db = test_db();
        let mut create = route_input("target-model", vec![target("channel-a", "vendor-a")]);
        create.developer = Some("Acme".to_string());
        create.display_name = Some("Acme Chat".to_string());
        create.model_type = Some("chat".to_string());
        create.remark = Some("keep me".to_string());
        create.model_card = Some(PluginModelRouteCard {
            context_limit: Some(200_000),
            max_output_tokens: Some(8_192),
            tool_call: true,
            vision: true,
            reasoning: true,
            temperature: true,
            input_modalities: vec!["text".to_string(), "image".to_string()],
            output_modalities: vec!["text".to_string()],
            reasoning_efforts: Vec::new(),
        });
        let created = upsert_model_route(&db, create).unwrap();

        let update = PluginModelRouteUpsertInput {
            id: Some(created.id.clone()),
            model_id: "target-model".to_string(),
            load_balancer_strategy: Some("weighted_round_robin".to_string()),
            sticky_mode: Some("disabled".to_string()),
            targets: Some(vec![
                target("channel-b", "vendor-b"),
                target("channel-c", "vendor-c"),
            ]),
            ..PluginModelRouteUpsertInput::default()
        };
        let updated = upsert_model_route(&db, update).unwrap();

        assert_eq!(updated.targets.len(), 2);
        assert_eq!(updated.targets[0].provider_id, "channel-b");
        assert_eq!(updated.load_balancer_strategy, "weighted_round_robin");
        assert_eq!(updated.sticky_mode, "disabled");
        assert_eq!(updated.developer, "Acme");
        assert_eq!(updated.display_name, "Acme Chat");
        assert_eq!(updated.model_type, "chat");
        assert_eq!(updated.remark, "keep me");
        assert_eq!(updated.model_card, created.model_card);
    }

    #[test]
    fn model_type_and_card_values_are_validated_and_cleaned() {
        let db = test_db();
        let mut bad_type = route_input("bad-type", vec![target("a", "m")]);
        bad_type.model_type = Some("bogus".to_string());
        let error = upsert_model_route(&db, bad_type).expect_err("invalid model type");
        assert!(error.contains("model type"), "{error}");

        for (input_type, expected) in [
            ("systemone", "systemone"),
            ("system_one", "systemone"),
            ("decisions", "decisions"),
            ("image_generation", "image"),
            ("video_generation", "video"),
            ("video", "video"),
            ("audio", "audio"),
        ] {
            let mut input = route_input(&format!("type-{input_type}"), vec![target("a", "m")]);
            input.model_type = Some(input_type.to_string());
            let saved = upsert_model_route(&db, input).expect("valid model type");
            assert_eq!(saved.model_type, expected);
        }

        let mut developer = route_input("bad-developer", vec![target("a", "m")]);
        developer.developer = Some("bad\u{7}vendor".to_string());
        let error = upsert_model_route(&db, developer).expect_err("control characters");
        assert!(error.contains("developer"), "{error}");

        let mut input = route_input("card-model", vec![target("a", "m")]);
        input.model_type = Some(String::new());
        input.model_card = Some(PluginModelRouteCard {
            context_limit: Some(0),
            max_output_tokens: Some(0),
            input_modalities: vec![
                " Image ".to_string(),
                "image".to_string(),
                "bogus".to_string(),
                "TEXT".to_string(),
                "pdf".to_string(),
            ],
            output_modalities: vec![
                "AUDIO".to_string(),
                "text".to_string(),
                "text".to_string(),
                "video".to_string(),
            ],
            reasoning_efforts: vec![
                " HIGH ".to_string(),
                "high".to_string(),
                "Medium".to_string(),
                "bogus".to_string(),
                "NONE".to_string(),
                "  ".to_string(),
            ],
            ..PluginModelRouteCard::default()
        });
        let saved = upsert_model_route(&db, input).unwrap();
        assert_eq!(saved.model_type, DEFAULT_MODEL_TYPE);
        assert_eq!(saved.model_card.context_limit, None);
        assert_eq!(saved.model_card.max_output_tokens, None);
        assert_eq!(
            saved.model_card.input_modalities,
            vec!["image".to_string(), "text".to_string(), "pdf".to_string()]
        );
        assert_eq!(
            saved.model_card.output_modalities,
            vec!["audio".to_string(), "text".to_string(), "video".to_string()]
        );
        assert_eq!(
            saved.model_card.reasoning_efforts,
            vec!["high".to_string(), "medium".to_string(), "none".to_string()]
        );

        // Persistence survives a fresh read and serializes camelCase for the UI.
        let stored = get_model_route_by_model_id(&db, "card-model")
            .unwrap()
            .expect("stored route");
        assert_eq!(
            stored.model_card.reasoning_efforts,
            vec!["high".to_string(), "medium".to_string(), "none".to_string()]
        );
        let value = serde_json::to_value(&stored).unwrap();
        assert_eq!(
            value["modelCard"]["reasoningEfforts"],
            serde_json::json!(["high", "medium", "none"])
        );

        // Records written before the field existed decode as an empty list.
        let legacy: PluginModelRouteCard =
            serde_json::from_value(serde_json::json!({ "contextLimit": 1000 })).unwrap();
        assert!(legacy.reasoning_efforts.is_empty());
    }

    fn seed_model_pricing_for_cost(
        db: &SqliteDbState,
        model_id: &str,
        input_cost: &str,
        output_cost: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO model_pricing (
                    model_id, display_name, input_cost_per_million, output_cost_per_million,
                    cache_read_cost_per_million, cache_creation_cost_per_million
                ) VALUES (?1, ?1, ?2, ?3, '0', '0')
                ON CONFLICT(model_id) DO UPDATE SET
                    input_cost_per_million = excluded.input_cost_per_million,
                    output_cost_per_million = excluded.output_cost_per_million,
                    cache_read_cost_per_million = excluded.cache_read_cost_per_million,
                    cache_creation_cost_per_million = excluded.cache_creation_cost_per_million",
                rusqlite::params![model_id, input_cost, output_cost],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("seed model pricing");
    }

    #[test]
    fn video_output_modality_is_kept_and_unknown_output_modalities_are_filtered() {
        let card = normalize_model_card(PluginModelRouteCard {
            input_modalities: vec!["text".to_string(), "image".to_string()],
            output_modalities: vec![
                " VIDEO ".to_string(),
                "video".to_string(),
                "image".to_string(),
                "text".to_string(),
                "audio".to_string(),
                "embedding".to_string(),
                "bogus".to_string(),
            ],
            ..PluginModelRouteCard::default()
        });
        assert_eq!(
            card.output_modalities,
            vec![
                "video".to_string(),
                "image".to_string(),
                "text".to_string(),
                "audio".to_string(),
            ]
        );
        assert_eq!(
            card.input_modalities,
            vec!["text".to_string(), "image".to_string()]
        );

        let db = test_db();
        let mut input = route_input("video-model", vec![target("a", "m")]);
        input.model_type = Some("video".to_string());
        input.model_card = Some(PluginModelRouteCard {
            output_modalities: vec!["video".to_string()],
            ..PluginModelRouteCard::default()
        });
        let saved = upsert_model_route(&db, input).expect("video route");
        assert_eq!(saved.model_card.output_modalities, vec!["video".to_string()]);
        let stored = get_model_route_by_model_id(&db, "video-model")
            .unwrap()
            .expect("stored video route");
        assert_eq!(stored.model_card.output_modalities, vec!["video".to_string()]);
    }

    #[test]
    fn route_card_ignores_legacy_cost_records_and_never_serializes_it() {
        // Records written while the card owned a `cost` block still decode:
        // the unknown field is ignored, and the card is no longer considered
        // configured just because a price was stored.
        let legacy: PluginModelRouteCard = serde_json::from_value(serde_json::json!({
            "contextLimit": 1000,
            "cost": { "input": 1.5, "output": 6.0 }
        }))
        .expect("legacy card with cost");
        assert_eq!(legacy.context_limit, Some(1000));

        let stored = serde_json::to_value(&legacy).unwrap();
        assert!(
            stored.get("cost").is_none(),
            "the card must never write a price back to the database"
        );
    }

    #[test]
    fn route_price_normalization_keeps_free_prices_and_drops_invalid_ones() {
        assert_eq!(normalize_route_price(0.0), Some(0.0));
        let negative_zero = normalize_route_price(-0.0).expect("negative zero is kept");
        assert_eq!(negative_zero, 0.0);
        assert!(!negative_zero.is_sign_negative());
        assert_eq!(normalize_route_price(-2.0), None);
        assert_eq!(normalize_route_price(f64::NAN), None);
        assert_eq!(normalize_route_price(f64::INFINITY), None);
        assert_eq!(normalize_route_price(f64::NEG_INFINITY), None);
    }

    #[test]
    fn resolve_model_route_cost_reports_the_matched_row_and_kind() {
        let db = test_db();
        seed_model_pricing_for_cost(&db, "cost-exact-model", "0.14", "0.28");
        seed_model_pricing_for_cost(&db, "deepseek-testone-alpha-0731", "3", "4");
        seed_model_pricing_for_cost(&db, "claude-cost-alias", "5", "25");

        let exact = resolve_model_route_cost(&db, "  cost-exact-model  ")
            .unwrap()
            .expect("exact pricing");
        assert_eq!(exact.matched_model_id, "cost-exact-model");
        assert_eq!(exact.match_kind, "exact");
        assert!((exact.input - 0.14).abs() < 1e-9);
        assert!((exact.output - 0.28).abs() < 1e-9);

        // A provider namespace prefix is stripped before matching, so the
        // lookup is a fallback over the real table row.
        let namespaced = resolve_model_route_cost(&db, "anthropic/cost-exact-model")
            .unwrap()
            .expect("namespaced pricing");
        assert_eq!(namespaced.match_kind, "fallback");
        assert_eq!(namespaced.matched_model_id, "cost-exact-model");
        assert_eq!(namespaced.input, exact.input);

        // A shorter family id matches the seeded variant by prefix.
        let prefix = resolve_model_route_cost(&db, "deepseek-testone-alpha")
            .unwrap()
            .expect("prefix pricing");
        assert_eq!(prefix.match_kind, "fallback");
        assert_eq!(prefix.matched_model_id, "deepseek-testone-alpha-0731");
        assert_eq!(prefix.input, 3.0);
        assert_eq!(prefix.output, 4.0);

        // Legacy `-thinking` aliases resolve to the base model.
        let alias = resolve_model_route_cost(&db, "claude-cost-alias-thinking")
            .unwrap()
            .expect("alias pricing");
        assert_eq!(alias.match_kind, "fallback");
        assert_eq!(alias.matched_model_id, "claude-cost-alias");
        assert_eq!(alias.input, 5.0);
        assert_eq!(alias.output, 25.0);

        assert_eq!(
            resolve_model_route_cost(&db, "unpriced-model-zz").unwrap(),
            None
        );
        assert_eq!(resolve_model_route_cost(&db, "   ").unwrap(), None);
    }

    #[test]
    fn importing_routes_merges_existing_entries_and_skips_duplicates() {
        let db = test_db();
        let items = vec![
            PluginModelRouteImportItem {
                model_id: "smart-model".to_string(),
                display_name: Some("Smart".to_string()),
                provider_id: "channel-a".to_string(),
                target_model: "vendor-a".to_string(),
                ..PluginModelRouteImportItem::default()
            },
            PluginModelRouteImportItem {
                model_id: "smart-model".to_string(),
                provider_id: "channel-b".to_string(),
                target_model: "vendor-b".to_string(),
                ..PluginModelRouteImportItem::default()
            },
            PluginModelRouteImportItem {
                model_id: "other-model".to_string(),
                provider_id: "channel-c".to_string(),
                target_model: "vendor-c".to_string(),
                ..PluginModelRouteImportItem::default()
            },
        ];

        let first = import_model_routes(&db, &items, false).unwrap();
        assert_eq!((first.created, first.updated, first.skipped), (2, 0, 0));
        let smart = first
            .routes
            .iter()
            .find(|route| route.model_id == "smart-model")
            .unwrap();
        // Same-batch items for one new model merge into a single route.
        assert_eq!(smart.targets.len(), 2);
        assert_eq!(smart.display_name, "Smart");

        // Without merge, an existing model is skipped entirely.
        let second = import_model_routes(&db, &items, false).unwrap();
        assert_eq!((second.created, second.updated, second.skipped), (0, 0, 3));

        // With merge, a new pair is appended and an existing pair is skipped.
        let mut third_items = items.clone();
        third_items.push(PluginModelRouteImportItem {
            model_id: "smart-model".to_string(),
            provider_id: "channel-z".to_string(),
            target_model: "vendor-z".to_string(),
            ..PluginModelRouteImportItem::default()
        });
        let third = import_model_routes(&db, &third_items, true).unwrap();
        assert_eq!((third.created, third.updated, third.skipped), (0, 1, 3));
        let smart = third
            .routes
            .iter()
            .find(|route| route.model_id == "smart-model")
            .unwrap();
        assert_eq!(smart.targets.len(), 3);
    }

    #[test]
    fn enabled_model_infos_publish_every_enabled_route() {
        let db = test_db();
        let mut first = route_input("alpha", vec![target("a", "m")]);
        first.display_name = Some("Alpha Model".to_string());
        upsert_model_route(&db, first).unwrap();
        let second = upsert_model_route(&db, route_input("beta", vec![target("b", "m")])).unwrap();
        set_model_route_enabled(&db, &second.id, false).unwrap();

        let models = list_enabled_model_infos(&db).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "alpha");
        assert_eq!(models[0].name, "Alpha Model");
        assert_eq!(models[0].npm, MODEL_ROUTER_MODEL_NPM);

        let row = provider_row_from_enabled_routes(&db).unwrap();
        assert_eq!(row.id, MODEL_ROUTER_PROVIDER_ID);
        assert_eq!(row.spec, MODEL_ROUTER_PLUGIN_SPEC);
        assert_eq!(row.name, MODEL_ROUTER_DISPLAY_NAME);
        assert_eq!(row.models.len(), 1);

        let empty_db = test_db();
        assert!(provider_row_from_enabled_routes(&empty_db)
            .unwrap_err()
            .contains("至少启用一个模型"));
    }

    #[test]
    fn enabled_model_infos_skip_routes_without_enabled_targets() {
        let db = test_db();
        upsert_model_route(&db, route_input("alpha", vec![target("a", "m")])).unwrap();
        let mut disabled = target("b", "m");
        disabled.enabled = Some(false);
        upsert_model_route(&db, route_input("no-targets", vec![disabled])).unwrap();
        // One enabled target is enough to keep the route published.
        let mut mixed_disabled = target("c", "m");
        mixed_disabled.enabled = Some(false);
        let mut mixed_enabled = target("d", "m");
        mixed_enabled.enabled = Some(true);
        upsert_model_route(
            &db,
            route_input("mixed", vec![mixed_disabled, mixed_enabled]),
        )
        .unwrap();

        let ids = list_enabled_model_infos(&db)
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["alpha".to_string(), "mixed".to_string()]);

        let row = provider_row_from_enabled_routes(&db).unwrap();
        assert_eq!(row.models.len(), 2);
    }

    #[test]
    fn provider_row_errors_when_every_enabled_route_has_only_disabled_targets() {
        let db = test_db();
        let mut disabled = target("a", "m");
        disabled.enabled = Some(false);
        upsert_model_route(&db, route_input("no-targets", vec![disabled])).unwrap();

        let error = provider_row_from_enabled_routes(&db).unwrap_err();
        assert!(error.contains("至少启用一个模型"), "{error}");
    }

    fn create_test_custom_channel(db: &SqliteDbState, name: &str) -> String {
        create_test_custom_channel_with_models(db, name, Vec::new())
    }

    fn create_test_custom_channel_with_models(
        db: &SqliteDbState,
        name: &str,
        models: Vec<crate::plugins::custom_channels::CustomChannelModel>,
    ) -> String {
        crate::plugins::custom_channels::create_custom_channel(
            db,
            crate::plugins::custom_channels::CustomChannelCreateInput {
                name: name.to_string(),
                protocol: "openai-chat".to_string(),
                base_url: "https://channel.example.com/v1".to_string(),
                api_key: "sk-test-channel".to_string(),
                key_strategy: None,
                header_overrides: None,
                body_overrides: None,
                transform_options: None,
                endpoints: None,
                model_protocols: None,
                tags: None,
                models,
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                usage_query: None,
                enabled: Some(true),
                remark: None,
                proxy: None,
                rate_limit: None,
            },
        )
        .expect("create custom channel")
        .id
    }

    fn custom_model(
        id: &str,
        api_id: &str,
    ) -> crate::plugins::custom_channels::CustomChannelModel {
        crate::plugins::custom_channels::CustomChannelModel {
            id: id.to_string(),
            name: String::new(),
            api_id: api_id.to_string(),
        }
    }

    fn set_test_custom_channel_models(
        db: &SqliteDbState,
        id: &str,
        models: Vec<crate::plugins::custom_channels::CustomChannelModel>,
    ) {
        crate::plugins::custom_channels::update_custom_channel(
            db,
            crate::plugins::custom_channels::CustomChannelUpdateInput {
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
                models: Some(models),
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                usage_query: None,
                enabled: None,
                remark: None,
                proxy: None,
                rate_limit: None,
            },
        )
        .expect("update custom channel models");
    }

    fn target_with_spec_model(
        provider_id: &str,
        plugin_spec: &str,
        target_model: &str,
    ) -> ModelRouteTargetInput {
        ModelRouteTargetInput {
            plugin_spec: Some(plugin_spec.to_string()),
            provider_id: provider_id.to_string(),
            target_model: target_model.to_string(),
            ..ModelRouteTargetInput::default()
        }
    }

    fn set_test_custom_channel_enabled(db: &SqliteDbState, id: &str, enabled: bool) {
        crate::plugins::custom_channels::update_custom_channel(
            db,
            crate::plugins::custom_channels::CustomChannelUpdateInput {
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
                usage_query: None,
                enabled: Some(enabled),
                remark: None,
                proxy: None,
                rate_limit: None,
            },
        )
        .expect("update custom channel");
    }

    fn target_with_spec(provider_id: &str, plugin_spec: &str) -> ModelRouteTargetInput {
        ModelRouteTargetInput {
            plugin_spec: Some(plugin_spec.to_string()),
            provider_id: provider_id.to_string(),
            target_model: "upstream".to_string(),
            ..ModelRouteTargetInput::default()
        }
    }

    fn published_model_ids(db: &SqliteDbState) -> Vec<String> {
        list_enabled_model_infos(db)
            .expect("enabled model infos")
            .into_iter()
            .map(|model| model.id)
            .collect()
    }

    #[test]
    fn routes_pointing_only_to_a_disabled_custom_channel_are_hidden() {
        let db = test_db();
        let channel_id = create_test_custom_channel(&db, "Primary channel");
        upsert_model_route(
            &db,
            route_input(
                "custom-model",
                vec![target_with_spec(
                    &channel_id,
                    crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                )],
            ),
        )
        .unwrap();

        assert_eq!(published_model_ids(&db), vec!["custom-model"]);

        set_test_custom_channel_enabled(&db, &channel_id, false);
        assert!(list_enabled_routable_routes(&db).unwrap().is_empty());
        assert!(list_enabled_model_infos(&db).unwrap().is_empty());

        set_test_custom_channel_enabled(&db, &channel_id, true);
        assert_eq!(published_model_ids(&db), vec!["custom-model"]);
    }

    #[test]
    fn routes_pointing_to_a_deleted_custom_channel_are_hidden() {
        let db = test_db();
        let channel_id = create_test_custom_channel(&db, "Deleted channel");
        upsert_model_route(
            &db,
            route_input(
                "deleted-model",
                vec![target_with_spec(
                    &channel_id,
                    crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                )],
            ),
        )
        .unwrap();
        assert_eq!(published_model_ids(&db), vec!["deleted-model"]);

        crate::plugins::custom_channels::delete_custom_channel(&db, &channel_id).unwrap();

        assert!(list_enabled_routable_routes(&db).unwrap().is_empty());
        assert!(list_enabled_model_infos(&db).unwrap().is_empty());
    }

    #[test]
    fn route_stays_published_while_one_custom_channel_is_usable() {
        let db = test_db();
        let disabled_channel = create_test_custom_channel(&db, "Disabled channel");
        let enabled_channel = create_test_custom_channel(&db, "Enabled channel");
        set_test_custom_channel_enabled(&db, &disabled_channel, false);
        upsert_model_route(
            &db,
            route_input(
                "mixed-custom-model",
                vec![
                    target_with_spec(
                        &disabled_channel,
                        crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                    ),
                    target_with_spec(
                        &enabled_channel,
                        crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                    ),
                ],
            ),
        )
        .unwrap();

        assert_eq!(published_model_ids(&db), vec!["mixed-custom-model"]);
        assert_eq!(
            list_enabled_routable_routes(&db).unwrap().len(),
            1,
            "one usable channel keeps the route published"
        );
    }

    #[test]
    fn routes_pointing_to_a_disabled_installed_plugin_are_hidden() {
        use crate::plugins::types::InstalledPluginRecord;

        let db = test_db();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "demo-plugin".to_string(),
                spec: "demo-plugin@1.0.0".to_string(),
                package_name: "demo-plugin".to_string(),
                enabled: false,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        upsert_model_route(
            &db,
            route_input(
                "plugin-model",
                vec![target_with_spec("demo-provider", "demo-plugin@1.0.0")],
            ),
        )
        .unwrap();
        // The package name matches the installed record too.
        upsert_model_route(
            &db,
            route_input(
                "plugin-package-model",
                vec![target_with_spec("demo-provider-2", "demo-plugin")],
            ),
        )
        .unwrap();

        assert!(list_enabled_routable_routes(&db).unwrap().is_empty());
        assert!(list_enabled_model_infos(&db).unwrap().is_empty());

        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "demo-plugin".to_string(),
                spec: "demo-plugin@1.0.0".to_string(),
                package_name: "demo-plugin".to_string(),
                enabled: true,
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let mut ids = published_model_ids(&db);
        ids.sort();
        assert_eq!(ids, vec!["plugin-model", "plugin-package-model"]);
    }

    #[test]
    fn routes_to_channels_with_every_account_disabled_are_hidden() {
        use crate::plugins::types::PluginAccountMetaRecord;

        let root = tempfile::tempdir().unwrap();
        let db = test_db();
        let manager = crate::plugins::PluginManager::new(db.clone(), root.path().join("app-data"));
        manager.paths().ensure_dirs().unwrap();
        std::fs::write(
            manager.paths().auth_path(),
            serde_json::json!({
                "demo-provider": { "type": "api", "key": "sk-first" },
                "demo-provider#2": { "type": "api", "key": "sk-second" },
            })
            .to_string(),
        )
        .unwrap();
        for account in ["demo-provider", "demo-provider#2"] {
            store::upsert_account_meta(
                &db,
                &PluginAccountMetaRecord {
                    id: account.to_string(),
                    plugin_id: "demo-plugin".to_string(),
                    provider_id: "demo-provider".to_string(),
                    enabled: false,
                    ..PluginAccountMetaRecord::default()
                },
            )
            .unwrap();
        }
        upsert_model_route(
            &db,
            route_input("account-model", vec![target("demo-provider", "upstream")]),
        )
        .unwrap();

        assert!(
            list_enabled_routable_routes_with_manager(&db, Some(&manager))
                .unwrap()
                .is_empty(),
            "every signed-in account is disabled, so the route cannot serve"
        );
        assert!(list_enabled_model_infos_with_manager(&db, Some(&manager))
            .unwrap()
            .is_empty());

        // Enabling one account makes the channel usable again.
        store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "demo-provider#2".to_string(),
                plugin_id: "demo-plugin".to_string(),
                provider_id: "demo-provider".to_string(),
                enabled: true,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();

        assert_eq!(
            list_enabled_routable_routes_with_manager(&db, Some(&manager))
                .unwrap()
                .len(),
            1
        );
        let ids = list_enabled_model_infos_with_manager(&db, Some(&manager))
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["account-model"]);
    }

    #[test]
    fn sticky_disabled_mode_never_hoists_a_previous_channel() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-disabled",
            vec![
                stored_target("a", "channel-a", 1, 0),
                stored_target("b", "channel-b", 100, 0),
            ],
        );
        let disabled = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
        };
        let never_cooling = |_: &ModelRouteTarget| false;

        // Successes are still recorded, but the disabled mode ignores them.
        runtime.record_success(Some("session"), &route.model_id, "a", disabled.sticky_ttl());
        let ordered = runtime.select_targets(&route, &disabled, Some("session"), never_cooling);
        assert_eq!(
            ordered
                .iter()
                .map(|target| target.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "a"],
            "the highest weight stays first"
        );

        // Switching the mode back proves the entry exists: the mode, not the
        // write, is what suppresses the hoist.
        let prefer = ModelRouterPolicy {
            sticky_mode: "prefer_previous_channel".to_string(),
            ..disabled.clone()
        };
        let ordered = runtime.select_targets(&route, &prefer, Some("session"), never_cooling);
        assert_eq!(ordered[0].id, "a");
    }

    #[test]
    fn sticky_cache_stays_bounded_and_evicts_the_earliest_expiring_entry() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-capacity",
            vec![
                stored_target("a", "channel-a", 1, 0),
                stored_target("b", "channel-b", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_channel".to_string(),
            sticky_ttl_secs: 1800,
        };
        let never_cooling = |_: &ModelRouteTarget| false;

        // Distinct TTLs make the expiry order the insertion order.
        runtime.record_success(
            Some("oldest"),
            &route.model_id,
            "a",
            Duration::from_secs(30),
        );
        for index in 1..STICKY_CAPACITY {
            runtime.record_success(
                Some(&format!("session-{index}")),
                &route.model_id,
                "a",
                Duration::from_secs(600 + index as u64),
            );
        }
        assert_eq!(runtime.sticky_entry_count(), STICKY_CAPACITY);
        assert_eq!(
            runtime.select_targets(&route, &policy, Some("oldest"), never_cooling)[0].id,
            "a",
            "the cache is full but the earliest entry has not expired yet"
        );

        // One more write evicts the earliest expiry, never the newest entry.
        runtime.record_success(
            Some("newest"),
            &route.model_id,
            "a",
            Duration::from_secs(3600),
        );
        assert_eq!(runtime.sticky_entry_count(), STICKY_CAPACITY);
        assert_eq!(
            runtime.select_targets(&route, &policy, Some("oldest"), never_cooling)[0].id,
            "b",
            "the earliest-expiring entry was evicted"
        );
        assert_eq!(
            runtime.select_targets(&route, &policy, Some("session-1"), never_cooling)[0].id,
            "a"
        );
        assert_eq!(
            runtime.select_targets(&route, &policy, Some("newest"), never_cooling)[0].id,
            "a"
        );
    }

    #[test]
    fn sticky_success_hoists_the_previous_channel_and_expires() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-model",
            vec![
                stored_target("a", "channel-a", 1, 0),
                stored_target("b", "channel-b", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_channel".to_string(),
            sticky_ttl_secs: 1800,
        };
        let never_cooling = |_: &ModelRouteTarget| false;

        // Without a session the highest weight wins: b.
        let ordered = runtime.select_targets(&route, &policy, Some("session-1"), never_cooling);
        assert_eq!(ordered[0].id, "b");

        runtime.record_success(Some("session-1"), &route.model_id, "a", policy.sticky_ttl());
        let ordered = runtime.select_targets(&route, &policy, Some("session-1"), never_cooling);
        assert_eq!(
            ordered
                .iter()
                .map(|target| target.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"],
            "the previous channel is hoisted and removed from the remaining order"
        );
        // Another session is untouched.
        let ordered = runtime.select_targets(&route, &policy, Some("session-2"), never_cooling);
        assert_eq!(ordered[0].id, "b");

        // An expired entry falls back to the ordinary ordering.
        runtime.record_success(Some("session-3"), &route.model_id, "a", Duration::ZERO);
        let ordered = runtime.select_targets(&route, &policy, Some("session-3"), never_cooling);
        assert_eq!(ordered[0].id, "b");

        // `disabled` sticky mode ignores recorded entries entirely.
        let disabled = ModelRouterPolicy {
            sticky_mode: "disabled".to_string(),
            ..policy.clone()
        };
        let ordered = runtime.select_targets(&route, &disabled, Some("session-1"), never_cooling);
        assert_eq!(ordered[0].id, "b");
    }

    #[test]
    fn sticky_targets_that_are_cooling_are_not_pinned() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-cooling",
            vec![
                stored_target("a", "channel-a", 1, 0),
                stored_target("b", "channel-b", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            ..ModelRouterPolicy::default()
        };
        runtime.record_success(Some("session"), &route.model_id, "a", policy.sticky_ttl());
        let ordered =
            runtime.select_targets(&route, &policy, Some("session"), |target| target.id == "a");
        assert_eq!(ordered[0].id, "b");
        assert_eq!(
            ordered.len(),
            2,
            "the cooling sticky target stays a fallback"
        );

        // A channel that no longer exists under the route is ignored too.
        runtime.record_success(Some("other"), &route.model_id, "gone", policy.sticky_ttl());
        let ordered = runtime.select_targets(&route, &policy, Some("other"), |_| false);
        assert_eq!(ordered[0].id, "b");
    }

    #[test]
    fn priority_layers_order_before_strategy_scores() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "priority-model",
            vec![
                stored_target("low", "channel-low", 1_000, 5),
                stored_target("high", "channel-high", 1, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            ..ModelRouterPolicy::default()
        };
        let ordered = runtime.select_targets(&route, &policy, None, |_| false);
        assert_eq!(
            ordered
                .iter()
                .map(|target| target.id.as_str())
                .collect::<Vec<_>>(),
            vec!["high", "low"]
        );
    }

    #[test]
    fn cooling_targets_sort_behind_healthy_ones_inside_a_priority_layer() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "cooldown-model",
            vec![
                stored_target("a", "channel-a", 100, 0),
                stored_target("b", "channel-b", 1, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            ..ModelRouterPolicy::default()
        };
        let ordered = runtime.select_targets(&route, &policy, None, |target| target.id == "a");
        assert_eq!(
            ordered
                .iter()
                .map(|target| target.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "a"]
        );
    }

    fn selected_ids(selected: &[SelectedModelRouteTarget]) -> Vec<(&str, bool)> {
        selected
            .iter()
            .map(|item| (item.target.id.as_str(), item.sticky_hit))
            .collect()
    }

    #[test]
    fn cooling_targets_sort_behind_healthy_ones_across_priority_layers() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "cross-priority-cooling",
            vec![
                stored_target("primary", "channel-primary", 100, 0),
                stored_target("backup", "channel-backup", 100, 1),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
        };
        let selected = runtime.select_targets_matching_with_meta(
            &route,
            &policy,
            None,
            |_| true,
            |target| target.id == "primary",
        );
        assert_eq!(
            selected_ids(&selected),
            vec![("backup", false), ("primary", false)],
            "a healthy lower-priority channel must beat a cooling higher-priority one"
        );
    }

    #[test]
    fn rate_limit_exhausted_targets_are_not_sticky_pinned_and_sort_last() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "rate-limit-exhausted",
            vec![
                stored_target("primary", "channel-primary", 100, 0),
                stored_target("backup", "channel-backup", 100, 1),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_channel".to_string(),
            sticky_ttl_secs: 1800,
        };
        runtime.record_success(
            Some("session"),
            &route.model_id,
            "primary",
            policy.sticky_ttl(),
        );
        let selected = runtime.select_targets_matching_with_meta_and_rate_limit(
            &route,
            &policy,
            Some("session"),
            |_| true,
            |_| false,
            |target| ModelRouteRateLimitHint {
                exhausted: target.id == "primary",
                ..Default::default()
            },
        );
        assert_eq!(
            selected_ids(&selected),
            vec![("backup", false), ("primary", false)],
            "an exhausted sticky target is neither promoted nor dropped"
        );
    }

    #[test]
    fn adaptive_rate_limit_load_ratio_prefers_idle_channel() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "adaptive-load-ratio",
            vec![
                stored_target("busy", "channel-busy", 100, 0),
                stored_target("idle", "channel-idle", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "adaptive".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
        };
        let selected = runtime.select_targets_matching_with_meta_and_rate_limit(
            &route,
            &policy,
            None,
            |_| true,
            |_| false,
            |target| ModelRouteRateLimitHint {
                load_ratio: if target.id == "busy" { 0.9 } else { 0.0 },
                ..Default::default()
            },
        );
        assert_eq!(
            selected
                .iter()
                .map(|item| item.target.id.as_str())
                .collect::<Vec<_>>(),
            vec!["idle", "busy"],
            "adaptive scoring must prefer the channel with more remaining quota"
        );

        // Without rate-limit pressure the configured order is preserved.
        let selected = runtime.select_targets_matching_with_meta_and_rate_limit(
            &route,
            &policy,
            None,
            |_| true,
            |_| false,
            |_| ModelRouteRateLimitHint::default(),
        );
        assert_eq!(
            selected
                .iter()
                .map(|item| item.target.id.as_str())
                .collect::<Vec<_>>(),
            vec!["busy", "idle"]
        );
    }

    fn concurrency_busy_hint(waiting: u32) -> ModelRouteRateLimitHint {
        ModelRouteRateLimitHint {
            concurrency_busy: true,
            load_ratio: 1.0,
            concurrency_waiting: waiting,
            ..Default::default()
        }
    }

    #[test]
    fn concurrency_busy_targets_sort_behind_ready_ones_for_all_strategies() {
        for strategy in ["failover", "weighted_round_robin", "adaptive"] {
            let runtime = ModelRouterRuntime::new();
            let route = stored_route(
                "busy-same-priority",
                vec![
                    stored_target("busy", "channel-busy", 100, 0),
                    stored_target("ready", "channel-ready", 100, 0),
                ],
            );
            let policy = ModelRouterPolicy {
                load_balancer_strategy: strategy.to_string(),
                sticky_mode: "disabled".to_string(),
                sticky_ttl_secs: 1800,
            };
            let selected = runtime.select_targets_matching_with_meta_and_rate_limit(
                &route,
                &policy,
                None,
                |_| true,
                |_| false,
                |target| {
                    if target.id == "busy" {
                        concurrency_busy_hint(2)
                    } else {
                        ModelRouteRateLimitHint::default()
                    }
                },
            );
            assert_eq!(
                selected
                    .iter()
                    .map(|item| item.target.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["ready", "busy"],
                "{strategy} must prefer the ready channel of the same priority"
            );
        }
    }

    #[test]
    fn weighted_round_robin_busy_layer_does_not_pollute_ready_cursor() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "wrr-busy-tier-cursor",
            vec![
                stored_target("a", "channel-a", 200, 0),
                stored_target("b", "channel-b", 100, 0),
                stored_target("c", "channel-c", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "weighted_round_robin".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
        };
        let select = |busy_a: bool| {
            runtime
                .select_targets_matching_with_meta_and_rate_limit(
                    &route,
                    &policy,
                    None,
                    |_| true,
                    |_| false,
                    |target| {
                        if busy_a && target.id == "a" {
                            concurrency_busy_hint(1)
                        } else {
                            ModelRouteRateLimitHint::default()
                        }
                    },
                )
                .into_iter()
                .map(|item| item.target.id)
                .collect::<Vec<_>>()
        };

        assert_eq!(select(false), vec!["a", "b", "c"]);
        // While `a` is busy the ready layer (b, c) and busy layer (a) must use
        // independent WRR cursors, so `a`'s single-target busy ordering cannot
        // reset the ready layer's weights.
        assert_eq!(select(true), vec!["b", "c", "a"]);
        assert_eq!(
            select(false),
            vec!["c", "a", "b"],
            "the ready-layer cursor must continue from where it left off"
        );
    }

    #[test]
    fn concurrency_busy_primary_overflows_to_ready_lower_priority() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "busy-cross-priority",
            vec![
                stored_target("primary", "channel-primary", 100, 0),
                stored_target("backup", "channel-backup", 100, 1),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
        };
        let select = |primary_hint: ModelRouteRateLimitHint, backup_hint: ModelRouteRateLimitHint| {
            runtime
                .select_targets_matching_with_meta_and_rate_limit(
                    &route,
                    &policy,
                    None,
                    |_| true,
                    |_| false,
                    |target| {
                        if target.id == "primary" {
                            primary_hint
                        } else {
                            backup_hint
                        }
                    },
                )
                .into_iter()
                .map(|item| item.target.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            select(
                concurrency_busy_hint(1),
                ModelRouteRateLimitHint::default()
            ),
            vec!["backup", "primary"],
            "a busy P0 channel must yield to a ready P1 channel"
        );
        assert_eq!(
            select(concurrency_busy_hint(2), concurrency_busy_hint(1)),
            vec!["primary", "backup"],
            "when every healthy channel is busy, priority order still decides"
        );
    }

    #[test]
    fn prefer_previous_channel_sticky_does_not_pin_busy_target_when_ready_exists() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-busy-prefer-channel",
            vec![
                stored_target("primary", "channel-primary", 100, 0),
                stored_target("sticky", "channel-sticky", 100, 1),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_channel".to_string(),
            sticky_ttl_secs: 1800,
        };
        runtime.record_success(
            Some("session"),
            &route.model_id,
            "sticky",
            policy.sticky_ttl(),
        );
        let select = |primary_busy: bool, sticky_busy: bool| {
            runtime.select_targets_matching_with_meta_and_rate_limit(
                &route,
                &policy,
                Some("session"),
                |_| true,
                |_| false,
                |target| {
                    let busy = if target.id == "primary" {
                        primary_busy
                    } else {
                        sticky_busy
                    };
                    if busy {
                        concurrency_busy_hint(1)
                    } else {
                        ModelRouteRateLimitHint::default()
                    }
                },
            )
        };
        // A ready healthy channel exists: sticky must not pin the session to
        // the busy sticky channel.
        assert_eq!(
            selected_ids(&select(false, true)),
            vec![("primary", false), ("sticky", false)]
        );
        // Every healthy channel is busy: sticky applies again inside the busy
        // tier and hoists the sticky channel across priorities.
        assert_eq!(
            selected_ids(&select(true, true)),
            vec![("sticky", true), ("primary", false)]
        );
    }

    #[test]
    fn prefer_previous_within_priority_sticky_does_not_pin_busy_target_when_ready_exists() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-busy-within-priority",
            vec![
                stored_target("a", "channel-a", 100, 0),
                stored_target("b", "channel-b", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_within_priority".to_string(),
            sticky_ttl_secs: 1800,
        };
        runtime.record_success(Some("session"), &route.model_id, "b", policy.sticky_ttl());
        let select = |a_busy: bool, b_busy: bool| {
            runtime.select_targets_matching_with_meta_and_rate_limit(
                &route,
                &policy,
                Some("session"),
                |_| true,
                |_| false,
                |target| {
                    let busy = if target.id == "a" { a_busy } else { b_busy };
                    if busy {
                        concurrency_busy_hint(1)
                    } else {
                        ModelRouteRateLimitHint::default()
                    }
                },
            )
        };
        assert_eq!(
            selected_ids(&select(false, true)),
            vec![("a", false), ("b", false)],
            "sticky b is busy while a is ready: a must serve without waiting"
        );
        assert_eq!(
            selected_ids(&select(true, true)),
            vec![("b", true), ("a", false)],
            "when every healthy channel is busy, sticky b is hoisted within its priority"
        );
    }

    #[test]
    fn adaptive_busy_layer_prefers_shallower_queue() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "adaptive-queue-depth",
            vec![
                stored_target("deep", "channel-deep", 100, 0),
                stored_target("shallow", "channel-shallow", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "adaptive".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
        };
        let selected = runtime.select_targets_matching_with_meta_and_rate_limit(
            &route,
            &policy,
            None,
            |_| true,
            |_| false,
            |target| {
                concurrency_busy_hint(if target.id == "deep" { 5 } else { 1 })
            },
        );
        assert_eq!(
            selected
                .iter()
                .map(|item| item.target.id.as_str())
                .collect::<Vec<_>>(),
            vec!["shallow", "deep"],
            "the shallower queue must win inside the adaptive busy layer"
        );
    }

    #[test]
    fn rollback_last_attempt_reverts_the_most_recent_attempt_and_is_safe_when_empty() {
        let runtime = ModelRouterRuntime::new();
        runtime.rollback_last_attempt("missing");
        assert!(
            !runtime.lock().targets.contains_key("missing"),
            "rolling back an unknown target must not create stats"
        );

        runtime.record_attempt("a");
        runtime.record_attempt("a");
        assert_eq!(
            runtime.lock().targets.get("a").map(|stats| stats.recent_attempts.len()),
            Some(2)
        );
        runtime.rollback_last_attempt("a");
        assert_eq!(
            runtime.lock().targets.get("a").map(|stats| stats.recent_attempts.len()),
            Some(1)
        );
        runtime.rollback_last_attempt("a");
        runtime.rollback_last_attempt("a");
        assert_eq!(
            runtime.lock().targets.get("a").map(|stats| stats.recent_attempts.len()),
            Some(0),
            "rolling back past an empty attempt window must be a no-op"
        );

        // Rolling back a rejected attempt restores the adaptive score.
        let route = stored_route(
            "rollback-adaptive",
            vec![
                stored_target("a", "channel-a", 100, 0),
                stored_target("b", "channel-b", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "adaptive".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
        };
        for _ in 0..15 {
            runtime.record_attempt("a");
        }
        let selected = runtime.select_targets_matching_with_meta(&route, &policy, None, |_| true, |_| false);
        assert_eq!(selected[0].target.id, "b");
        for _ in 0..15 {
            runtime.rollback_last_attempt("a");
        }
        let selected = runtime.select_targets_matching_with_meta(&route, &policy, None, |_| true, |_| false);
        assert_eq!(selected[0].target.id, "a");
    }

    #[test]
    fn prefer_previous_channel_pins_across_priorities_and_marks_sticky_hit() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-across-priorities",
            vec![
                stored_target("primary", "channel-primary", 100, 0),
                stored_target("backup", "channel-backup", 100, 1),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_channel".to_string(),
            sticky_ttl_secs: 1800,
        };
        runtime.record_success(Some("session"), &route.model_id, "backup", policy.sticky_ttl());
        let selected = runtime.select_targets_matching_with_meta(
            &route,
            &policy,
            Some("session"),
            |_| true,
            |_| false,
        );
        assert_eq!(
            selected_ids(&selected),
            vec![("backup", true), ("primary", false)]
        );
    }

    #[test]
    fn prefer_previous_within_priority_returns_to_higher_priority_when_healthy() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-within-priority-return",
            vec![
                stored_target("primary", "channel-primary", 100, 0),
                stored_target("backup", "channel-backup", 100, 1),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_within_priority".to_string(),
            sticky_ttl_secs: 1800,
        };
        runtime.record_success(Some("session"), &route.model_id, "backup", policy.sticky_ttl());
        let selected = runtime.select_targets_matching_with_meta(
            &route,
            &policy,
            Some("session"),
            |_| true,
            |_| false,
        );
        assert_eq!(
            selected_ids(&selected),
            vec![("primary", false), ("backup", true)],
            "a healthy higher-priority channel wins and sticky still marks the backup"
        );
    }

    #[test]
    fn prefer_previous_within_priority_pins_within_same_priority_group() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-within-priority-group",
            vec![
                stored_target("a", "channel-a", 100, 0),
                stored_target("b", "channel-b", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_within_priority".to_string(),
            sticky_ttl_secs: 1800,
        };
        runtime.record_success(Some("session"), &route.model_id, "b", policy.sticky_ttl());
        let selected = runtime.select_targets_matching_with_meta(
            &route,
            &policy,
            Some("session"),
            |_| true,
            |_| false,
        );
        assert_eq!(
            selected_ids(&selected),
            vec![("b", true), ("a", false)]
        );
    }

    #[test]
    fn prefer_previous_within_priority_uses_sticky_backup_while_primary_cooling() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "sticky-within-priority-cooling-primary",
            vec![
                stored_target("primary", "channel-primary", 100, 0),
                stored_target("backup-1", "channel-backup-1", 100, 1),
                stored_target("backup-2", "channel-backup-2", 100, 1),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "failover".to_string(),
            sticky_mode: "prefer_previous_within_priority".to_string(),
            sticky_ttl_secs: 1800,
        };
        runtime.record_success(
            Some("session"),
            &route.model_id,
            "backup-2",
            policy.sticky_ttl(),
        );
        let selected = runtime.select_targets_matching_with_meta(
            &route,
            &policy,
            Some("session"),
            |_| true,
            |target| target.id == "primary",
        );
        assert_eq!(
            selected_ids(&selected),
            vec![
                ("backup-2", true),
                ("backup-1", false),
                ("primary", false)
            ]
        );
    }

    #[test]
    fn prefer_previous_within_priority_is_accepted_by_sticky_mode_normalizers() {
        assert_eq!(
            normalize_global_sticky_mode(" Prefer_Previous_Within_Priority ").unwrap(),
            "prefer_previous_within_priority"
        );
        assert_eq!(
            normalize_route_sticky_mode(Some("prefer_previous_within_priority")).unwrap(),
            "prefer_previous_within_priority"
        );
        let settings = PluginSettings {
            model_router_sticky_mode: "prefer_previous_within_priority".to_string(),
            ..PluginSettings::default()
        };
        assert_eq!(
            ModelRouterPolicy::from_settings(&settings).sticky_mode,
            "prefer_previous_within_priority"
        );
        // The default stays `prefer_previous_channel`.
        assert_eq!(
            ModelRouterPolicy::from_settings(&PluginSettings::default()).sticky_mode,
            "prefer_previous_channel"
        );
    }

    #[test]
    fn weighted_round_robin_matches_the_configured_ratio() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "wrr-model",
            vec![
                stored_target("heavy", "channel-heavy", 200, 0),
                stored_target("light", "channel-light", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "weighted_round_robin".to_string(),
            ..ModelRouterPolicy::default()
        };
        let mut counts = HashMap::new();
        for _ in 0..30 {
            let ordered = runtime.select_targets(&route, &policy, None, |_| false);
            *counts.entry(ordered[0].id.clone()).or_insert(0_usize) += 1;
        }
        assert_eq!(counts.get("heavy").copied().unwrap_or(0), 20);
        assert_eq!(counts.get("light").copied().unwrap_or(0), 10);

        // The fallback chain still lists the heavier channel first.
        let ordered = runtime.select_targets(&route, &policy, None, |_| false);
        assert_eq!(ordered.len(), 2);
    }

    #[test]
    fn adaptive_strategy_deprioritizes_recent_failures_and_uneven_load() {
        let runtime = ModelRouterRuntime::new();
        let route = stored_route(
            "adaptive-model",
            vec![
                stored_target("a", "channel-a", 100, 0),
                stored_target("b", "channel-b", 100, 0),
            ],
        );
        let policy = ModelRouterPolicy {
            load_balancer_strategy: "adaptive".to_string(),
            ..ModelRouterPolicy::default()
        };
        assert_eq!(
            runtime.select_targets(&route, &policy, None, |_| false)[0].id,
            "a",
            "equal scores keep the configured order"
        );

        // Two consecutive failures push a behind b.
        runtime.record_failure("a");
        runtime.record_failure("a");
        assert_eq!(
            runtime.select_targets(&route, &policy, None, |_| false)[0].id,
            "b"
        );

        // A recovered channel gets its base score back.
        runtime.record_success(None, &route.model_id, "a", policy.sticky_ttl());
        assert_eq!(
            runtime.select_targets(&route, &policy, None, |_| false)[0].id,
            "a"
        );

        // Recent load on a's window deprioritizes it against a freshly used b?
        // Use many attempts on a and none on b; b must lead.
        for _ in 0..15 {
            runtime.record_attempt("a");
        }
        assert_eq!(
            runtime.select_targets(&route, &policy, None, |_| false)[0].id,
            "b"
        );
    }

    #[test]
    fn session_keys_come_from_headers_then_the_body() {
        let headers = vec![
            ("X-Magpie-Session".to_string(), "  ".to_string()),
            ("x-session-id".to_string(), " session-1 ".to_string()),
        ];
        assert_eq!(
            extract_session_key(&headers, b"{}"),
            Some("session-1".to_string())
        );

        let headers = vec![(
            "x-claude-code-session-id".to_string(),
            "claude-1".to_string(),
        )];
        assert_eq!(
            extract_session_key(&headers, br#"{"prompt_cache_key":"body-1"}"#),
            Some("claude-1".to_string())
        );

        assert_eq!(
            extract_session_key(&[], br#"{"prompt_cache_key":"body-1"}"#),
            Some("body-1".to_string())
        );
        assert_eq!(
            extract_session_key(&[], br#"{"metadata":{"user_id":"user-1"}}"#),
            Some("user-1".to_string())
        );
        assert_eq!(
            extract_session_key(&[], br#"{"metadata":{"user_id":""}}"#),
            None
        );
        assert_eq!(extract_session_key(&[], b"not json"), None);
    }

    #[test]
    fn provider_detection_accepts_the_id_or_the_builtin_spec() {
        assert!(is_model_router_provider(MODEL_ROUTER_PROVIDER_ID, None));
        assert!(is_model_router_provider(" model-router ", None));
        assert!(is_model_router_provider(
            "other",
            Some(MODEL_ROUTER_PLUGIN_SPEC)
        ));
        assert!(is_model_router_provider(
            "other",
            Some(" builtin:model-router ")
        ));
        assert!(!is_model_router_provider("other", None));
        assert!(!is_model_router_provider("model-router-x", None));
        assert!(!is_model_router_provider("other", Some("builtin:other")));
    }

    #[test]
    fn global_policy_values_are_validated() {
        assert_eq!(normalize_global_strategy(" Adaptive ").unwrap(), "adaptive");
        assert_eq!(
            normalize_global_strategy("weighted_round_robin").unwrap(),
            "weighted_round_robin"
        );
        assert!(normalize_global_strategy("default").is_err());
        assert!(normalize_global_sticky_mode("prefer_previous_channel").is_ok());
        assert!(normalize_global_sticky_mode("sometimes").is_err());

        let settings = PluginSettings {
            model_router_load_balancer_strategy: "unknown".to_string(),
            model_router_sticky_mode: "unknown".to_string(),
            model_router_sticky_ttl_secs: 0,
            ..PluginSettings::default()
        };
        let policy = ModelRouterPolicy::from_settings(&settings);
        assert_eq!(policy.load_balancer_strategy, "adaptive");
        assert_eq!(policy.sticky_mode, "prefer_previous_channel");
        assert_eq!(policy.sticky_ttl_secs, MIN_STICKY_TTL_SECS);
    }

    #[test]
    fn custom_middleware_strategy_ids_pass_validation() {
        assert_eq!(
            normalize_route_strategy(Some(" my-plugin/Reverse_1.2-rc ")).unwrap(),
            "my-plugin/Reverse_1.2-rc"
        );
        assert_eq!(
            normalize_route_strategy(Some(" Weighted_Round_Robin ")).unwrap(),
            "weighted_round_robin"
        );
        assert_eq!(
            normalize_route_strategy(Some("default")).unwrap(),
            POLICY_INHERIT
        );
        assert!(normalize_route_strategy(Some("random")).is_err());
        assert!(normalize_route_strategy(Some("a/b/c")).is_err());
        assert!(normalize_route_strategy(Some("/name")).is_err());
        assert!(normalize_route_strategy(Some("plugin/")).is_err());
        assert!(normalize_route_strategy(Some("plugin/-bad")).is_err());
        assert!(normalize_route_strategy(Some("plugin/bad name")).is_err());

        assert_eq!(
            normalize_global_strategy(" my-plugin/Reverse ").unwrap(),
            "my-plugin/Reverse"
        );
        assert!(normalize_global_strategy("plugin/").is_err());

        let settings = PluginSettings {
            model_router_load_balancer_strategy: "my-plugin/Reverse".to_string(),
            ..PluginSettings::default()
        };
        assert_eq!(
            ModelRouterPolicy::from_settings(&settings).load_balancer_strategy,
            "my-plugin/Reverse"
        );

        let db = test_db();
        let mut input = route_input("custom-strategy", vec![target("a", "m")]);
        input.load_balancer_strategy = Some("my-plugin/Reverse".to_string());
        let saved = upsert_model_route(&db, input).unwrap();
        assert_eq!(saved.load_balancer_strategy, "my-plugin/Reverse");
    }

    fn middleware_strategy_runtime(
        name: &str,
        source: &str,
        options: Value,
    ) -> (std::sync::Arc<super::super::middleware_rt::MiddlewareRuntime>, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("package.json"),
            serde_json::json!({
                "name": name,
                "magpie": { "middleware": "index.middleware.js" },
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(directory.join("index.middleware.js"), source).unwrap();
        let db = test_db();
        let record = super::super::types::InstalledPluginRecord {
            id: name.to_string(),
            spec: name.to_string(),
            package_name: name.to_string(),
            display_name: name.to_string(),
            version: "1.0.0".to_string(),
            kind: super::super::types::PluginKind::Middleware,
            enabled: true,
            source_type: "local".to_string(),
            local_path: directory.to_string_lossy().to_string(),
            middleware_entry: "index.middleware.js".to_string(),
            options,
            ..Default::default()
        };
        super::super::store::upsert_installed_plugin(&db, &record).unwrap();
        let paths = super::super::paths::PluginPaths::new(root.path().join("data"));
        paths.ensure_dirs().unwrap();
        let middleware =
            super::super::middleware_rt::MiddlewareRuntime::new_shared(db, paths, None);
        (middleware, root)
    }

    #[tokio::test]
    async fn middleware_strategy_reorders_targets_and_fails_open() {
        let source = r#"
            export const strategies = {
                reverse: (pool, seats) => seats.map((_, i) => i).reverse(),
                byKey: (pool, seats, options) => {
                    if (pool !== "route-router-strategy" || options.take !== 2
                        || seats.length !== 3 || seats[1].key !== "t-b") {
                        throw new Error("wrong input " + JSON.stringify([pool, seats, options]));
                    }
                    return [seats[2].key, seats[0].key, seats[1].key];
                },
                throws: () => { throw new Error("boom"); },
                invalid: () => [0, 0, 1],
            };
        "#;
        let (middleware, _root) = middleware_strategy_runtime(
            "router-strategy-probe",
            source,
            serde_json::json!({ "take": 2 }),
        );
        middleware.reload().await;
        let listed: Vec<String> = middleware
            .list_strategies()
            .into_iter()
            .map(|strategy| strategy.id)
            .collect();
        assert!(listed.contains(&"router-strategy-probe/reverse".to_string()));
        assert!(listed.contains(&"router-strategy-probe/byKey".to_string()));

        let router = ModelRouterRuntime::new();
        let policy = ModelRouterPolicy::default();
        let targets = || {
            vec![
                stored_target("t-a", "p-a", 100, 0),
                stored_target("t-b", "p-b", 100, 0),
                stored_target("t-c", "p-c", 100, 0),
            ]
        };
        let select_ids = |route: &PluginModelRouteRecord| {
            router
                .select_targets(route, &policy, None, |_| false)
                .into_iter()
                .map(|target| target.id)
                .collect::<Vec<_>>()
        };

        let mut route = stored_route("router-strategy", targets());
        route.load_balancer_strategy = "router-strategy-probe/reverse".to_string();
        route.sticky_mode = "disabled".to_string();
        assert_eq!(select_ids(&route), vec!["t-c", "t-b", "t-a"]);

        route.load_balancer_strategy = "router-strategy-probe/byKey".to_string();
        assert_eq!(select_ids(&route), vec!["t-c", "t-a", "t-b"]);

        // The custom strategy orders each priority layer, not across layers.
        let mut layered = stored_route(
            "router-strategy-layered",
            vec![
                stored_target("t-a", "p-a", 100, 0),
                stored_target("t-b", "p-b", 100, 0),
                stored_target("t-c", "p-c", 100, 1),
            ],
        );
        layered.load_balancer_strategy = "router-strategy-probe/reverse".to_string();
        layered.sticky_mode = "disabled".to_string();
        assert_eq!(select_ids(&layered), vec!["t-b", "t-a", "t-c"]);

        // A strategy that throws, returns an invalid order, or is not loaded
        // all fail open to the listed priority order.
        for strategy in [
            "router-strategy-probe/throws",
            "router-strategy-probe/invalid",
            "not-loaded-plugin/reverse",
        ] {
            let mut failing = stored_route("router-strategy", targets());
            failing.load_balancer_strategy = strategy.to_string();
            failing.sticky_mode = "disabled".to_string();
            assert_eq!(
                select_ids(&failing),
                vec!["t-a", "t-b", "t-c"],
                "{strategy} should fail open"
            );
        }
        let states = middleware.states();
        assert!(states[0].failures >= 2, "{:?}", states[0].failures);
    }

    #[test]
    fn weighted_round_robin_keeps_ratio_when_a_sibling_is_cooling() {
        let runtime = ModelRouterRuntime::new();
        let route = PluginModelRouteRecord {
            id: "route-wrr-cooling".to_string(),
            model_id: "smart-model".to_string(),
            developer: String::new(),
            display_name: String::new(),
            model_type: default_model_type(),
            remark: String::new(),
            model_card: PluginModelRouteCard::default(),
            enabled: true,
            load_balancer_strategy: "weighted_round_robin".to_string(),
            sticky_mode: "disabled".to_string(),
            targets: vec![
                ModelRouteTarget {
                    id: "t-heavy".to_string(),
                    plugin_spec: String::new(),
                    provider_id: "heavy".to_string(),
                    target_model: "m".to_string(),
                    priority: 0,
                    weight: 200,
                    enabled: true,
                    when: None,
                },
                ModelRouteTarget {
                    id: "t-light".to_string(),
                    plugin_spec: String::new(),
                    provider_id: "light".to_string(),
                    target_model: "m".to_string(),
                    priority: 0,
                    weight: 100,
                    enabled: true,
                    when: None,
                },
                ModelRouteTarget {
                    id: "t-cooling".to_string(),
                    plugin_spec: String::new(),
                    provider_id: "cooling".to_string(),
                    target_model: "m".to_string(),
                    priority: 0,
                    weight: 100,
                    enabled: true,
                    when: None,
                },
            ],
            sort_order: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let policy = ModelRouterPolicy::default();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for _ in 0..9 {
            let ordered = runtime.select_targets(&route, &policy, None, |target| {
                target.id == "t-cooling"
            });
            assert_eq!(ordered.last().unwrap().id, "t-cooling");
            *counts.entry(ordered[0].id.clone()).or_insert(0) += 1;
        }
        assert_eq!(counts.get("t-heavy").copied(), Some(6));
        assert_eq!(counts.get("t-light").copied(), Some(3));
    }

    #[test]
    fn custom_channel_targets_are_hidden_when_their_model_is_removed() {
        let db = test_db();
        let channel_id = create_test_custom_channel_with_models(
            &db,
            "Model channel",
            vec![custom_model("kept-model", ""), custom_model("removed-model", "")],
        );
        upsert_model_route(
            &db,
            route_input(
                "orphan-model",
                vec![target_with_spec_model(
                    &channel_id,
                    crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                    "removed-model",
                )],
            ),
        )
        .unwrap();
        upsert_model_route(
            &db,
            route_input(
                "mixed-model",
                vec![
                    target_with_spec_model(
                        &channel_id,
                        crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                        "removed-model",
                    ),
                    target_with_spec_model(
                        &channel_id,
                        crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                        "kept-model",
                    ),
                ],
            ),
        )
        .unwrap();
        let mut ids = published_model_ids(&db);
        ids.sort();
        assert_eq!(ids, vec!["mixed-model", "orphan-model"]);

        set_test_custom_channel_models(&db, &channel_id, vec![custom_model("kept-model", "")]);

        assert_eq!(published_model_ids(&db), vec!["mixed-model"]);
        let routes = list_enabled_routable_routes(&db).unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].model_id, "mixed-model");
        // Saved route records keep their original targets; only publication is filtered.
        assert_eq!(
            get_model_route_by_model_id(&db, "orphan-model")
                .unwrap()
                .unwrap()
                .targets
                .len(),
            1
        );
    }

    #[test]
    fn custom_channel_model_match_accepts_api_id_and_empty_model_lists() {
        let db = test_db();
        let channel_id = create_test_custom_channel_with_models(
            &db,
            "Aliased channel",
            vec![custom_model("public-model", "vendor-model")],
        );
        for (route_model, target_model) in [
            ("public-target-model", "public-model"),
            ("alias-target-model", "vendor-model"),
            ("missing-target-model", "other-model"),
        ] {
            upsert_model_route(
                &db,
                route_input(
                    route_model,
                    vec![target_with_spec_model(
                        &channel_id,
                        crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                        target_model,
                    )],
                ),
            )
            .unwrap();
        }
        let mut ids = published_model_ids(&db);
        ids.sort();
        assert_eq!(ids, vec!["alias-target-model", "public-target-model"]);

        // Empty declared models are a pass-through channel: every target is kept.
        set_test_custom_channel_models(&db, &channel_id, Vec::new());
        let mut ids = published_model_ids(&db);
        ids.sort();
        assert_eq!(
            ids,
            vec![
                "alias-target-model",
                "missing-target-model",
                "public-target-model"
            ]
        );
    }

    #[test]
    fn plugin_channel_routes_follow_cached_provider_models() {
        let root = tempfile::tempdir().unwrap();
        let db = test_db();
        let manager = crate::plugins::PluginManager::new(db.clone(), root.path().join("app-data"));
        manager.paths().ensure_dirs().unwrap();

        upsert_model_route(
            &db,
            route_input(
                "plugin-model",
                vec![target_with_spec_model(
                    "demo-provider",
                    "demo-plugin@1.0.0",
                    "vendor-model",
                )],
            ),
        )
        .unwrap();

        // Cold start: the provider has not been probed, so the route stays published.
        assert_eq!(
            list_enabled_routable_routes_with_manager(&db, Some(&manager))
                .unwrap()
                .len(),
            1
        );

        let provider_row = |models: Vec<PluginModelInfo>| PluginProviderRow {
            id: "demo-provider".to_string(),
            spec: "demo-plugin@1.0.0".to_string(),
            name: "Demo provider".to_string(),
            api: "https://demo.example/v1".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            models,
            ..PluginProviderRow::default()
        };
        let model = |id: &str| PluginModelInfo {
            id: id.to_string(),
            ..PluginModelInfo::default()
        };

        // Cached listing no longer declares the target model: hidden.
        manager
            .gateway()
            .seed_provider_rows_for_test(vec![provider_row(vec![model("other-model")])]);
        assert!(list_enabled_routable_routes_with_manager(&db, Some(&manager))
            .unwrap()
            .is_empty());
        assert!(list_enabled_model_infos_with_manager(&db, Some(&manager))
            .unwrap()
            .is_empty());
        assert_eq!(
            get_model_route_by_model_id(&db, "plugin-model")
                .unwrap()
                .unwrap()
                .targets
                .len(),
            1,
            "the stored route record must not be modified"
        );

        // Declaring the target model again restores publication.
        manager
            .gateway()
            .seed_provider_rows_for_test(vec![provider_row(vec![model("vendor-model")])]);
        assert_eq!(
            list_enabled_routable_routes_with_manager(&db, Some(&manager))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            list_enabled_model_infos_with_manager(&db, Some(&manager))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn model_presence_helpers_trim_ids_and_match_api_ids() {
        let plugin_models = vec![PluginModelInfo {
            id: " public-model ".to_string(),
            api_id: " vendor-model ".to_string(),
            ..PluginModelInfo::default()
        }];
        assert!(plugin_models_contain_target(&plugin_models, "public-model"));
        assert!(plugin_models_contain_target(&plugin_models, "vendor-model"));
        assert!(!plugin_models_contain_target(&plugin_models, "missing-model"));
        assert!(plugin_models_contain_target(&[], "anything"));

        let custom_models = vec![custom_model("public-model", "vendor-model")];
        assert!(custom_models_contain_target(&custom_models, " public-model "));
        assert!(custom_models_contain_target(&custom_models, " vendor-model "));
        assert!(!custom_models_contain_target(&custom_models, "missing-model"));
        assert!(custom_models_contain_target(&[], "anything"));

        // An empty api_id never matches an empty target model.
        let blank_api_id = vec![custom_model("public-model", "")];
        assert!(!custom_models_contain_target(&blank_api_id, ""));
    }

    #[test]
    fn enabled_catalog_entries_carry_route_card_thinking_semantics() {
        let db = test_db();

        let mut card_efforts = route_input("router-card-efforts", vec![target("channel-a", "m")]);
        card_efforts.model_card = Some(PluginModelRouteCard {
            reasoning_efforts: vec![
                "HIGH".to_string(),
                "low".to_string(),
                "none".to_string(),
            ],
            ..PluginModelRouteCard::default()
        });
        upsert_model_route(&db, card_efforts).unwrap();

        upsert_model_route(
            &db,
            route_input("gemini-4-neon", vec![target("channel-a", "m")]),
        )
        .unwrap();

        let mut card_thinking_off =
            route_input("router-card-thinking-off", vec![target("channel-a", "m")]);
        card_thinking_off.model_card = Some(PluginModelRouteCard {
            context_limit: Some(128_000),
            ..PluginModelRouteCard::default()
        });
        upsert_model_route(&db, card_thinking_off).unwrap();

        let entries = list_enabled_model_infos_with_reasoning_efforts(&db, None).unwrap();
        assert_eq!(entries.len(), 3);
        let find_entry = |id: &str| {
            entries
                .iter()
                .find(|entry| entry.info.id == id)
                .unwrap_or_else(|| panic!("missing entry {id}: {entries:?}"))
        };

        let card_entry = find_entry("router-card-efforts");
        assert_eq!(card_entry.reasoning_efforts, vec!["low", "high"]);
        assert!(card_entry.supports_thinking);

        let preset_entry = find_entry("gemini-4-neon");
        assert!(preset_entry.reasoning_efforts.is_empty());
        assert!(preset_entry.supports_thinking);

        let off_entry = find_entry("router-card-thinking-off");
        assert!(off_entry.reasoning_efforts.is_empty());
        assert!(!off_entry.supports_thinking);
    }

    #[test]
    fn session_key_source_reports_headers_and_body_paths() {
        for (header, expected_source) in [
            ("x-magpie-session", "x-magpie-session"),
            ("X-Claude-Code-Session-Id", "x-claude-code-session-id"),
            ("x-session-id", "x-session-id"),
            ("session_id", "session_id"),
            ("x-openai-conversation-id", "x-openai-conversation-id"),
            ("conversation-id", "conversation-id"),
        ] {
            let headers = vec![(header.to_string(), format!("value-{expected_source}"))];
            let (key, source) =
                extract_session_key_with_source(&headers, b"{}").expect("header session key");
            assert_eq!(key, format!("value-{expected_source}"));
            assert_eq!(source, expected_source);
            assert_eq!(extract_session_key(&headers, b"{}"), Some(key));
        }

        let (key, source) =
            extract_session_key_with_source(&[], br#"{"prompt_cache_key":"cache-1"}"#)
                .expect("prompt_cache_key");
        assert_eq!((key.as_str(), source), ("cache-1", "prompt_cache_key"));

        let (key, source) =
            extract_session_key_with_source(&[], br#"{"metadata":{"user_id":"user-1"}}"#)
                .expect("metadata.user_id");
        assert_eq!((key.as_str(), source), ("user-1", "metadata.user_id"));

        // Earlier canonical headers win over later ones; body order is
        // prompt_cache_key before metadata.user_id.
        let headers = vec![
            ("x-session-id".to_string(), "later".to_string()),
            ("x-magpie-session".to_string(), "earlier".to_string()),
        ];
        let (key, source) = extract_session_key_with_source(&headers, b"{}").unwrap();
        assert_eq!((key.as_str(), source), ("earlier", "x-magpie-session"));
        let (key, source) = extract_session_key_with_source(
            &[],
            br#"{"prompt_cache_key":"cache-2","metadata":{"user_id":"user-2"}}"#,
        )
        .unwrap();
        assert_eq!((key.as_str(), source), ("cache-2", "prompt_cache_key"));
    }

    #[test]
    fn sticky_meta_tracks_hit_count_last_used_and_source() {
        let runtime = ModelRouterRuntime::new();
        let ttl = Duration::from_secs(600);
        runtime.record_success_with_meta(
            Some("s1"),
            "m1",
            "a",
            ttl,
            StickyRecordMeta {
                provider_id: "channel-a",
                target_model: "vendor-a",
                account_key: Some("account-a"),
                session_source: "x-session-id",
                api_key_id: Some("key-1"),
                api_key_name: Some("Key One"),
                sticky_hit: false,
            },
        );
        let entries = runtime.list_sticky_entries(None);
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.session_key, "s1");
        assert_eq!(entry.model_id, "m1");
        assert_eq!(entry.target_id, "a");
        assert_eq!(entry.provider_id, "channel-a");
        assert_eq!(entry.target_model, "vendor-a");
        assert_eq!(entry.account_key.as_deref(), Some("account-a"));
        assert_eq!(entry.session_source, "x-session-id");
        assert_eq!(entry.api_key_id.as_deref(), Some("key-1"));
        assert_eq!(entry.api_key_name.as_deref(), Some("Key One"));
        assert_eq!(entry.hit_count, 0);
        assert!(entry.last_used_at > 0);
        assert!(entry.remaining_secs > 0 && entry.remaining_secs <= 600);
        assert_eq!(entry.previous_provider_id, None);

        // Same target + sticky_hit increments; an empty source keeps the old
        // value and a later non-empty source updates it.
        runtime.record_success_with_meta(
            Some("s1"),
            "m1",
            "a",
            ttl,
            StickyRecordMeta {
                provider_id: "channel-a",
                target_model: "vendor-a",
                account_key: Some("account-b"),
                session_source: "",
                api_key_id: None,
                api_key_name: None,
                sticky_hit: true,
            },
        );
        let entry = runtime.list_sticky_entries(Some("m1")).remove(0);
        assert_eq!(entry.hit_count, 1);
        assert_eq!(entry.session_source, "x-session-id");
        assert_eq!(entry.account_key.as_deref(), Some("account-b"));

        runtime.record_success_with_meta(
            Some("s1"),
            "m1",
            "a",
            ttl,
            StickyRecordMeta {
                provider_id: "channel-a",
                target_model: "vendor-a",
                account_key: Some("account-b"),
                session_source: "prompt_cache_key",
                api_key_id: None,
                api_key_name: None,
                sticky_hit: true,
            },
        );
        let entry = runtime.list_sticky_entries(Some("m1")).remove(0);
        assert_eq!(entry.hit_count, 2);
        assert_eq!(entry.session_source, "prompt_cache_key");

        // Switching target resets hit_count.
        runtime.record_success_with_meta(
            Some("s1"),
            "m1",
            "b",
            ttl,
            StickyRecordMeta {
                provider_id: "channel-b",
                target_model: "vendor-b",
                account_key: None,
                session_source: "x-session-id",
                api_key_id: Some("key-1"),
                api_key_name: Some("Key One"),
                sticky_hit: false,
            },
        );
        let entry = runtime.list_sticky_entries(Some("m1")).remove(0);
        assert_eq!(entry.target_id, "b");
        assert_eq!(entry.hit_count, 0);
        assert_eq!(entry.account_key, None);
    }

    #[test]
    fn sticky_listing_filters_by_model_sorts_by_last_used_and_purges_expired() {
        let runtime = ModelRouterRuntime::new();
        let ttl = Duration::from_secs(600);
        let record = |session: &str, model: &str| {
            runtime.record_success_with_meta(
                Some(session),
                model,
                "a",
                ttl,
                StickyRecordMeta {
                    provider_id: "channel-a",
                    target_model: "vendor",
                    ..StickyRecordMeta::default()
                },
            );
        };
        record("s-old", "m1");
        std::thread::sleep(Duration::from_millis(10));
        record("s-new", "m1");
        std::thread::sleep(Duration::from_millis(10));
        record("s-other", "m2");
        runtime.record_success(Some("s-expired"), "m1", "a", Duration::ZERO);

        let all = runtime.list_sticky_entries(None);
        assert_eq!(
            all.iter()
                .map(|entry| entry.session_key.as_str())
                .collect::<Vec<_>>(),
            vec!["s-other", "s-new", "s-old"]
        );
        let m1 = runtime.list_sticky_entries(Some("m1"));
        assert_eq!(
            m1.iter()
                .map(|entry| entry.session_key.as_str())
                .collect::<Vec<_>>(),
            vec!["s-new", "s-old"]
        );
        assert!(runtime.list_sticky_entries(Some("missing")).is_empty());
        assert_eq!(runtime.sticky_entry_count(), 3, "expired entry is purged");
    }

    #[test]
    fn rebind_remove_and_clear_sticky_runtime() {
        let runtime = ModelRouterRuntime::new();
        let ttl = Duration::from_secs(600);
        runtime.record_success_with_meta(
            Some("s1"),
            "m1",
            "a",
            ttl,
            StickyRecordMeta {
                provider_id: "channel-a",
                target_model: "vendor-a",
                account_key: Some("acct-a"),
                session_source: "x-session-id",
                api_key_id: Some("key-1"),
                api_key_name: Some("Key One"),
                sticky_hit: false,
            },
        );
        let target_b = ModelRouteTarget {
            id: "b".to_string(),
            plugin_spec: String::new(),
            provider_id: "channel-b".to_string(),
            target_model: "vendor-b".to_string(),
            priority: 0,
            weight: 100,
            enabled: true,
            when: None,
        };
        let snapshot = runtime.rebind_sticky("s1", "m1", &target_b, ttl).unwrap();
        assert_eq!(snapshot.target_id, "b");
        assert_eq!(snapshot.provider_id, "channel-b");
        assert_eq!(snapshot.target_model, "vendor-b");
        assert_eq!(snapshot.account_key, None);
        assert_eq!(snapshot.hit_count, 0);
        assert_eq!(snapshot.session_source, "x-session-id");
        assert_eq!(snapshot.api_key_id.as_deref(), Some("key-1"));
        assert_eq!(snapshot.api_key_name.as_deref(), Some("Key One"));
        assert_eq!(snapshot.previous_provider_id.as_deref(), Some("channel-a"));
        assert!(snapshot.remaining_secs > 0);

        let missing_error = runtime
            .rebind_sticky("missing", "m1", &target_b, ttl)
            .expect_err("missing binding");
        assert!(missing_error.contains("not found"), "{missing_error}");
        runtime.record_success(Some("expired"), "m1", "a", Duration::ZERO);
        let expired_error = runtime
            .rebind_sticky("expired", "m1", &target_b, ttl)
            .expect_err("expired binding");
        assert!(expired_error.contains("not found"), "{expired_error}");

        assert_eq!(runtime.remove_sticky("missing", "m1"), None);
        assert_eq!(
            runtime.remove_sticky("s1", "m1").as_deref(),
            Some("channel-b")
        );
        assert_eq!(runtime.remove_sticky("s1", "m1"), None);

        runtime.record_success_with_meta(
            Some("s2"),
            "m1",
            "a",
            ttl,
            StickyRecordMeta {
                provider_id: "channel-a",
                target_model: "vendor-a",
                ..StickyRecordMeta::default()
            },
        );
        runtime.record_success_with_meta(
            Some("s3"),
            "m2",
            "c",
            ttl,
            StickyRecordMeta {
                provider_id: "channel-c",
                target_model: "vendor-c",
                ..StickyRecordMeta::default()
            },
        );
        runtime.record_success(Some("gone"), "m1", "a", Duration::ZERO);
        assert_eq!(
            runtime.clear_sticky(Some("m1")),
            vec![("channel-a".to_string(), "s2".to_string())]
        );
        assert_eq!(runtime.list_sticky_entries(Some("m2")).len(), 1);
        assert_eq!(
            runtime.clear_sticky(None),
            vec![("channel-c".to_string(), "s3".to_string())]
        );
        assert!(runtime.list_sticky_entries(None).is_empty());
    }

    fn sticky_test_manager() -> (tempfile::TempDir, SqliteDbState, PluginManagerState) {
        let root = tempfile::tempdir().expect("temp dir");
        let db = test_db();
        let manager = crate::plugins::PluginManager::new(db.clone(), root.path().join("app-data"));
        manager.paths().ensure_dirs().expect("plugin dirs");
        (root, db, manager)
    }

    fn custom_channel_target(
        id: &str,
        provider_id: &str,
        target_model: &str,
        priority: i32,
        enabled: bool,
    ) -> ModelRouteTargetInput {
        ModelRouteTargetInput {
            id: Some(id.to_string()),
            plugin_spec: Some(
                crate::plugins::custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC.to_string(),
            ),
            provider_id: provider_id.to_string(),
            target_model: target_model.to_string(),
            priority: Some(priority),
            weight: Some(100),
            enabled: Some(enabled),
            when: None,
        }
    }

    fn record_test_sticky(
        manager: &PluginManagerState,
        session_key: &str,
        model_id: &str,
        target_id: &str,
        provider_id: &str,
        target_model: &str,
        api_key: Option<&crate::plugins::api_keys::types::PluginApiKeyRecord>,
        sticky_hit: bool,
    ) {
        manager.model_router().record_success_with_meta(
            Some(session_key),
            model_id,
            target_id,
            Duration::from_secs(600),
            StickyRecordMeta {
                provider_id,
                target_model,
                account_key: None,
                session_source: "x-session-id",
                api_key_id: api_key.map(|key| key.id.as_str()),
                api_key_name: api_key.map(|key| key.name.as_str()),
                sticky_hit,
            },
        );
    }

    #[test]
    fn sticky_snapshot_reports_session_metadata_and_filters_rebind_candidates() {
        let (_root, db, manager) = sticky_test_manager();
        let channel_a = create_test_custom_channel_with_models(
            &db,
            "Channel A",
            vec![custom_model("upstream", "upstream")],
        );
        let channel_b = create_test_custom_channel_with_models(
            &db,
            "Channel B",
            vec![custom_model("upstream", "upstream")],
        );
        let channel_disabled = create_test_custom_channel_with_models(
            &db,
            "Channel Disabled",
            vec![custom_model("upstream", "upstream")],
        );
        set_test_custom_channel_enabled(&db, &channel_disabled, false);
        let mut input = route_input(
            "sticky-model",
            vec![
                custom_channel_target("target-a", &channel_a, "upstream", 0, true),
                custom_channel_target("target-a2", &channel_a, "upstream", 1, true),
                custom_channel_target("target-b", &channel_b, "upstream", 1, true),
                custom_channel_target("target-disabled", &channel_disabled, "upstream", 2, true),
                custom_channel_target("target-off", &channel_b, "upstream", 3, false),
            ],
        );
        input.display_name = Some("Sticky Model".to_string());
        input.sticky_mode = Some("prefer_previous_channel".to_string());
        let route = upsert_model_route(&db, input).expect("route");

        let (key, _) = crate::plugins::api_keys::store::create_api_key(
            &db,
            crate::plugins::api_keys::types::CreatePluginApiKeyInput {
                name: "Scoped Key".to_string(),
                channel_scope: Some(crate::plugins::api_keys::types::ApiKeyAccessScope::Selected),
                allowed_channel_ids: Some(vec![channel_a.clone()]),
                ..Default::default()
            },
        )
        .expect("api key");

        record_test_sticky(
            &manager,
            "session-1",
            "sticky-model",
            "target-a",
            &channel_a,
            "upstream",
            Some(&key),
            false,
        );
        manager.model_router().record_success_with_meta(
            Some("expired-session"),
            "sticky-model",
            "target-a",
            Duration::ZERO,
            StickyRecordMeta::default(),
        );

        let snapshot = model_router_sticky_snapshot(&manager, None, Some("sticky-model"))
            .expect("sticky snapshot");
        assert_eq!(snapshot.sticky_mode, "prefer_previous_channel");
        assert_eq!(snapshot.sticky_ttl_secs, 1800);
        assert_eq!(snapshot.total_count, 1);
        let view = &snapshot.sessions[0];
        assert_eq!(view.session_key, "session-1");
        assert_eq!(view.session_source, "x-session-id");
        assert_eq!(view.model_id, "sticky-model");
        assert_eq!(view.model_display_name, "Sticky Model");
        assert_eq!(view.route_id.as_deref(), Some(route.id.as_str()));
        assert_eq!(view.effective_sticky_mode, "prefer_previous_channel");
        assert_eq!(view.target_id, "target-a");
        assert_eq!(view.provider_id, channel_a);
        assert_eq!(view.provider_name, "Channel A");
        assert_eq!(view.target_model, "upstream");
        assert_eq!(view.account_key, None);
        assert_eq!(view.account_display_name, None);
        assert_eq!(view.api_key_id.as_deref(), Some(key.id.as_str()));
        assert_eq!(view.api_key_name.as_deref(), Some("Scoped Key"));
        assert_eq!(view.hit_count, 0);
        assert!(view.last_used_at > 0);
        assert!(view.remaining_secs > 0);
        // Only target-a2 is enabled, available and allowed by the scoped key.
        assert_eq!(view.rebind_candidates.len(), 1);
        let candidate = &view.rebind_candidates[0];
        assert_eq!(candidate.target_id, "target-a2");
        assert_eq!(candidate.provider_id, channel_a);
        assert_eq!(candidate.provider_name, "Channel A");
        assert_eq!(candidate.target_model, "upstream");
        assert_eq!(candidate.priority, 1);
        assert_eq!(candidate.weight, 100);
        assert!(!candidate.cooling);
        assert!(!candidate.rate_limit_exhausted);

        // A disabled route cannot be rebound, so it advertises no candidates.
        set_model_route_enabled(&db, &route.id, false).unwrap();
        let disabled_snapshot = model_router_sticky_snapshot(&manager, None, None).unwrap();
        assert!(disabled_snapshot.sessions[0].rebind_candidates.is_empty());
        set_model_route_enabled(&db, &route.id, true).unwrap();

        // A disabled or deleted API key cannot authorize any rebind candidate.
        crate::plugins::api_keys::store::set_api_key_enabled(&db, &key.id, false).unwrap();
        let snapshot = model_router_sticky_snapshot(&manager, None, None).unwrap();
        assert!(snapshot.sessions[0].rebind_candidates.is_empty());
        crate::plugins::api_keys::store::delete_api_key(&db, &key.id).unwrap();
        let snapshot = model_router_sticky_snapshot(&manager, None, None).unwrap();
        assert!(snapshot.sessions[0].rebind_candidates.is_empty());
    }

    #[test]
    fn sticky_snapshot_marks_rate_limit_exhausted_candidates() {
        let (_root, db, manager) = sticky_test_manager();
        let limited_config = crate::plugins::channel_rate_limit::ChannelRateLimitConfig {
            rpm: Some(1),
            ..Default::default()
        };
        let channel_limited = crate::plugins::custom_channels::create_custom_channel(
            &db,
            crate::plugins::custom_channels::CustomChannelCreateInput {
                name: "Limited".to_string(),
                protocol: "openai-chat".to_string(),
                base_url: "https://limited.example.com/v1".to_string(),
                api_key: "sk-limited".to_string(),
                key_strategy: None,
                header_overrides: None,
                body_overrides: None,
                transform_options: None,
                endpoints: None,
                model_protocols: None,
                tags: None,
                models: vec![custom_model("upstream", "upstream")],
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                usage_query: None,
                enabled: Some(true),
                remark: None,
                proxy: None,
                rate_limit: Some(limited_config.clone()),
            },
        )
        .expect("create limited channel")
        .id;
        let channel_free = create_test_custom_channel_with_models(
            &db,
            "Free",
            vec![custom_model("upstream", "upstream")],
        );
        upsert_model_route(
            &db,
            route_input(
                "rate-limited-model",
                vec![
                    custom_channel_target("target-limited", &channel_limited, "upstream", 0, true),
                    custom_channel_target("target-free", &channel_free, "upstream", 1, true),
                ],
            ),
        )
        .unwrap();
        record_test_sticky(
            &manager,
            "rate-session",
            "rate-limited-model",
            "target-free",
            &channel_free,
            "upstream",
            None,
            false,
        );
        crate::plugins::channel_rate_limit::bump_rate_limit_config_generation();
        manager
            .rate_limiter()
            .try_acquire_rate(
                &channel_limited,
                crate::plugins::channel_rate_limit::CHANNEL_SUBJECT_KEY,
                &limited_config,
            )
            .expect("consume the single allowed request");

        let snapshot = model_router_sticky_snapshot(&manager, None, None).unwrap();
        let view = &snapshot.sessions[0];
        assert_eq!(view.rebind_candidates.len(), 1);
        let candidate = &view.rebind_candidates[0];
        assert_eq!(candidate.target_id, "target-limited");
        assert!(candidate.rate_limit_exhausted);
        assert!(!candidate.cooling);
    }

    #[test]
    fn model_router_rebind_sticky_session_validates_target_and_api_key_scope() {
        let (_root, db, manager) = sticky_test_manager();
        let channel_a = create_test_custom_channel_with_models(
            &db,
            "Channel A",
            vec![custom_model("upstream", "upstream")],
        );
        let channel_b = create_test_custom_channel_with_models(
            &db,
            "Channel B",
            vec![custom_model("upstream", "upstream")],
        );
        let route = upsert_model_route(
            &db,
            route_input(
                "sticky-model",
                vec![
                    custom_channel_target("target-a", &channel_a, "upstream", 0, true),
                    custom_channel_target("target-b", &channel_b, "upstream", 1, true),
                ],
            ),
        )
        .unwrap();
        let (key, _) = crate::plugins::api_keys::store::create_api_key(
            &db,
            crate::plugins::api_keys::types::CreatePluginApiKeyInput {
                name: "Scoped Key".to_string(),
                channel_scope: Some(crate::plugins::api_keys::types::ApiKeyAccessScope::Selected),
                allowed_channel_ids: Some(vec![channel_a.clone()]),
                ..Default::default()
            },
        )
        .unwrap();
        record_test_sticky(
            &manager,
            "session-1",
            "sticky-model",
            "target-a",
            &channel_a,
            "upstream",
            Some(&key),
            false,
        );
        let rebind = |session_key: &str, target_id: &str| {
            model_router_rebind_sticky_session(
                &manager,
                None,
                &ModelRouterStickyRebindInput {
                    session_key: session_key.to_string(),
                    model_id: "sticky-model".to_string(),
                    target_id: target_id.to_string(),
                },
            )
        };

        let denied = rebind("session-1", "target-b").expect_err("scoped key denies channel-b");
        assert!(denied.contains("not allowed"), "{denied}");
        let same = rebind("session-1", "target-a").expect_err("same target");
        assert!(same.contains("already bound"), "{same}");
        let missing_target = rebind("session-1", "missing").expect_err("missing target");
        assert!(missing_target.contains("not found"), "{missing_target}");
        let missing_session = rebind("nope", "target-b").expect_err("missing session");
        assert!(missing_session.contains("not found"), "{missing_session}");
        let empty = rebind("  ", "target-b").expect_err("empty session");
        assert!(empty.contains("cannot be empty"), "{empty}");

        // Route disabled.
        set_model_route_enabled(&db, &route.id, false).unwrap();
        let disabled_route = rebind("session-1", "target-a2").expect_err("disabled route");
        assert!(disabled_route.contains("disabled"), "{disabled_route}");
        set_model_route_enabled(&db, &route.id, true).unwrap();

        // Target disabled.
        upsert_model_route(
            &db,
            PluginModelRouteUpsertInput {
                id: Some(route.id.clone()),
                model_id: "sticky-model".to_string(),
                targets: Some(vec![
                    custom_channel_target("target-a", &channel_a, "upstream", 0, true),
                    custom_channel_target("target-b", &channel_b, "upstream", 1, false),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        let disabled_target = rebind("session-1", "target-b").expect_err("disabled target");
        assert!(disabled_target.contains("disabled"), "{disabled_target}");

        // Unavailable channel.
        upsert_model_route(
            &db,
            PluginModelRouteUpsertInput {
                id: Some(route.id.clone()),
                model_id: "sticky-model".to_string(),
                targets: Some(vec![
                    custom_channel_target("target-a", &channel_a, "upstream", 0, true),
                    custom_channel_target("target-b", &channel_b, "upstream", 1, true),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        set_test_custom_channel_enabled(&db, &channel_b, false);
        let unavailable = rebind("session-1", "target-b").expect_err("disabled channel");
        assert!(unavailable.contains("not available"), "{unavailable}");
        set_test_custom_channel_enabled(&db, &channel_b, true);

        // Disabled API key and deleted API key.
        crate::plugins::api_keys::store::set_api_key_enabled(&db, &key.id, false).unwrap();
        let key_disabled = rebind("session-1", "target-b").expect_err("disabled key");
        assert!(key_disabled.contains("disabled"), "{key_disabled}");
        crate::plugins::api_keys::store::set_api_key_enabled(&db, &key.id, true).unwrap();
        crate::plugins::api_keys::store::delete_api_key(&db, &key.id).unwrap();
        let key_missing = rebind("session-1", "target-b").expect_err("deleted key");
        assert!(key_missing.contains("not found"), "{key_missing}");
    }

    #[test]
    fn model_router_rebind_sticky_session_clears_old_channel_credential_sticky() {
        let (_root, db, manager) = sticky_test_manager();
        let channel_a = create_test_custom_channel_with_models(
            &db,
            "Channel A",
            vec![custom_model("upstream", "upstream")],
        );
        let channel_b = create_test_custom_channel_with_models(
            &db,
            "Channel B",
            vec![custom_model("upstream", "upstream")],
        );
        upsert_model_route(
            &db,
            route_input(
                "sticky-model",
                vec![
                    custom_channel_target("target-a", &channel_a, "upstream", 0, true),
                    custom_channel_target("target-b", &channel_b, "upstream", 1, true),
                ],
            ),
        )
        .unwrap();
        record_test_sticky(
            &manager,
            "session-1",
            "sticky-model",
            "target-a",
            &channel_a,
            "upstream",
            None,
            false,
        );
        manager.gateway().accounts.record_success(
            &channel_a,
            super::super::credential_schedule::ChannelScheduleStrategy::Sticky,
            Some("session-1"),
            "account-a",
        );
        crate::plugins::custom_channels::record_custom_channel_key_success(
            &channel_a,
            "sticky",
            Some("session-1"),
            "sk-test-channel",
        );

        let view = model_router_rebind_sticky_session(
            &manager,
            None,
            &ModelRouterStickyRebindInput {
                session_key: "session-1".to_string(),
                model_id: "sticky-model".to_string(),
                target_id: "target-b".to_string(),
            },
        )
        .expect("rebind succeeds");
        assert_eq!(view.target_id, "target-b");
        assert_eq!(view.provider_id, channel_b);
        assert_eq!(view.provider_name, "Channel B");
        assert_eq!(view.account_key, None);
        assert_eq!(view.hit_count, 0);
        assert_eq!(view.session_source, "x-session-id");
        assert_eq!(view.rebind_candidates.len(), 1);
        assert_eq!(view.rebind_candidates[0].target_id, "target-a");
        assert_eq!(view.rebind_candidates[0].provider_name, "Channel A");

        // Both credential-level routers were cleared for the old channel.
        assert!(
            !manager
                .gateway()
                .accounts
                .clear_sticky(&channel_a, "session-1"),
            "plugin account sticky binding must be cleared"
        );
        assert!(
            !crate::plugins::custom_channels::clear_custom_channel_key_sticky(
                &channel_a,
                "session-1"
            ),
            "custom channel key sticky binding must be cleared"
        );
        let entries = manager.model_router().list_sticky_entries(Some("sticky-model"));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].target_id, "target-b");
    }

    #[test]
    fn model_router_delete_and_clear_sticky_sessions_clear_channel_credential_sticky() {
        let (_root, db, manager) = sticky_test_manager();
        let channel_a = create_test_custom_channel_with_models(
            &db,
            "Channel A",
            vec![custom_model("upstream", "upstream")],
        );
        let channel_b = create_test_custom_channel_with_models(
            &db,
            "Channel B",
            vec![custom_model("upstream", "upstream")],
        );
        upsert_model_route(
            &db,
            route_input(
                "model-one",
                vec![custom_channel_target(
                    "target-a",
                    &channel_a,
                    "upstream",
                    0,
                    true,
                )],
            ),
        )
        .unwrap();
        upsert_model_route(
            &db,
            route_input(
                "model-two",
                vec![custom_channel_target(
                    "target-b",
                    &channel_b,
                    "upstream",
                    0,
                    true,
                )],
            ),
        )
        .unwrap();
        record_test_sticky(
            &manager,
            "s1",
            "model-one",
            "target-a",
            &channel_a,
            "upstream",
            None,
            false,
        );
        record_test_sticky(
            &manager,
            "s2",
            "model-two",
            "target-b",
            &channel_b,
            "upstream",
            None,
            false,
        );
        manager.gateway().accounts.record_success(
            &channel_a,
            super::super::credential_schedule::ChannelScheduleStrategy::Sticky,
            Some("s1"),
            "account-a",
        );
        crate::plugins::custom_channels::record_custom_channel_key_success(
            &channel_a,
            "sticky",
            Some("s1"),
            "sk-test-channel",
        );
        manager.gateway().accounts.record_success(
            &channel_b,
            super::super::credential_schedule::ChannelScheduleStrategy::Sticky,
            Some("s2"),
            "account-b",
        );
        crate::plugins::custom_channels::record_custom_channel_key_success(
            &channel_b,
            "sticky",
            Some("s2"),
            "sk-test-channel",
        );

        let delete_input = ModelRouterStickySessionKeyInput {
            session_key: "s1".to_string(),
            model_id: "model-one".to_string(),
        };
        assert!(model_router_delete_sticky_session(&manager, &delete_input).unwrap());
        assert!(!model_router_delete_sticky_session(&manager, &delete_input).unwrap());
        assert!(!manager.gateway().accounts.clear_sticky(&channel_a, "s1"));
        assert!(!crate::plugins::custom_channels::clear_custom_channel_key_sticky(
            &channel_a,
            "s1"
        ));

        assert_eq!(
            model_router_clear_sticky_sessions(&manager, Some("model-two")).unwrap(),
            1
        );
        assert!(manager
            .model_router()
            .list_sticky_entries(None)
            .is_empty());
        assert!(!manager.gateway().accounts.clear_sticky(&channel_b, "s2"));
        assert!(!crate::plugins::custom_channels::clear_custom_channel_key_sticky(
            &channel_b,
            "s2"
        ));

        record_test_sticky(
            &manager,
            "s3",
            "model-one",
            "target-a",
            &channel_a,
            "upstream",
            None,
            false,
        );
        record_test_sticky(
            &manager,
            "s4",
            "model-two",
            "target-b",
            &channel_b,
            "upstream",
            None,
            false,
        );
        assert_eq!(model_router_clear_sticky_sessions(&manager, None).unwrap(), 2);
        assert!(manager
            .model_router()
            .list_sticky_entries(None)
            .is_empty());
    }

    #[test]
    fn root_compat_switch_defaults_off_and_hot_toggles_on_the_runtime() {
        let runtime = ModelRouterRuntime::new();
        assert!(!runtime.root_compat_enabled());
        runtime.set_root_compat_enabled(true);
        assert!(runtime.root_compat_enabled());
        runtime.set_root_compat_enabled(false);
        assert!(!runtime.root_compat_enabled());

        let settings = PluginModelRouterSettings {
            load_balancer_strategy: "adaptive".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
            root_compat_enabled: true,
            endpoint_url: "http://127.0.0.1:37123/plugin/model-router/v1".to_string(),
            gateway_running: true,
        };
        let value = serde_json::to_value(&settings).unwrap();
        assert_eq!(value["rootCompatEnabled"], true);
        let legacy: PluginModelRouterSettings = serde_json::from_value(serde_json::json!({
            "loadBalancerStrategy": "adaptive",
            "stickyMode": "disabled",
            "stickyTtlSecs": 1800,
            "endpointUrl": "http://127.0.0.1:37123/plugin/model-router/v1",
            "gatewayRunning": true
        }))
        .unwrap();
        assert!(!legacy.root_compat_enabled);

        let input: PluginModelRouterSettingsInput = serde_json::from_value(serde_json::json!({
            "loadBalancerStrategy": "adaptive",
            "stickyMode": "disabled",
            "stickyTtlSecs": 1800,
            "rootCompatEnabled": true
        }))
        .unwrap();
        assert_eq!(input.root_compat_enabled, Some(true));
        let input_without: PluginModelRouterSettingsInput =
            serde_json::from_value(serde_json::json!({
                "loadBalancerStrategy": "adaptive",
                "stickyMode": "disabled",
                "stickyTtlSecs": 1800
            }))
            .unwrap();
        assert_eq!(input_without.root_compat_enabled, None);
    }

    #[test]
    fn root_compat_change_records_security_audit_event_only_when_value_changes() {
        let (_root, db, manager) = sticky_test_manager();
        let input = |root_compat_enabled: Option<bool>| PluginModelRouterSettingsInput {
            load_balancer_strategy: "adaptive".to_string(),
            sticky_mode: "disabled".to_string(),
            sticky_ttl_secs: 1800,
            root_compat_enabled,
        };

        apply_model_router_settings(&manager, input(Some(true)))
            .expect("enable root compat");
        assert!(manager.model_router().root_compat_enabled());

        // Re-saving the same value or omitting the field is not a change.
        apply_model_router_settings(&manager, input(Some(true))).expect("same value");
        apply_model_router_settings(&manager, input(None)).expect("omitted value");

        let records = crate::db::security_audit::list_recent_security_audit_events(&db, 10)
            .expect("list security audit events");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].event_type, "gateway.root_compat_updated");
        assert_eq!(records[0].target.as_deref(), Some("model-router"));
        assert_eq!(records[0].outcome, "success");
        assert_eq!(
            records[0].detail_json,
            Some(serde_json::json!({ "rootCompatEnabled": true }))
        );

        // Flipping it back records a second event with the new value.
        apply_model_router_settings(&manager, input(Some(false))).expect("disable root compat");
        assert!(!manager.model_router().root_compat_enabled());
        let records = crate::db::security_audit::list_recent_security_audit_events(&db, 10)
            .expect("list security audit events");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].event_type, "gateway.root_compat_updated");
        assert_eq!(
            records[0].detail_json,
            Some(serde_json::json!({ "rootCompatEnabled": false }))
        );
    }
}
