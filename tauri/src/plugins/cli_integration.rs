//! Wire installed gateway plugin providers into each coding CLI tab.
//!
//! Two families of CLI live here:
//!
//! - **Gateway takeover** CLIs keep providers in SQLite (`cli_provider`). A
//!   plugin provider is written as a normal record whose `meta.pluginProvider`
//!   points at the plugin; `runtime::providers::provider_from_record` then
//!   loads it as a plugin-backed upstream.
//! - **Direct-route** CLIs are configured by files. Their entries point at
//!   `http://127.0.0.1:<port>/plugin/<provider_id>/v1`, so the CLI talks to
//!   the gateway's direct plugin route instead of an upstream.
//!
//! Both modes are idempotent: re-adding the same plugin provider updates the
//! existing entry instead of creating a duplicate card.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use crate::host::{AppHandle, Emitter, State};

use crate::coding::dsh::types::DshCredentialInput;
use crate::coding::pi_model_cost::pi_cost_value_from_preset;
use crate::coding::preset_models::{find_preset_model_for_id_with_npms, PresetModelCost};
use crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{GatewayCliKey, ProxyGatewaySettings};
use crate::coding::proxy_gateway::usage_stats::{self, ResolvedModelPricingPerMillion};
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::coding::workbuddy_family::models_json::{
    build_model_entry, channel_key_of, entry_id, normalize_channel_base_url, ModelEntryInput,
    ModelsDocument,
};
use crate::coding::zcode::types::{
    ZcodeMaxOutputTokensSpec, ZcodeModelInputFormat, ZcodeModelOptionSpecs, ZcodeModelProperties,
    ZcodeModelRow, ZcodeModelRuleKind, ZcodeSettingsConfig,
};
use crate::db::helpers::{db_get, db_list, db_put};
use crate::db::schema::{Cli, DbTable};
use crate::db::SqliteDbState;

use super::agent_rt::store::{self as agent_store, AgentModelRecord};
use super::agent_rt::{self, AgentManifest, AgentSource};
use super::custom_channels;
use super::gateway_bridge::{
    self, npm_to_ai_protocol, PluginAccountStrategy, PluginModelInfo, PluginProviderRef,
    PluginProviderRow,
};
use super::model_router::{self, is_model_router_provider, PluginModelRouteRecord};
use super::PluginManagerState;

/// Placeholder credential written into every generated CLI config. The gateway
/// replaces the auth header before the request reaches the plugin host, so the
/// value is never used upstream; it only has to be non-empty for CLIs that
/// refuse to start without an API key.
pub(crate) const PLUGIN_API_KEY: &str = "ai-toolbox-plugin";

/// The AI SDK package every plugin provider is written as. It decides the
/// default input modalities and how preset variants are normalised.
const OPENCODE_PLUGIN_NPM: &str = "@ai-sdk/openai-compatible";

/// Preset groups searched first for each CLI family, mirroring the preset
/// strip / fetch flow that CLI uses when a user adds a model by hand. Unknown
/// ids still fall back to every bundled group in file order.
const OPENAI_COMPATIBLE_PRESET_NPMS: &[&str] = &["@ai-sdk/openai-compatible"];
const ZCODE_PRESET_NPMS: &[&str] = &["@ai-sdk/openai", "@ai-sdk/openai-compatible"];
const CODEX_PRESET_NPMS: &[&str] = &["@ai-sdk/openai"];
const GROK_PRESET_NPMS: &[&str] = &["@ai-sdk/xai", "@ai-sdk/openai-compatible"];
const AGENT_PRESET_NPMS: &[&str] = &["@ai-sdk/openai"];

/// Kimi's CLI refuses to start a session without a positive context size.
const KIMI_FALLBACK_CONTEXT_SIZE: u64 = 262_144;

/// Pi / OMP / OMO Native / DSH thinking levels understood by the shared preset
/// helpers (`piModelMetadata.ts` / `ompModelMetadata.ts`).
const PI_THINKING_LEVEL_KEYS: &[&str] =
    &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const OMP_THINKING_EFFORT_KEYS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];
const GROK_REASONING_EFFORT_KEYS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh"];
/// Keep in sync with `coding::codex::commands::CODEX_REASONING_LEVEL_DESCRIPTIONS`
/// and `web/features/coding/codex/utils/codexCatalogModels.ts`. `persistent` is
/// a continuous work mode, not a depth tier above `ultra`.
const CODEX_REASONING_LEVELS: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];
const WORKBUDDY_REASONING_EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

/// Every capability a CLI write path may copy onto one model.
///
/// Built once per command from the plugin catalog + model-router cards; the
/// per-CLI writers only project the fields their config schema understands.
#[derive(Clone, Debug, Default)]
struct ResolvedCliModelProfile {
    id: String,
    name: String,
    context_limit: Option<u64>,
    output_limit: Option<u64>,
    input_modalities: Vec<String>,
    output_modalities: Vec<String>,
    reasoning: Option<bool>,
    tool_call: Option<bool>,
    temperature: Option<bool>,
    attachment: Option<bool>,
    /// Image-input capability as a boolean. A route card's `vision` flag is
    /// authoritative here even when its modality list stays empty and falls
    /// back to the preset's list.
    image_capable: Option<bool>,
    cost: Option<PresetModelCost>,
    variants: Option<Map<String, Value>>,
    options: Option<Map<String, Value>>,
    /// Whether the preset catalogue matched. Unmatched models keep each CLI's
    /// own fetch defaults instead of preset-derived values.
    matched_preset: bool,
}

fn modality_list_has_image(modalities: &[String]) -> bool {
    modalities
        .iter()
        .any(|modality| modality.eq_ignore_ascii_case("image"))
}

fn has_image_input(profile: &ResolvedCliModelProfile) -> bool {
    modality_list_has_image(&profile.input_modalities)
}

/// The boolean image capability, falling back to the resolved modality list
/// when no source declared an explicit flag.
fn image_capable(profile: &ResolvedCliModelProfile) -> bool {
    profile
        .image_capable
        .unwrap_or_else(|| has_image_input(profile))
}

/// Convert the pricing table's per-million prices into a CLI cost block.
///
/// The table only holds non-negative decimals, so this filter is a guard
/// against corrupt rows rather than a normal path. `-0.0` becomes `0.0`.
fn preset_cost_from_pricing(pricing: &ResolvedModelPricingPerMillion) -> Option<PresetModelCost> {
    fn normalize(value: f64) -> Option<f64> {
        value
            .is_finite()
            .then_some(value)
            .filter(|price| *price >= 0.0)
            .map(|price| if price == 0.0 { 0.0 } else { price })
    }
    let cost = PresetModelCost {
        input: normalize(pricing.input),
        output: normalize(pricing.output),
        cache_read: normalize(pricing.cache_read),
        cache_write: normalize(pricing.cache_write),
    };
    (cost.input.is_some()
        || cost.output.is_some()
        || cost.cache_read.is_some()
        || cost.cache_write.is_some())
    .then_some(cost)
}

/// Resolve every model once so all CLI writers share the same precedence:
/// explicit model-router card > preset catalogue > the CLI's own defaults.
///
/// Token prices are the exception: they always come from the gateway
/// `model_pricing` table when `db` is available, with the preset cost only
/// filling fields the table cannot price. Preset matching never rewrites
/// `profile.id`; the upstream id keeps the provider's casing.
fn resolve_cli_model_profiles(
    db: Option<&SqliteDbState>,
    models: &[PluginModelInfo],
    route_records: Option<&[PluginModelRouteRecord]>,
    preferred_npms: &[&str],
) -> Vec<ResolvedCliModelProfile> {
    // Resolve every model's table price in one database snapshot; the loop
    // below then only reads the map instead of acquiring the lock per model.
    let pricing_by_model = match db {
        Some(db) => {
            let model_ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
            usage_stats::find_model_pricing_for_models(db, &model_ids).unwrap_or_default()
        }
        None => std::collections::HashMap::new(),
    };
    models
        .iter()
        .map(|model| {
            let preset = find_preset_model_for_id_with_npms(&model.id, preferred_npms);
            let route = route_records.and_then(|routes| {
                routes
                    .iter()
                    .find(|route| route.model_id.trim() == model.id.as_str())
            });

            let route_name = route
                .map(|route| route.display_name.trim())
                .filter(|name| !name.is_empty());
            let preset_name = preset
                .as_ref()
                .map(|preset| preset.name.trim())
                .filter(|name| !name.is_empty());
            let model_name = Some(model.name.trim()).filter(|name| !name.is_empty());
            let name = route_name
                .or(preset_name)
                .or(model_name)
                .map(str::to_string)
                .unwrap_or_else(|| model.id.clone());

            let mut profile = ResolvedCliModelProfile {
                id: model.id.clone(),
                name,
                context_limit: preset.as_ref().and_then(|preset| preset.context_limit),
                output_limit: preset.as_ref().and_then(|preset| preset.output_limit),
                input_modalities: preset
                    .as_ref()
                    .and_then(|preset| preset.input_modalities.clone())
                    .unwrap_or_default(),
                output_modalities: preset
                    .as_ref()
                    .and_then(|preset| preset.output_modalities.clone())
                    .unwrap_or_default(),
                reasoning: preset.as_ref().and_then(|preset| preset.reasoning),
                tool_call: preset.as_ref().and_then(|preset| preset.tool_call),
                temperature: preset.as_ref().and_then(|preset| preset.temperature),
                attachment: preset.as_ref().and_then(|preset| preset.attachment),
                image_capable: preset.as_ref().and_then(|preset| {
                    preset
                        .input_modalities
                        .as_ref()
                        .map(|modalities| modality_list_has_image(modalities))
                }),
                cost: preset.as_ref().and_then(|preset| preset.cost.clone()),
                variants: preset.as_ref().and_then(|preset| preset.variants.clone()),
                options: preset.as_ref().and_then(|preset| preset.options.clone()),
                matched_preset: preset.is_some(),
            };

            if let Some(route) = route {
                let card = &route.model_card;
                if !card.is_unconfigured() {
                    profile.context_limit = card.context_limit.or(profile.context_limit);
                    profile.output_limit = card.max_output_tokens.or(profile.output_limit);
                    if !card.input_modalities.is_empty() {
                        profile.input_modalities = card.input_modalities.clone();
                    } else if !card.vision {
                        profile
                            .input_modalities
                            .retain(|modality| !modality.eq_ignore_ascii_case("image"));
                    }
                    if card.vision
                        && !profile
                            .input_modalities
                            .iter()
                            .any(|modality| modality.eq_ignore_ascii_case("image"))
                    {
                        profile.input_modalities.push("image".to_string());
                    }
                    if !card.output_modalities.is_empty() {
                        profile.output_modalities = card.output_modalities.clone();
                    }
                    // Declaring thinking levels implies the model supports
                    // reasoning even when the boolean was left at its default.
                    profile.reasoning =
                        Some(card.reasoning || !card.reasoning_efforts.is_empty());
                    profile.tool_call = Some(card.tool_call);
                    profile.temperature = Some(card.temperature);
                    profile.image_capable = Some(
                        card.vision
                            || card
                                .input_modalities
                                .iter()
                                .any(|modality| modality.eq_ignore_ascii_case("image")),
                    );
                    // A selected effort list replaces the preset variants with
                    // exactly those levels. Preset variants for a matching
                    // level keep their richer options; new levels get the
                    // generic `reasoningEffort` shape every CLI writer reads.
                    if !card.reasoning_efforts.is_empty() {
                        let mut variants = Map::new();
                        for effort in &card.reasoning_efforts {
                            let preset_variant =
                                profile.variants.as_ref().and_then(|variants| {
                                    variants
                                        .iter()
                                        .find(|(key, _)| key.eq_ignore_ascii_case(effort))
                                        .map(|(_, variant)| variant.clone())
                                });
                            variants.insert(
                                effort.clone(),
                                preset_variant
                                    .unwrap_or_else(|| json!({ "reasoningEffort": effort })),
                            );
                        }
                        profile.variants = Some(variants);
                    }
                }
            }
            // The gateway pricing table is the single source of truth for
            // token prices. Use the batch lookup above (route-backed or a
            // plain plugin/custom channel) and let the preset cost fill the
            // fields the table cannot price. A failed lookup keeps the preset.
            if let Some(pricing) = pricing_by_model.get(model.id.trim()) {
                if let Some(db_cost) = preset_cost_from_pricing(pricing) {
                    let preset_cost = profile.cost.take().unwrap_or_default();
                    profile.cost = Some(PresetModelCost {
                        input: db_cost.input.or(preset_cost.input),
                        output: db_cost.output.or(preset_cost.output),
                        cache_read: db_cost.cache_read.or(preset_cost.cache_read),
                        cache_write: db_cost.cache_write.or(preset_cost.cache_write),
                    });
                }
            }
            profile
        })
        .collect()
}

fn takeover_preset_npms(cli_key: &str) -> &'static [&'static str] {
    match cli_key {
        "codex" => CODEX_PRESET_NPMS,
        "grok" => GROK_PRESET_NPMS,
        _ => OPENAI_COMPATIBLE_PRESET_NPMS,
    }
}

fn file_cli_preset_npms(cli: FileCli) -> &'static [&'static str] {
    match cli {
        FileCli::Zcode => ZCODE_PRESET_NPMS,
        _ => OPENAI_COMPATIBLE_PRESET_NPMS,
    }
}

/// One coding CLI tab as far as plugin integration is concerned.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PluginCliTarget {
    /// Frontend `MODULES` sub-tab key.
    pub cli_key: String,
    pub label: String,
    /// `gateway_takeover` | `direct_plugin_route` | `agent_cli`.
    pub mode: String,
    pub supported: bool,
    pub reason: Option<String>,
    /// Brand key of a plugin agent's manifest icon; `None` for built-in tabs.
    #[serde(default)]
    pub icon: Option<String>,
}

/// Every coding sub-tab in sidebar order.
const CLI_TARGETS: &[(&str, &str, &str)] = &[
    ("claudecode", "Claude Code", "gateway_takeover"),
    ("claudedesktop", "Claude Desktop", "gateway_takeover"),
    ("codex", "Codex", "gateway_takeover"),
    ("grok", "Grok CLI", "gateway_takeover"),
    ("kimi", "Kimi CLI", "gateway_takeover"),
    ("geminicli", "Gemini CLI", "gateway_takeover"),
    ("zcode", "ZCode", "direct_plugin_route"),
    ("workbuddy", "WorkBuddy", "direct_plugin_route"),
    ("codebuddy", "CodeBuddy", "direct_plugin_route"),
    ("opencode", "OpenCode", "direct_plugin_route"),
    ("openclaw", "OpenClaw", "direct_plugin_route"),
    ("pi", "Pi", "direct_plugin_route"),
    ("oh_my_pi", "Oh My Pi", "direct_plugin_route"),
    ("omo_native", "OMO Native", "direct_plugin_route"),
    ("hermes", "Hermes", "direct_plugin_route"),
    ("dsh", "DSH", "direct_plugin_route"),
];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddPluginProviderToCliInput {
    pub cli_key: String,
    pub plugin_spec: String,
    pub provider_id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub account_strategy: PluginAccountStrategy,
    #[serde(default)]
    pub account_key: Option<String>,
    /// Empty means "every model the plugin provider exposes".
    #[serde(default)]
    pub model_ids: Vec<String>,
    /// Generated plugin API key to write into the CLI provider record for
    /// every CLI type (direct-route, gateway-takeover and dynamic agent CLIs).
    /// `None` keeps the historical `PLUGIN_API_KEY` placeholder.
    #[serde(default)]
    pub api_key_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddPluginProviderToCliResult {
    pub cli_key: String,
    pub provider_id: String,
    pub provider_name: String,
    pub mode: String,
    pub endpoint_url: String,
    pub model_count: usize,
    pub gateway_running: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPluginModelsResult {
    pub cli_key: String,
    pub cli_provider_id: String,
    pub model_count: usize,
    /// Model ids the refreshed list added.
    pub added: usize,
    /// Model ids that exist in both the old and refreshed lists.
    pub updated: usize,
}

/// Direct-route CLIs, keyed by the tab key the frontend sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileCli {
    OpenCode,
    OpenClaw,
    Pi,
    OhMyPi,
    OmoNative,
    Hermes,
    Dsh,
    Zcode,
    Workbuddy,
    Codebuddy,
}

pub fn cli_targets() -> Vec<PluginCliTarget> {
    CLI_TARGETS
        .iter()
        .map(|(cli_key, label, mode)| PluginCliTarget {
            cli_key: (*cli_key).to_string(),
            label: (*label).to_string(),
            mode: (*mode).to_string(),
            supported: true,
            reason: None,
            icon: None,
        })
        .collect()
}

/// Static coding tabs plus every enabled plugin CLI agent, in sidebar order.
///
/// Built-in agents also have to be installed: uninstalling one removes its tab
/// while marketplace agent packages only follow their enable switch.
fn cli_targets_for_manager(manager: &PluginManagerState) -> Vec<PluginCliTarget> {
    let mut targets = cli_targets();
    let Ok(discovery) = agent_rt::discovery_for_manager(manager) else {
        return targets;
    };
    let enabled = agent_store::load_agent_enabled_map(manager.db()).unwrap_or_default();
    for agent in discovery.agents {
        if agent.source == AgentSource::Builtin
            && !agent_store::is_builtin_agent_installed(manager.db(), &agent.id).unwrap_or(false)
        {
            continue;
        }
        if !enabled.get(&agent.id).copied().unwrap_or(true) {
            continue;
        }
        // Usage-only collectors participate in Gateway collection and session
        // browsing, but they have no interactive CLI config tab.
        if !agent.shows_cli_tab() {
            continue;
        }
        targets.push(PluginCliTarget {
            cli_key: agent.cli_key(),
            label: agent.name.clone(),
            mode: "agent_cli".to_string(),
            supported: true,
            reason: None,
            icon: Some(agent.icon.clone()),
        });
    }
    targets
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_cli_targets(
    manager: State<'_, PluginManagerState>,
) -> Vec<PluginCliTarget> {
    cli_targets_for_manager(manager.inner())
}

const AGENT_CLI_PREFIX: &str = "agent:";

fn agent_id_from_cli_key(cli_key: &str) -> Option<String> {
    let id = cli_key.trim().strip_prefix(AGENT_CLI_PREFIX)?.trim();
    (!id.is_empty()).then(|| id.to_string())
}

fn require_enabled_agent(
    manager: &PluginManagerState,
    agent_id: &str,
) -> Result<AgentManifest, String> {
    let discovery = agent_rt::discovery_for_manager(manager)?;
    let agent = discovery
        .agents
        .into_iter()
        .find(|agent| agent.id == agent_id)
        .ok_or_else(|| format!("Unknown agent CLI '{agent_id}'"))?;
    if agent.source == AgentSource::Builtin
        && !agent_store::is_builtin_agent_installed(manager.db(), &agent.id)?
    {
        return Err(format!("Agent CLI '{}' is not installed", agent.name));
    }
    if !agent_store::is_agent_enabled(manager.db(), &agent.id)? {
        return Err(format!("Agent CLI '{}' is disabled", agent.name));
    }
    if !agent.shows_cli_tab() {
        return Err(format!(
            "Agent '{}' is a usage-only plugin without a CLI config target",
            agent.id
        ));
    }
    Ok(agent)
}

fn agent_models_from_plugin(
    db: Option<&SqliteDbState>,
    models: &[PluginModelInfo],
    routes: Option<&[PluginModelRouteRecord]>,
) -> Vec<AgentModelRecord> {
    resolve_cli_model_profiles(db, models, routes, AGENT_PRESET_NPMS)
        .into_iter()
        .map(|profile| {
            let supports_images = image_capable(&profile);
            let reasoning_efforts = agent_store::normalize_reasoning_efforts(
                profile
                    .variants
                    .as_ref()
                    .into_iter()
                    .flat_map(|variants| variants.keys().map(String::as_str)),
            );
            let supports_thinking =
                profile.reasoning.unwrap_or(false) || !reasoning_efforts.is_empty();
            AgentModelRecord {
                id: profile.id,
                name: profile.name,
                max_context_tokens: profile.context_limit,
                max_output_tokens: profile.output_limit,
                supports_images,
                supports_thinking,
                reasoning_efforts,
                default_effort: None,
                extra: None,
            }
        })
        .collect()
}

fn normalize_cli_key(cli_key: &str) -> Result<String, String> {
    let normalized = cli_key.trim().to_ascii_lowercase();
    if CLI_TARGETS
        .iter()
        .any(|(key, _, _)| *key == normalized.as_str())
    {
        Ok(normalized)
    } else {
        Err(format!("Unknown coding CLI '{cli_key}'"))
    }
}

fn takeover_cli(cli_key: &str) -> Option<Cli> {
    match cli_key {
        "claudecode" => Some(Cli::Claude),
        "claudedesktop" => Some(Cli::ClaudeDesktop),
        "codex" => Some(Cli::Codex),
        "grok" => Some(Cli::Grok),
        "kimi" => Some(Cli::Kimi),
        "geminicli" => Some(Cli::Gemini),
        _ => None,
    }
}

fn file_cli(cli_key: &str) -> Option<FileCli> {
    match cli_key {
        "opencode" => Some(FileCli::OpenCode),
        "openclaw" => Some(FileCli::OpenClaw),
        "pi" => Some(FileCli::Pi),
        "oh_my_pi" => Some(FileCli::OhMyPi),
        "omo_native" => Some(FileCli::OmoNative),
        "hermes" => Some(FileCli::Hermes),
        "dsh" => Some(FileCli::Dsh),
        "zcode" => Some(FileCli::Zcode),
        "workbuddy" => Some(FileCli::Workbuddy),
        "codebuddy" => Some(FileCli::Codebuddy),
        _ => None,
    }
}

/// Keep each direct-route module's own change/sync event contract; the generic
/// `config-changed` is emitted once by the command itself.
fn emit_file_cli_sync_events<R: crate::host::Runtime>(app: &AppHandle<R>, cli: FileCli) {
    if cli == FileCli::OpenClaw {
        let _ = app.emit("openclaw-config-changed", "window");
    }
    #[cfg(target_os = "windows")]
    {
        let event = match cli {
            FileCli::OpenCode => Some("wsl-sync-request-opencode"),
            FileCli::OpenClaw => Some("wsl-sync-request-openclaw"),
            FileCli::Pi => Some("wsl-sync-request-pi"),
            FileCli::OhMyPi => Some("wsl-sync-request-omp"),
            FileCli::Hermes => Some("wsl-sync-request-hermes"),
            FileCli::Dsh => Some("wsl-sync-request-dsh"),
            FileCli::Zcode => Some("wsl-sync-request-zcode"),
            FileCli::OmoNative | FileCli::Workbuddy | FileCli::Codebuddy => None,
        };
        if let Some(event) = event {
            let _ = app.emit(event, ());
        }
    }
}

/// `{id: {...}}` — OpenCode keys models by id.
fn opencode_model_map(profiles: &[ResolvedCliModelProfile]) -> Value {
    let mut map = Map::new();
    for profile in profiles {
        map.insert(profile.id.clone(), opencode_model_entry(profile));
    }
    Value::Object(map)
}

fn opencode_model_entry(profile: &ResolvedCliModelProfile) -> Value {
    let mut entry = Map::new();
    entry.insert("name".to_string(), json!(profile.name));
    // OpenCode only accepts a complete pair; half a limit fails validation.
    if let (Some(context), Some(output)) = (profile.context_limit, profile.output_limit) {
        if context > 0 && output > 0 {
            entry.insert(
                "limit".to_string(),
                json!({ "context": context, "output": output }),
            );
        }
    }
    if let Some(modalities) =
        modalities_value(&profile.input_modalities, &profile.output_modalities)
    {
        entry.insert("modalities".to_string(), modalities);
    } else if !profile.matched_preset {
        // Fetched-model default for an unknown model on an OpenAI-compatible
        // provider (OpenCode only writes plugin providers with that npm).
        entry.insert(
            "modalities".to_string(),
            json!({ "input": ["text"], "output": ["text"] }),
        );
    }
    if let Some(reasoning) = profile.reasoning {
        entry.insert("reasoning".to_string(), json!(reasoning));
    } else if !profile.matched_preset {
        entry.insert("reasoning".to_string(), json!(true));
    }
    if let Some(attachment) = profile.attachment {
        entry.insert("attachment".to_string(), json!(attachment));
    }
    if let Some(tool_call) = profile.tool_call {
        entry.insert("tool_call".to_string(), json!(tool_call));
    } else if !profile.matched_preset {
        entry.insert("tool_call".to_string(), json!(true));
    }
    if let Some(temperature) = profile.temperature {
        entry.insert("temperature".to_string(), json!(temperature));
    }
    if let Some(options) = &profile.options {
        entry.insert("options".to_string(), Value::Object(options.clone()));
    }
    if let Some(variants) = &profile.variants {
        let normalized = normalize_variants_for_provider_npm(variants, OPENCODE_PLUGIN_NPM);
        if !normalized.is_empty() {
            entry.insert("variants".to_string(), Value::Object(normalized));
        }
    }
    Value::Object(entry)
}

fn modalities_value(input: &[String], output: &[String]) -> Option<Value> {
    if input.is_empty() && output.is_empty() {
        return None;
    }
    let mut modalities = Map::new();
    if !input.is_empty() {
        modalities.insert("input".to_string(), json!(input));
    }
    if !output.is_empty() {
        modalities.insert("output".to_string(), json!(output));
    }
    Some(Value::Object(modalities))
}

/// `[{id, name, contextWindow, maxTokens, reasoning, input}]` — OpenClaw.
fn openclaw_model_entries(profiles: &[ResolvedCliModelProfile]) -> Vec<Value> {
    profiles
        .iter()
        .map(|profile| {
            let mut entry = Map::new();
            entry.insert("id".to_string(), json!(profile.id));
            entry.insert("name".to_string(), json!(profile.name));
            if let Some(context_window) = positive(profile.context_limit) {
                entry.insert("contextWindow".to_string(), json!(context_window));
            }
            if let Some(max_tokens) = positive(profile.output_limit) {
                entry.insert("maxTokens".to_string(), json!(max_tokens));
            }
            entry.insert(
                "reasoning".to_string(),
                json!(profile.reasoning.unwrap_or(!profile.matched_preset)),
            );
            if !profile.input_modalities.is_empty() {
                entry.insert("input".to_string(), json!(profile.input_modalities));
            } else if !profile.matched_preset {
                entry.insert("input".to_string(), json!(["text"]));
            }
            if let Some(cost) = profile.cost.as_ref().and_then(pi_cost_value_from_preset) {
                entry.insert("cost".to_string(), cost);
            }
            Value::Object(entry)
        })
        .collect()
}

/// Shared `id` / `name` / limits / cost block of Pi, OMP and OMO Native models.
fn pi_like_model_entry(profile: &ResolvedCliModelProfile) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert("id".to_string(), json!(profile.id));
    entry.insert("name".to_string(), json!(profile.name));
    if let Some(reasoning) = profile.reasoning {
        entry.insert("reasoning".to_string(), json!(reasoning));
    }
    let input = profile
        .input_modalities
        .iter()
        .filter(|modality| matches!(modality.as_str(), "text" | "image"))
        .cloned()
        .collect::<Vec<_>>();
    if !input.is_empty() {
        entry.insert("input".to_string(), json!(input));
    }
    if let Some(context_window) = positive(profile.context_limit) {
        entry.insert("contextWindow".to_string(), json!(context_window));
    }
    if let Some(max_tokens) = positive(profile.output_limit) {
        entry.insert("maxTokens".to_string(), json!(max_tokens));
    }
    if let Some(cost) = profile.cost.as_ref().and_then(pi_cost_value_from_preset) {
        entry.insert("cost".to_string(), cost);
    }
    entry
}

/// `[{id, name, reasoning, input, contextWindow, maxTokens, cost, thinkingLevelMap}]` — Pi / OMO Native.
fn pi_model_entries(profiles: &[ResolvedCliModelProfile]) -> Vec<Value> {
    profiles
        .iter()
        .map(|profile| {
            let mut entry = pi_like_model_entry(profile);
            let thinking_level_map = pi_thinking_level_map(profile.variants.as_ref());
            if !thinking_level_map.is_empty() {
                entry.insert(
                    "thinkingLevelMap".to_string(),
                    Value::Object(thinking_level_map),
                );
            }
            Value::Object(entry)
        })
        .collect()
}

/// `[{id, name, reasoning, input, contextWindow, maxTokens, cost, thinking}]` — OMP.
fn omp_model_entries(profiles: &[ResolvedCliModelProfile]) -> Vec<Value> {
    profiles
        .iter()
        .map(|profile| {
            let mut entry = pi_like_model_entry(profile);
            if let Some(thinking) = omp_thinking_from_variants(profile.variants.as_ref()) {
                entry.insert("thinking".to_string(), thinking);
            }
            Value::Object(entry)
        })
        .collect()
}

/// `[{id, name, contextWindow, maxTokens, reasoningEfforts}]` — DSH.
///
/// Strictly limited to `DSH_KNOWN_MODEL_FIELDS`; `reasoningEfforts` drops the
/// `null` entries the shared preset helper uses for "unsupported level".
fn dsh_model_entries(profiles: &[ResolvedCliModelProfile]) -> Vec<Value> {
    profiles
        .iter()
        .map(|profile| {
            let mut entry = Map::new();
            entry.insert("id".to_string(), json!(profile.id));
            entry.insert("name".to_string(), json!(profile.name));
            if let Some(context_window) = positive(profile.context_limit) {
                entry.insert("contextWindow".to_string(), json!(context_window));
            }
            if let Some(max_tokens) = positive(profile.output_limit) {
                entry.insert("maxTokens".to_string(), json!(max_tokens));
            }
            let reasoning_efforts = pi_thinking_level_map(profile.variants.as_ref());
            if !reasoning_efforts.is_empty() {
                entry.insert(
                    "reasoningEfforts".to_string(),
                    Value::Object(reasoning_efforts),
                );
            }
            Value::Object(entry)
        })
        .collect()
}

fn positive(value: Option<u64>) -> Option<u64> {
    value.filter(|value| *value > 0)
}

/// Port of `buildPiThinkingLevelMapFromPreset` minus the `null` entries: they
/// mean "unsupported level" in Pi but DSLs such as DSH treat them as harmful.
fn pi_thinking_level_map(variants: Option<&Map<String, Value>>) -> Map<String, Value> {
    let mut result = Map::new();
    let Some(variants) = variants else {
        return result;
    };
    for (variant_name, variant) in variants {
        let Some(level_key) = normalize_pi_thinking_level_key(variant_name) else {
            continue;
        };
        let level_value = pi_variant_level_value(variant);
        if let Some(level_value) = level_value.filter(|value| !value.trim().is_empty()) {
            result.insert(level_key.to_string(), json!(level_value));
        }
    }
    result
}

fn normalize_pi_thinking_level_key(key: &str) -> Option<&'static str> {
    let normalized = if key == "none" { "off" } else { key };
    PI_THINKING_LEVEL_KEYS
        .iter()
        .find(|level| **level == normalized)
        .copied()
}

/// The level one preset variant maps to, or `None` when it carries no usable
/// value (including `disabled: true`).
fn pi_variant_level_value(variant: &Value) -> Option<String> {
    if variant.get("disabled").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if let Some(value) = variant.get("reasoningEffort").and_then(Value::as_str) {
        return Some(value.to_string());
    }
    if let Some(value) = variant.get("effort").and_then(Value::as_str) {
        return Some(value.to_string());
    }
    if let Some(value) = variant
        .pointer("/thinkingConfig/thinkingLevel")
        .and_then(Value::as_str)
    {
        return Some(value.to_string());
    }
    variant
        .get("thinkingLevel")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Port of `buildOmpThinkingFromPreset`: canonical efforts plus the `high`
/// variant as the default level. OMP rejects a `thinking` block without `mode`,
/// and the plugin provider is always written as `openai-completions`.
fn omp_thinking_from_variants(variants: Option<&Map<String, Value>>) -> Option<Value> {
    let variants = variants?;
    let mut efforts = Vec::new();
    let mut default_level = None;
    for (variant_name, variant) in variants {
        if normalize_pi_thinking_level_key(variant_name).is_none() {
            continue;
        }
        let Some(level_value) = pi_variant_level_value(variant) else {
            continue;
        };
        if level_value == "none" || level_value == "off" {
            continue;
        }
        if OMP_THINKING_EFFORT_KEYS.contains(&level_value.as_str())
            && !efforts.contains(&level_value)
        {
            if variant_name == "high"
                && variant.get("disabled").and_then(Value::as_bool) != Some(true)
            {
                default_level = Some(level_value.clone());
            }
            efforts.push(level_value);
        }
    }
    if efforts.is_empty() {
        return None;
    }
    efforts.sort_by_key(|effort| {
        OMP_THINKING_EFFORT_KEYS
            .iter()
            .position(|key| key == effort)
            .unwrap_or(usize::MAX)
    });
    let mut thinking = Map::new();
    thinking.insert("mode".to_string(), json!("effort"));
    thinking.insert("efforts".to_string(), json!(efforts));
    if let Some(default_level) = default_level {
        thinking.insert("defaultLevel".to_string(), json!(default_level));
    }
    Some(Value::Object(thinking))
}

/// Port of `normalizeVariantsForProviderNpm`: an OpenAI-compatible upstream
/// cannot consume `thinkingConfig`, so derivable variants become
/// `reasoningEffort`; underivable ones stay untouched rather than inventing an
/// invalid effort.
fn normalize_variants_for_provider_npm(
    variants: &Map<String, Value>,
    provider_npm: &str,
) -> Map<String, Value> {
    if provider_npm != OPENCODE_PLUGIN_NPM {
        return variants.clone();
    }
    let mut changed = false;
    let mut converted = Map::new();
    for (variant_name, options) in variants {
        if let Some(options_object) = options.as_object() {
            if let Some(thinking) = options_object
                .get("thinkingConfig")
                .and_then(Value::as_object)
            {
                if let Some(level) = variant_reasoning_effort(variant_name, thinking) {
                    let mut next = options_object.clone();
                    next.remove("thinkingConfig");
                    next.insert("reasoningEffort".to_string(), json!(level));
                    converted.insert(variant_name.clone(), Value::Object(next));
                    changed = true;
                    continue;
                }
            }
        }
        converted.insert(variant_name.clone(), options.clone());
    }
    if changed {
        converted
    } else {
        variants.clone()
    }
}

fn canonical_reasoning_effort(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "disabled" => Some("none"),
        "minimal" | "min" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

fn reasoning_effort_from_thinking_budget(budget: i64) -> Option<&'static str> {
    match budget {
        0 => Some("none"),
        budget if budget < 0 => None,
        budget if budget <= 1024 => Some("minimal"),
        budget if budget <= 4096 => Some("low"),
        budget if budget <= 10240 => Some("medium"),
        budget if budget <= 32768 => Some("high"),
        _ => Some("xhigh"),
    }
}

fn variant_reasoning_effort(
    variant_name: &str,
    thinking: &Map<String, Value>,
) -> Option<&'static str> {
    if let Some(level) = thinking.get("thinkingLevel").and_then(Value::as_str) {
        if let Some(effort) = canonical_reasoning_effort(level) {
            return Some(effort);
        }
    }
    if let Some(effort) = canonical_reasoning_effort(variant_name) {
        return Some(effort);
    }
    thinking
        .get("thinkingBudget")
        .and_then(Value::as_i64)
        .and_then(reasoning_effort_from_thinking_budget)
}

/// `{id: {name, context_length?, max_tokens?, reasoning?}}` — Hermes keys
/// models by id; per-model thinking lives in top-level `agent.reasoning_overrides`.
fn hermes_model_map(profiles: &[ResolvedCliModelProfile]) -> Value {
    let mut map = Map::new();
    for profile in profiles {
        let mut entry = Map::new();
        entry.insert("name".to_string(), json!(profile.name));
        if let Some(context_length) = positive(profile.context_limit) {
            entry.insert("context_length".to_string(), json!(context_length));
        }
        if let Some(max_tokens) = positive(profile.output_limit) {
            entry.insert("max_tokens".to_string(), json!(max_tokens));
        }
        if profile.reasoning == Some(true) {
            entry.insert("reasoning".to_string(), json!(true));
        }
        map.insert(profile.id.clone(), Value::Object(entry));
    }
    Value::Object(map)
}

/// One Codex catalog row, aligned with `fillCodexCatalogModelFromPreset`.
fn codex_catalog_entry(profile: &ResolvedCliModelProfile) -> Value {
    let mut entry = Map::new();
    entry.insert("model".to_string(), json!(profile.id));
    entry.insert("displayName".to_string(), json!(profile.name));
    if let Some(context_window) = positive(profile.context_limit) {
        entry.insert("contextWindow".to_string(), json!(context_window));
    }
    let input = normalize_codex_modalities(&profile.input_modalities);
    let output = normalize_codex_modalities(&profile.output_modalities);
    if !input.is_empty() || !output.is_empty() {
        let mut modalities = Map::new();
        if !input.is_empty() {
            modalities.insert("input".to_string(), json!(input));
        }
        if !output.is_empty() {
            modalities.insert("output".to_string(), json!(output));
        }
        entry.insert("modalities".to_string(), Value::Object(modalities));
    }
    // `supportsImage` / `attachment` drive the gateway's predictive text-only
    // replacement, so they are filled whenever the capability is known. The
    // card's `vision` boolean wins over preset modalities for `supportsImage`;
    // `attachment` itself is preset-only data.
    let supports_image = profile
        .image_capable
        .or(profile.attachment)
        .or_else(|| (!profile.input_modalities.is_empty()).then(|| has_image_input(profile)));
    if let Some(supports_image) = supports_image {
        entry.insert("supportsImage".to_string(), json!(supports_image));
    }
    if let Some(attachment) = profile.attachment {
        entry.insert("attachment".to_string(), json!(attachment));
    }
    if let Some(levels) = codex_reasoning_levels(profile) {
        entry.insert("reasoningLevels".to_string(), json!(levels));
        // `persistent` is a continuous work mode, not a depth tier, so it can
        // only be the implicit default when it is the sole declared level.
        let default_level = if levels.iter().any(|level| level == "high") {
            "high".to_string()
        } else {
            levels
                .iter()
                .rev()
                .find(|level| level.as_str() != "persistent")
                .unwrap_or_else(|| levels.last().expect("levels is non-empty"))
                .clone()
        };
        entry.insert("defaultReasoningLevel".to_string(), json!(default_level));
    }
    Value::Object(entry)
}

fn normalize_codex_modalities(modalities: &[String]) -> Vec<String> {
    modalities
        .iter()
        .filter(|modality| matches!(modality.as_str(), "text" | "image" | "audio"))
        .cloned()
        .collect()
}

/// Port of `fillCodexCatalogModelFromPreset`'s reasoning branch.
fn codex_reasoning_levels(profile: &ResolvedCliModelProfile) -> Option<Vec<String>> {
    if profile.reasoning == Some(false) {
        return None;
    }
    let empty = Map::new();
    let variants = profile.variants.as_ref().unwrap_or(&empty);
    let declared = variants
        .iter()
        .filter(|(_, variant)| variant.get("disabled").and_then(Value::as_bool) != Some(true))
        .map(|(variant_name, variant)| {
            variant
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .or_else(|| variant.get("effort").and_then(Value::as_str))
                .or_else(|| {
                    variant
                        .pointer("/thinkingConfig/thinkingLevel")
                        .and_then(Value::as_str)
                })
                .unwrap_or(variant_name)
                .trim()
                .to_ascii_lowercase()
        })
        .collect::<Vec<_>>();
    let levels = CODEX_REASONING_LEVELS
        .iter()
        .filter(|level| declared.iter().any(|effort| effort == *level))
        .map(|level| (*level).to_string())
        .collect::<Vec<_>>();
    if !levels.is_empty() {
        return Some(levels);
    }
    // Older presets only declare `reasoning: true`; keep the manual form's
    // defaults, but only when variants say nothing at all.
    (profile.reasoning == Some(true) && variants.is_empty())
        .then(|| vec!["low".to_string(), "high".to_string(), "max".to_string()])
}

/// One Grok catalog row, aligned with `buildFetchedGrokCatalogModel`.
/// `maxCompletionTokens` is deliberately absent: the bundled xAI presets make
/// the output limit equal to the context window, which would cap responses.
fn grok_catalog_entry(profile: &ResolvedCliModelProfile, base_url: Option<&str>) -> Value {
    let mut entry = Map::new();
    entry.insert("key".to_string(), json!(profile.id));
    entry.insert("model".to_string(), json!(profile.id));
    entry.insert("displayName".to_string(), json!(profile.name));
    if let Some(base_url) = base_url {
        entry.insert("baseUrl".to_string(), json!(base_url));
    }
    if let Some(context_window) = positive(profile.context_limit) {
        entry.insert("contextWindow".to_string(), json!(context_window));
    }
    if let Some(modalities) =
        modalities_value(&profile.input_modalities, &profile.output_modalities)
    {
        entry.insert("modalities".to_string(), modalities);
    }
    if let Some(attachment) = profile.attachment {
        entry.insert("attachment".to_string(), json!(attachment));
    }
    let supports_image = profile
        .image_capable
        .or(profile.attachment)
        .or_else(|| (!profile.input_modalities.is_empty()).then(|| has_image_input(profile)));
    if let Some(supports_image) = supports_image {
        entry.insert("supportsImage".to_string(), json!(supports_image));
    }
    if profile.reasoning != Some(false) {
        let efforts = grok_reasoning_efforts(profile.variants.as_ref());
        if !efforts.is_empty() {
            entry.insert("supportsReasoningEffort".to_string(), json!(true));
            let default_effort = if efforts.iter().any(|effort| effort == "high") {
                "high".to_string()
            } else {
                efforts[0].clone()
            };
            entry.insert("reasoningEfforts".to_string(), json!(efforts));
            entry.insert("reasoningEffort".to_string(), json!(default_effort));
        }
    }
    Value::Object(entry)
}

fn grok_reasoning_efforts(variants: Option<&Map<String, Value>>) -> Vec<String> {
    let Some(variants) = variants else {
        return Vec::new();
    };
    let mut collected = Vec::new();
    let mut push_token = |raw: Option<&str>| {
        let Some(raw) = raw else { return };
        let normalized = raw.trim().to_ascii_lowercase();
        let normalized = if normalized == "max" {
            "xhigh"
        } else {
            &normalized
        };
        if GROK_REASONING_EFFORT_KEYS.contains(&normalized)
            && !collected.iter().any(|effort| effort == normalized)
        {
            collected.push(normalized.to_string());
        }
    };
    for (variant_name, variant) in variants {
        if variant.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        push_token(Some(variant_name));
        push_token(variant.get("reasoningEffort").and_then(Value::as_str));
        push_token(variant.get("effort").and_then(Value::as_str));
        push_token(variant.get("thinkingLevel").and_then(Value::as_str));
        push_token(
            variant
                .pointer("/thinkingConfig/thinkingLevel")
                .and_then(Value::as_str),
        );
    }
    let mut ordered = GROK_REASONING_EFFORT_KEYS
        .iter()
        .filter(|level| collected.iter().any(|effort| effort == *level))
        .map(|level| (*level).to_string())
        .collect::<Vec<_>>();
    for effort in collected {
        if !ordered.contains(&effort) {
            ordered.push(effort);
        }
    }
    ordered
}

/// One Kimi catalog row. `maxContextSize` is mandatory for the CLI; the models
/// API never reports one, so an unknown model falls back to the CLI default.
fn kimi_catalog_entry(profile: &ResolvedCliModelProfile) -> Value {
    let mut entry = Map::new();
    entry.insert("key".to_string(), json!(profile.id));
    entry.insert("model".to_string(), json!(profile.id));
    entry.insert("provider".to_string(), json!("plugin"));
    entry.insert("displayName".to_string(), json!(profile.name));
    entry.insert(
        "maxContextSize".to_string(),
        json!(positive(profile.context_limit).unwrap_or(KIMI_FALLBACK_CONTEXT_SIZE)),
    );
    if let Some(max_output_size) = positive(profile.output_limit) {
        entry.insert("maxOutputSize".to_string(), json!(max_output_size));
    }
    let mut capabilities: Vec<String> = Vec::new();
    let mut push_capability = |capability: &str| {
        if !capabilities.iter().any(|item| item == capability) {
            capabilities.push(capability.to_string());
        }
    };
    for modality in &profile.input_modalities {
        match modality.to_ascii_lowercase().as_str() {
            "image" => {
                if image_capable(profile) {
                    push_capability("image_in");
                }
            }
            "video" => push_capability("video_in"),
            "audio" => push_capability("audio_in"),
            _ => {}
        }
    }
    if profile.tool_call == Some(true) {
        push_capability("tool_use");
    }
    if profile.reasoning == Some(true) {
        push_capability("thinking");
    }
    if !capabilities.is_empty() {
        entry.insert("capabilities".to_string(), json!(capabilities));
    }
    Value::Object(entry)
}

/// ZCode model rows, aligned with `buildZcodeModelRowFromPreset` (smart rules).
/// `supportsToolCall` is a system property ZCode's own dialog owns, so it is
/// deliberately never written here.
fn zcode_model_rows(profiles: &[ResolvedCliModelProfile]) -> Vec<ZcodeModelRow> {
    profiles
        .iter()
        .enumerate()
        .map(|(index, profile)| ZcodeModelRow {
            model_id: profile.id.clone(),
            display_name: (profile.name != profile.id).then(|| profile.name.clone()),
            rule_kind: ZcodeModelRuleKind::Smart,
            enabled: Some(true),
            properties: zcode_model_properties(profile),
            option_specs: zcode_model_option_specs(profile),
            is_default: index == 0,
        })
        .collect()
}

fn zcode_model_properties(profile: &ResolvedCliModelProfile) -> Option<ZcodeModelProperties> {
    let context_window = positive(profile.context_limit);
    let input_format = zcode_input_format(&profile.input_modalities);
    (context_window.is_some() || input_format.is_some()).then(|| ZcodeModelProperties {
        context_window,
        input_format,
        ..ZcodeModelProperties::default()
    })
}

fn zcode_input_format(modalities: &[String]) -> Option<ZcodeModelInputFormat> {
    let mut input_format = ZcodeModelInputFormat::default();
    for modality in modalities {
        match modality.to_ascii_lowercase().as_str() {
            "text" => input_format.supports_text = Some(true),
            "image" => input_format.supports_image = Some(true),
            "video" => input_format.supports_video = Some(true),
            "audio" => input_format.supports_audio = Some(true),
            "pdf" => input_format.supports_pdf = Some(true),
            _ => {}
        }
    }
    let has_any = input_format.supports_text.is_some()
        || input_format.supports_image.is_some()
        || input_format.supports_video.is_some()
        || input_format.supports_audio.is_some()
        || input_format.supports_pdf.is_some();
    has_any.then_some(input_format)
}

fn zcode_model_option_specs(profile: &ResolvedCliModelProfile) -> Option<ZcodeModelOptionSpecs> {
    positive(profile.output_limit).map(|max| ZcodeModelOptionSpecs {
        max_output_tokens: Some(ZcodeMaxOutputTokensSpec {
            max: Some(max),
            map: None,
        }),
        reasoning_level: None,
    })
}

/// Stable, filesystem/config-safe credential ref for DSH.
fn dsh_credential_ref(provider_id: &str) -> String {
    let mut out = String::from("AI_TOOLBOX_PLUGIN_");
    for character in provider_id.chars() {
        if character.is_ascii_alphanumeric() {
            out.push(character.to_ascii_uppercase());
        } else {
            out.push('_');
        }
    }
    out
}

/// The origin a local CLI should call. The gateway only binds loopback, but a
/// persisted wildcard host is still mapped to loopback so the written config
/// never points at an address a CLI cannot reach.
fn local_gateway_origin(settings: &ProxyGatewaySettings) -> String {
    let host = match settings.listen_host.trim() {
        "" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
        other => other,
    };
    crate::coding::proxy_gateway::listen::format_listen_base_url(host, settings.listen_port)
}

/// The real origin to write into a CLI config: the running gateway's actual
/// address when it is up (it may have auto-selected a different port), else
/// the configured one.
pub(crate) fn gateway_origin(
    settings: &ProxyGatewaySettings,
    gateway_state: Option<&ProxyGatewayState>,
) -> (String, bool) {
    if let Some(state) = gateway_state {
        if let Ok(manager) = state.manager.lock() {
            let status = manager.status();
            if status.running {
                if let Some(base_url) = status.base_url.filter(|url| !url.trim().is_empty()) {
                    return (base_url, true);
                }
            }
        }
    }
    (local_gateway_origin(settings), false)
}

/// `http://host:port/plugin/<provider_id>` — the root of the direct route.
pub(crate) fn plugin_root_url(origin: &str, provider_id: &str) -> String {
    format!(
        "{}/plugin/{}",
        origin.trim_end_matches('/'),
        provider_id.trim()
    )
}

/// `http://host:port/plugin/<provider_id>/v1` — the OpenAI-compatible base the
/// direct-route CLIs append `/chat/completions` to.
fn plugin_direct_base_url(origin: &str, provider_id: &str) -> String {
    format!("{}/v1", plugin_root_url(origin, provider_id))
}

/// The protocol the plugin provider actually speaks, from its npm package.
fn plugin_protocol(row: &PluginProviderRow) -> AiProtocol {
    npm_to_ai_protocol(&row.npm)
        .or_else(|| {
            row.models
                .iter()
                .find_map(|model| npm_to_ai_protocol(&model.npm))
        })
        .unwrap_or(AiProtocol::OpenAiChat)
}

fn filter_models(models: &[PluginModelInfo], model_ids: &[String]) -> Vec<PluginModelInfo> {
    if model_ids.is_empty() {
        return models.to_vec();
    }
    models
        .iter()
        .filter(|model| model_ids.iter().any(|id| id == &model.id))
        .cloned()
        .collect()
}

/// The plugin account a CLI provider was configured with, read back from the
/// stored `meta.pluginProvider` reference.
fn stored_plugin_account_ref(
    db: &SqliteDbState,
    cli: Cli,
    provider_id: &str,
) -> Option<PluginProviderRef> {
    let row = db
        .with_conn(|conn| db_get(conn, DbTable::CliProvider(cli), provider_id))
        .ok()??;
    let plugin = row.get("meta")?.get("pluginProvider")?;
    serde_json::from_value(plugin.clone()).ok()
}

/// The account whose model list a single-account channel should use. The
/// pinned key wins; otherwise the router would start on the first enabled
/// account.
fn single_account_key(
    manager: &PluginManagerState,
    provider_id: &str,
    pinned: Option<String>,
) -> Option<String> {
    pinned
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
        .or_else(|| {
            gateway_bridge::enabled_accounts(manager, provider_id)
                .ok()
                .and_then(|accounts| accounts.into_iter().next())
        })
}

/// Build the stored `settings_config` for a gateway-takeover CLI.
///
/// The gateway ignores these endpoints for plugin-backed records, but a user
/// can still apply the record directly, so every endpoint points at the
/// plugin's own direct route instead of a fake upstream.
fn takeover_settings(
    cli_key: &str,
    plugin_origin: &str,
    endpoint: &str,
    profiles: &[ResolvedCliModelProfile],
    protocol: AiProtocol,
    api_key: &str,
) -> Result<Value, String> {
    let first_model = profiles.first().map(|profile| profile.id.clone());
    match cli_key {
        "claudecode" | "claudedesktop" => {
            let mut env = Map::new();
            env.insert("ANTHROPIC_AUTH_TOKEN".to_string(), json!(api_key));
            env.insert("ANTHROPIC_BASE_URL".to_string(), json!(plugin_origin));
            if let Some(first) = &first_model {
                env.insert("ANTHROPIC_MODEL".to_string(), json!(first));
            }
            Ok(json!({ "env": env }))
        }
        "codex" => {
            let wire_api = match protocol {
                AiProtocol::OpenAiResponses => "responses",
                _ => "chat",
            };
            let model_line = first_model
                .as_deref()
                .map(|model| format!("model = \"{model}\"\n"))
                .unwrap_or_default();
            let config = format!(
                "{model_line}model_provider = \"custom\"\n\n[model_providers.custom]\nname = \"AI Toolbox Plugin\"\nbase_url = \"{endpoint}\"\nwire_api = \"{wire_api}\"\n"
            );
            let catalog = profiles.iter().map(codex_catalog_entry).collect::<Vec<_>>();
            Ok(json!({
                "config": config,
                "auth": { "OPENAI_API_KEY": api_key },
                "modelCatalog": { "models": catalog }
            }))
        }
        "grok" => {
            let catalog = profiles
                .iter()
                .map(|profile| grok_catalog_entry(profile, Some(endpoint)))
                .collect::<Vec<_>>();
            let mut value = json!({
                "auth": { "API_KEY": api_key },
                "modelCatalog": { "models": catalog },
                "baseUrl": endpoint,
            });
            if let Some(first) = &first_model {
                value["defaultModelKey"] = json!(first);
            }
            Ok(value)
        }
        "kimi" => {
            let catalog = profiles.iter().map(kimi_catalog_entry).collect::<Vec<_>>();
            let mut value = json!({
                "auth": { "API_KEY": api_key },
                "modelCatalog": { "models": catalog },
                "providerConfigs": {
                    "plugin": { "type": "openai_legacy", "base_url": endpoint }
                },
                "config": "",
            });
            if let Some(first) = &first_model {
                value["defaultModelKey"] = json!(first);
            }
            Ok(value)
        }
        "geminicli" => {
            let gemini_base = format!("{}/v1beta", plugin_origin);
            let mut env = Map::new();
            env.insert("GEMINI_API_KEY".to_string(), json!(api_key));
            env.insert("GOOGLE_GEMINI_BASE_URL".to_string(), json!(gemini_base));
            if let Some(first) = &first_model {
                env.insert("GEMINI_MODEL".to_string(), json!(first));
            }
            Ok(json!({
                "env": env,
                "config": {
                    "security": { "auth": { "selectedType": "gemini-api-key" } }
                }
            }))
        }
        other => Err(format!("'{other}' is not a gateway-takeover CLI")),
    }
}

fn takeover_record(
    display_name: &str,
    plugin_provider: &PluginProviderRef,
    protocol: AiProtocol,
    settings: Value,
) -> Value {
    json!({
        "name": display_name,
        "category": "custom",
        "settings_config": serde_json::to_string(&settings)
            .unwrap_or_else(|_| "{}".to_string()),
        "meta": {
            "apiFormat": protocol.as_str(),
            "providerType": "custom",
            "pluginProvider": plugin_provider,
        },
        "is_applied": false,
        "is_disabled": false,
    })
}

fn plugin_ref_from_row(
    row: &PluginProviderRow,
    requested_spec: &str,
    account_strategy: PluginAccountStrategy,
    account_key: Option<String>,
) -> PluginProviderRef {
    let spec = requested_spec.trim();
    PluginProviderRef {
        plugin_spec: if spec.is_empty() {
            row.spec.clone()
        } else {
            spec.to_string()
        },
        provider_id: row.id.clone(),
        account_key: account_key.filter(|key| !key.trim().is_empty()),
        account_strategy,
    }
}

fn existing_plugin_record_id(
    conn: &rusqlite::Connection,
    table: DbTable,
    preferred_id: &str,
    plugin_provider_id: &str,
) -> Result<Option<Value>, String> {
    if let Some(found) = db_get(conn, table, preferred_id)? {
        return Ok(Some(found));
    }
    Ok(db_list(conn, table, None)?.into_iter().find(|row| {
        row.get("meta")
            .and_then(|meta| {
                meta.get("pluginProvider")
                    .or_else(|| meta.get("plugin_provider"))
            })
            .and_then(|plugin| {
                plugin
                    .get("providerId")
                    .or_else(|| plugin.get("provider_id"))
            })
            .and_then(Value::as_str)
            == Some(plugin_provider_id)
    }))
}

/// Insert or update one plugin-owned provider row, keeping the user's sort
/// position and applied/disabled state for an existing card.
fn upsert_plugin_provider_record(
    db: &SqliteDbState,
    cli: Cli,
    preferred_id: &str,
    plugin_provider_id: &str,
    mut data: Value,
) -> Result<(), String> {
    db.with_conn(|conn| {
        let table = DbTable::CliProvider(cli);
        let existing = existing_plugin_record_id(conn, table, preferred_id, plugin_provider_id)?;
        let record_id = match &existing {
            Some(row) => row
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(preferred_id)
                .to_string(),
            None => preferred_id.to_string(),
        };
        let data_object = data
            .as_object_mut()
            .ok_or_else(|| "Provider record must be a JSON object".to_string())?;
        match existing {
            Some(row) => {
                for key in [
                    "sort_index",
                    "is_applied",
                    "is_disabled",
                    "notes",
                    "website_url",
                    "icon",
                    "icon_color",
                ] {
                    if let Some(value) = row.get(key) {
                        data_object.insert(key.to_string(), value.clone());
                    }
                }
            }
            None => {
                let next_sort_index = db_list(conn, table, None)?
                    .iter()
                    .filter_map(|row| row.get("sort_index").and_then(Value::as_i64))
                    .max()
                    .map(|index| index + 1)
                    .unwrap_or(0);
                data_object.insert("sort_index".to_string(), json!(next_sort_index));
            }
        }
        db_put(conn, table, &record_id, &data)
    })
}

async fn upsert_plugin_file_provider<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    db: &SqliteDbState,
    cli: FileCli,
    provider_id: &str,
    display_name: &str,
    endpoint: &str,
    profiles: &[ResolvedCliModelProfile],
    api_key: &str,
) -> Result<(), String> {
    let provider_key = format!("plugin-{provider_id}");
    match cli {
        FileCli::OpenCode => {
            let config_path =
                crate::coding::open_code::commands::get_opencode_config_path_from_db(db)?;
            let provider = json!({
                "name": display_name,
                "npm": OPENCODE_PLUGIN_NPM,
                "options": { "baseURL": endpoint, "apiKey": api_key },
                "models": opencode_model_map(profiles),
            });
            crate::coding::open_code::commands::upsert_opencode_plugin_provider(
                db,
                Path::new(&config_path),
                &provider_key,
                provider,
            )
            .await
        }
        FileCli::OpenClaw => {
            let config_path =
                crate::coding::open_claw::commands::get_openclaw_config_path_from_db(db)?;
            let backup_dir = crate::app_paths::resolved_data_dir()
                .join("backups")
                .join("openclaw");
            let provider = json!({
                "api": "openai-completions",
                "baseUrl": endpoint,
                "apiKey": api_key,
                "models": openclaw_model_entries(profiles),
            });
            crate::coding::open_claw::commands::upsert_openclaw_provider_at(
                Path::new(&config_path),
                &backup_dir,
                usize::MAX,
                &provider_key,
                provider,
            )
        }
        FileCli::Pi => {
            let models_path = crate::coding::pi::commands::get_pi_models_path_async(db).await?;
            crate::coding::pi::commands::upsert_pi_models_provider_at(
                &models_path,
                &provider_key,
                json!({
                    "api": "openai-completions",
                    "baseUrl": endpoint,
                    "apiKey": api_key,
                    "models": pi_model_entries(profiles),
                }),
            )
        }
        FileCli::OhMyPi => {
            let models_path =
                crate::coding::oh_my_pi::commands::get_omp_models_path_async(db).await?;
            crate::coding::oh_my_pi::commands::upsert_omp_models_provider_at(
                &models_path,
                &provider_key,
                json!({
                    "api": "openai-completions",
                    "baseUrl": endpoint,
                    "apiKey": api_key,
                    "models": omp_model_entries(profiles),
                }),
            )
        }
        FileCli::OmoNative => {
            let agent_dir =
                crate::coding::omo_native::providers::omo_native_agent_dir_from_db(db).await?;
            crate::coding::omo_native::providers::upsert_omo_native_provider_at(
                &agent_dir,
                &provider_key,
                json!({
                    "name": display_name,
                    "api": "openai-completions",
                    "baseUrl": endpoint,
                    "models": pi_model_entries(profiles),
                }),
                Some(api_key),
            )
        }
        FileCli::Hermes => {
            let config_path =
                crate::coding::hermes::commands::get_hermes_config_path_async(db).await?;
            crate::coding::hermes::commands::upsert_hermes_models_provider_at(
                app,
                &config_path,
                &provider_key,
                json!({
                    "display_name": display_name,
                    "api_mode": "openai",
                    "base_url": endpoint,
                    "api_key": api_key,
                    "models": hermes_model_map(profiles),
                }),
            )
        }
        FileCli::Dsh => {
            let credential_ref = dsh_credential_ref(provider_id);
            crate::coding::dsh::commands::upsert_dsh_models_provider_at(
                db,
                &provider_key,
                json!({
                    "api": "openai-completions",
                    "baseURL": endpoint,
                    "apiKeyEnv": credential_ref,
                    "displayName": display_name,
                    "models": dsh_model_entries(profiles),
                }),
                Some(DshCredentialInput {
                    ref_name: credential_ref,
                    value: api_key.to_string(),
                }),
            )
            .await
        }
        FileCli::Zcode => {
            upsert_zcode_provider(db, provider_id, display_name, endpoint, profiles, api_key).await
        }
        FileCli::Workbuddy => {
            upsert_workbuddy_family_models(
                db,
                GatewayCliKey::Workbuddy,
                endpoint,
                profiles,
                api_key,
            )
            .await
        }
        FileCli::Codebuddy => {
            upsert_workbuddy_family_models(
                db,
                GatewayCliKey::Codebuddy,
                endpoint,
                profiles,
                api_key,
            )
            .await
        }
    }
}

fn zcode_settings(
    provider_id: &str,
    display_name: &str,
    endpoint: &str,
    profiles: &[ResolvedCliModelProfile],
    api_key: &str,
) -> Value {
    json!({
        "providerId": format!("custom:plugin-{provider_id}"),
        "providerName": display_name,
        "config": {
            "access": { "type": "api-key", "apiKey": api_key },
            "api": { "type": "openai-chat-completions", "baseUrl": endpoint },
        },
        "models": zcode_model_rows(profiles),
        "defaultModelId": profiles.first().map(|profile| profile.id.clone()),
    })
}

async fn upsert_zcode_provider(
    db: &SqliteDbState,
    provider_id: &str,
    display_name: &str,
    endpoint: &str,
    profiles: &[ResolvedCliModelProfile],
    api_key: &str,
) -> Result<(), String> {
    let path = crate::coding::zcode::commands::zcode_provider_config_path(db)?;
    let mut settings: ZcodeSettingsConfig = serde_json::from_value(zcode_settings(
        provider_id,
        display_name,
        endpoint,
        profiles,
        api_key,
    ))
    .map_err(|error| format!("Invalid ZCode plugin provider config: {error}"))?;
    crate::coding::zcode::commands::project_zcode_provider_at(&path, &mut settings).await?;

    let record = json!({
        "name": display_name,
        "category": "custom",
        "settings_config": serde_json::to_string(&settings)
            .map_err(|error| format!("Failed to serialize ZCode provider settings: {error}"))?,
        "meta": {
            "providerType": "custom",
            "pluginProvider": {
                "providerId": provider_id,
                "pluginSpec": "",
                "accountStrategy": "auto_rotate",
            },
        },
        "is_applied": false,
        "is_disabled": false,
    });
    upsert_plugin_provider_record(
        db,
        Cli::Zcode,
        &format!("plugin-{provider_id}"),
        provider_id,
        record,
    )
}

async fn workbuddy_family_root(db: &SqliteDbState, cli_key: GatewayCliKey) -> std::path::PathBuf {
    match cli_key {
        GatewayCliKey::Codebuddy => {
            crate::coding::codebuddy::commands::config_root_from_db(db)
                .await
                .0
        }
        _ => {
            crate::coding::workbuddy::commands::config_root_from_db(db)
                .await
                .0
        }
    }
}

async fn upsert_workbuddy_family_models(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    endpoint: &str,
    profiles: &[ResolvedCliModelProfile],
    api_key: &str,
) -> Result<(), String> {
    crate::coding::workbuddy_family::ensure_models_file_direct(cli_key)?;
    let root = workbuddy_family_root(db, cli_key).await;
    let mut document = ModelsDocument::load(&root)?;
    // Drop models the plugin no longer exposes from this exact channel, so a
    // refresh mirrors the catalog instead of accumulating stale entries.
    let channel_base_url = normalize_channel_base_url(endpoint);
    for entry in document.models_for_channel(&channel_base_url, api_key) {
        if let Some(model_id) = entry_id(&entry) {
            if !profiles.iter().any(|profile| profile.id == model_id) {
                document.remove_model(&model_id);
            }
        }
    }
    apply_workbuddy_models(&mut document, endpoint, profiles, api_key);
    document.save(&root)
}

/// Insert every selected plugin model into one WorkBuddy-family
/// `models.json`, merging onto existing entries so product-owned keys survive.
fn apply_workbuddy_models(
    document: &mut ModelsDocument,
    endpoint: &str,
    profiles: &[ResolvedCliModelProfile],
    api_key: &str,
) {
    for profile in profiles {
        let supports_reasoning = profile.reasoning.unwrap_or(false);
        let supported_efforts = profile
            .variants
            .as_ref()
            .map(|variants| {
                WORKBUDDY_REASONING_EFFORTS
                    .iter()
                    .filter(|effort| variants.contains_key(**effort))
                    .map(|effort| (*effort).to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let entry = build_model_entry(&ModelEntryInput {
            id: &profile.id,
            name: Some(&profile.name),
            vendor: Some("AI Toolbox Plugin"),
            base_url: endpoint,
            api_key: Some(api_key),
            max_input_tokens: positive(profile.context_limit),
            max_output_tokens: positive(profile.output_limit),
            // The preset's `temperature` is a boolean capability flag, while
            // `models.json` stores a numeric default; never copy it across.
            temperature: None,
            supports_tool_call: profile.tool_call.unwrap_or(true),
            supports_images: image_capable(profile),
            supports_reasoning,
            only_reasoning: false,
            use_custom_protocol: false,
            can_disable_thinking: true,
            default_effort: None,
            supported_efforts: (!supported_efforts.is_empty())
                .then_some(supported_efforts.as_slice()),
        });
        document.upsert_model_renaming(entry, None);
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_add_provider_to_cli<R: crate::host::Runtime>(
    app: AppHandle<R>,
    db: State<'_, SqliteDbState>,
    manager: State<'_, PluginManagerState>,
    gateway: State<'_, ProxyGatewayState>,
    input: AddPluginProviderToCliInput,
) -> Result<AddPluginProviderToCliResult, String> {
    let agent = match agent_id_from_cli_key(&input.cli_key) {
        Some(agent_id) => Some(require_enabled_agent(manager.inner(), &agent_id)?),
        None => None,
    };
    let cli_key = match &agent {
        Some(agent) => agent.cli_key(),
        None => normalize_cli_key(&input.cli_key)?,
    };
    // Every CLI type writes the real key whenever the user selected one; the
    // placeholder only satisfies CLIs that require a non-empty value.
    let direct_api_key = match input
        .api_key_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) => Some(super::api_keys::store::get_enabled_api_key(&db, id)?.key),
        None => None,
    };
    let resolved_api_key = direct_api_key.as_deref().unwrap_or(PLUGIN_API_KEY);
    // The built-in model router is not hosted by a Bun plugin, so it never
    // appears in the host's provider listing; its virtual row is derived from
    // the enabled routes instead.
    let is_model_router = is_model_router_provider(&input.provider_id, Some(&input.plugin_spec));
    // Custom channels are stored in SQLite too; they never need the Bun host,
    // so skip the plugin listing entirely.
    let is_custom =
        custom_channels::is_custom_provider(&input.provider_id, Some(&input.plugin_spec));
    let rows = if is_model_router || is_custom {
        Vec::new()
    } else {
        gateway_bridge::list_plugin_provider_rows(manager.inner(), false).await?
    };
    let virtual_row;
    let row = if is_model_router {
        virtual_row = model_router::provider_row_from_enabled_routes_with_manager(
            &db,
            Some(manager.inner()),
        )?;
        &virtual_row
    } else if is_custom {
        virtual_row = custom_channels::provider_row_for_cli(&db, &input.provider_id)?;
        &virtual_row
    } else {
        gateway_bridge::find_plugin_provider_row(
            &rows,
            Some(&input.plugin_spec),
            &input.provider_id,
        )?
    };
    let account_key = match input.account_strategy {
        PluginAccountStrategy::Single if !is_model_router && !is_custom => {
            single_account_key(manager.inner(), &row.id, input.account_key.clone())
        }
        _ => None,
    };
    let models =
        gateway_bridge::models_for_cli(row, input.account_strategy, account_key.as_deref());
    let models = filter_models(&models, &input.model_ids);
    if !input.model_ids.is_empty() && models.is_empty() {
        return Err(format!(
            "None of the selected models are offered by plugin provider '{}'",
            row.id
        ));
    }

    let display_name = input
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let name = row.name.trim();
            if name.is_empty() {
                row.id.clone()
            } else {
                name.to_string()
            }
        });
    let plugin_provider = plugin_ref_from_row(
        row,
        &input.plugin_spec,
        input.account_strategy,
        input.account_key,
    );

    let settings = load_settings_from_sqlite_state(&db)?;
    let (origin, gateway_running) = gateway_origin(&settings, Some(&gateway));
    let plugin_origin = plugin_root_url(&origin, &row.id);
    let endpoint = plugin_direct_base_url(&origin, &row.id);
    let route_records = if is_model_router {
        Some(model_router::list_enabled_routable_routes_with_manager(
            &db,
            Some(manager.inner()),
        )?)
    } else {
        None
    };

    if let Some(agent) = &agent {
        let record = agent_store::upsert_plugin_provider_in_scope_with_api_key(
            &db,
            &agent.provider_scope(),
            &row.id,
            &display_name,
            &endpoint,
            agent_models_from_plugin(Some(db.inner()), &models, route_records.as_deref()),
            Some(resolved_api_key),
        )?;
        let _ = app.emit("config-changed", "window");
        return Ok(AddPluginProviderToCliResult {
            cli_key: agent.cli_key(),
            provider_id: row.id.clone(),
            provider_name: record.name,
            mode: "agent_cli".to_string(),
            endpoint_url: endpoint,
            model_count: models.len(),
            gateway_running,
        });
    }

    let mode = if let Some(cli) = takeover_cli(&cli_key) {
        let protocol = plugin_protocol(row);
        let profiles = resolve_cli_model_profiles(
            Some(db.inner()),
            &models,
            route_records.as_deref(),
            takeover_preset_npms(&cli_key),
        );
        let settings_config = takeover_settings(
            &cli_key,
            &plugin_origin,
            &endpoint,
            &profiles,
            protocol,
            resolved_api_key,
        )?;
        let record = takeover_record(&display_name, &plugin_provider, protocol, settings_config);
        upsert_plugin_provider_record(&db, cli, &format!("plugin-{}", row.id), &row.id, record)?;
        "gateway_takeover"
    } else {
        let cli = file_cli(&cli_key)
            .ok_or_else(|| format!("'{cli_key}' has no plugin integration path"))?;
        let profiles = resolve_cli_model_profiles(
            Some(db.inner()),
            &models,
            route_records.as_deref(),
            file_cli_preset_npms(cli),
        );
        upsert_plugin_file_provider(
            &app,
            &db,
            cli,
            &row.id,
            &display_name,
            &endpoint,
            &profiles,
            resolved_api_key,
        )
        .await?;
        emit_file_cli_sync_events(&app, cli);
        "direct_plugin_route"
    };
    let _ = app.emit("config-changed", "window");

    Ok(AddPluginProviderToCliResult {
        cli_key,
        provider_id: row.id.clone(),
        provider_name: display_name,
        mode: mode.to_string(),
        endpoint_url: endpoint,
        model_count: models.len(),
        gateway_running,
    })
}

fn model_ids_from_value(value: &Value) -> Vec<String> {
    if let Some(models) = value.as_object() {
        return models.keys().cloned().collect();
    }
    value
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    row.get("id")
                        .or_else(|| row.get("modelId"))
                        .or_else(|| row.get("model"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn patch_entry_models(cli: FileCli, entry: &mut Value, profiles: &[ResolvedCliModelProfile]) {
    let Some(object) = entry.as_object_mut() else {
        return;
    };
    let models_value = match cli {
        FileCli::OpenCode => opencode_model_map(profiles),
        FileCli::Hermes => hermes_model_map(profiles),
        FileCli::OpenClaw => Value::Array(openclaw_model_entries(profiles)),
        FileCli::Pi | FileCli::OmoNative => Value::Array(pi_model_entries(profiles)),
        FileCli::OhMyPi => Value::Array(omp_model_entries(profiles)),
        FileCli::Dsh => Value::Array(dsh_model_entries(profiles)),
        FileCli::Zcode | FileCli::Workbuddy | FileCli::Codebuddy => return,
    };
    object.insert("models".to_string(), models_value);
}

async fn sync_file_provider_models<R: crate::host::Runtime>(
    app: &AppHandle<R>,
    db: &SqliteDbState,
    cli: FileCli,
    cli_provider_id: &str,
    plugin_provider_id: &str,
    origin: &str,
    profiles: &[ResolvedCliModelProfile],
) -> Result<Vec<String>, String> {
    let provider_key = if cli_provider_id.trim().is_empty() {
        format!("plugin-{plugin_provider_id}")
    } else {
        cli_provider_id.trim().to_string()
    };
    match cli {
        FileCli::OpenCode => {
            let path = Path::new(
                &crate::coding::open_code::commands::get_opencode_config_path_from_db(db)?,
            )
            .to_path_buf();
            let mut entry = crate::coding::open_code::commands::read_opencode_provider_at(
                &path,
                &provider_key,
            )?
            .ok_or_else(|| format!("OpenCode provider '{provider_key}' was not found"))?;
            let old = model_ids_from_value(entry.get("models").unwrap_or(&Value::Null));
            patch_entry_models(cli, &mut entry, profiles);
            crate::coding::open_code::commands::upsert_opencode_plugin_provider(
                db,
                &path,
                &provider_key,
                entry,
            )
            .await?;
            Ok(old)
        }
        FileCli::OpenClaw => {
            let config_path =
                crate::coding::open_claw::commands::get_openclaw_config_path_from_db(db)?;
            let path = Path::new(&config_path);
            let mut entry =
                crate::coding::open_claw::commands::read_openclaw_provider_at(path, &provider_key)?
                    .ok_or_else(|| format!("OpenClaw provider '{provider_key}' was not found"))?;
            let old = model_ids_from_value(entry.get("models").unwrap_or(&Value::Null));
            patch_entry_models(cli, &mut entry, profiles);
            let backup_dir = crate::app_paths::resolved_data_dir()
                .join("backups")
                .join("openclaw");
            crate::coding::open_claw::commands::upsert_openclaw_provider_at(
                path,
                &backup_dir,
                usize::MAX,
                &provider_key,
                entry,
            )?;
            Ok(old)
        }
        FileCli::Pi => {
            let path = crate::coding::pi::commands::get_pi_models_path_async(db).await?;
            let mut entry =
                crate::coding::pi::commands::read_pi_models_provider_at(&path, &provider_key)?
                    .ok_or_else(|| format!("Pi provider '{provider_key}' was not found"))?;
            let old = model_ids_from_value(entry.get("models").unwrap_or(&Value::Null));
            patch_entry_models(cli, &mut entry, profiles);
            crate::coding::pi::commands::upsert_pi_models_provider_at(&path, &provider_key, entry)?;
            Ok(old)
        }
        FileCli::OhMyPi => {
            let path = crate::coding::oh_my_pi::commands::get_omp_models_path_async(db).await?;
            let mut entry = crate::coding::oh_my_pi::commands::read_omp_models_provider_at(
                &path,
                &provider_key,
            )?
            .ok_or_else(|| format!("OMP provider '{provider_key}' was not found"))?;
            let old = model_ids_from_value(entry.get("models").unwrap_or(&Value::Null));
            patch_entry_models(cli, &mut entry, profiles);
            crate::coding::oh_my_pi::commands::upsert_omp_models_provider_at(
                &path,
                &provider_key,
                entry,
            )?;
            Ok(old)
        }
        FileCli::OmoNative => {
            let agent_dir =
                crate::coding::omo_native::providers::omo_native_agent_dir_from_db(db).await?;
            let mut entry = crate::coding::omo_native::providers::read_omo_native_provider_at(
                &agent_dir,
                &provider_key,
            )?
            .ok_or_else(|| format!("OMO Native provider '{provider_key}' was not found"))?;
            let old = model_ids_from_value(entry.get("models").unwrap_or(&Value::Null));
            patch_entry_models(cli, &mut entry, profiles);
            crate::coding::omo_native::providers::upsert_omo_native_provider_at(
                &agent_dir,
                &provider_key,
                entry,
                None,
            )?;
            Ok(old)
        }
        FileCli::Hermes => {
            let config_path =
                crate::coding::hermes::commands::get_hermes_config_path_async(db).await?;
            let mut entry = crate::coding::hermes::commands::read_hermes_models_provider_at(
                &config_path,
                &provider_key,
            )?
            .ok_or_else(|| format!("Hermes provider '{provider_key}' was not found"))?;
            let old = model_ids_from_value(entry.get("models").unwrap_or(&Value::Null));
            patch_entry_models(cli, &mut entry, profiles);
            crate::coding::hermes::commands::upsert_hermes_models_provider_at(
                app,
                &config_path,
                &provider_key,
                entry,
            )?;
            Ok(old)
        }
        FileCli::Dsh => {
            let mut entry =
                crate::coding::dsh::commands::read_dsh_models_provider_at(db, &provider_key)
                    .await?
                    .ok_or_else(|| format!("DSH provider '{provider_key}' was not found"))?;
            let old = model_ids_from_value(entry.get("models").unwrap_or(&Value::Null));
            patch_entry_models(cli, &mut entry, profiles);
            crate::coding::dsh::commands::upsert_dsh_models_provider_at(
                db,
                &provider_key,
                entry,
                None,
            )
            .await?;
            Ok(old)
        }
        FileCli::Workbuddy | FileCli::Codebuddy => {
            let cli_key = if cli == FileCli::Codebuddy {
                GatewayCliKey::Codebuddy
            } else {
                GatewayCliKey::Workbuddy
            };
            let endpoint = plugin_direct_base_url(origin, plugin_provider_id);
            let root = workbuddy_family_root(db, cli_key).await;
            let existing = ModelsDocument::load(&root)?;
            let channel_base_url = normalize_channel_base_url(&endpoint);
            // Preserve whatever credential the channel was added with. Without
            // this a model refresh would silently replace a generated API key
            // with the placeholder and start failing `401`s.
            let api_key = existing
                .models
                .iter()
                .find_map(|entry| {
                    channel_key_of(entry)
                        .and_then(|(url, key)| (url == channel_base_url).then_some(key))
                })
                .unwrap_or_else(|| PLUGIN_API_KEY.to_string());
            let old = existing
                .models_for_channel(&channel_base_url, &api_key)
                .iter()
                .filter_map(entry_id)
                .collect();
            upsert_workbuddy_family_models(db, cli_key, &endpoint, profiles, &api_key).await?;
            Ok(old)
        }
        FileCli::Zcode => Ok(Vec::new()),
    }
}

/// Replace a takeover record's model list in place: names, sort index, notes
/// and every other user field survive, only the catalog/default model changes.
fn patch_takeover_settings(
    cli_key: &str,
    settings: &mut Value,
    profiles: &[ResolvedCliModelProfile],
) -> Vec<String> {
    let old = match cli_key {
        "claudecode" | "claudedesktop" => settings
            .get("env")
            .and_then(|env| env.get("ANTHROPIC_MODEL"))
            .and_then(Value::as_str)
            .map(|model| vec![model.to_string()])
            .unwrap_or_default(),
        "codex" | "grok" | "kimi" => settings
            .get("modelCatalog")
            .and_then(|catalog| catalog.get("models"))
            .map(model_ids_from_value)
            .unwrap_or_default(),
        "geminicli" => settings
            .get("env")
            .and_then(|env| env.get("GEMINI_MODEL"))
            .and_then(Value::as_str)
            .map(|model| vec![model.to_string()])
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    let first_model = profiles.first().map(|profile| profile.id.clone());
    match cli_key {
        "claudecode" | "claudedesktop" => {
            if let Some(env) = settings.get_mut("env").and_then(Value::as_object_mut) {
                match &first_model {
                    Some(first) => {
                        env.insert("ANTHROPIC_MODEL".to_string(), json!(first));
                    }
                    None => {
                        env.remove("ANTHROPIC_MODEL");
                    }
                }
            }
        }
        "codex" => {
            let catalog = profiles.iter().map(codex_catalog_entry).collect::<Vec<_>>();
            settings["modelCatalog"] = json!({ "models": catalog });
            let available_models: std::collections::HashSet<&str> =
                profiles.iter().map(|profile| profile.id.as_str()).collect();
            if let Some(settings_object) = settings.as_object_mut() {
                for key in ["autoReviewModelOverride", "auto_review_model_override"] {
                    let is_dangling = settings_object
                        .get(key)
                        .is_some_and(|value| match value.as_str() {
                            Some(current) => !available_models.contains(current.trim()),
                            None => true,
                        });
                    if is_dangling {
                        settings_object.remove(key);
                    }
                }
            }
        }
        "grok" => {
            // The channel-level `baseUrl` stays on the provider; catalog rows
            // only carry per-model metadata, exactly like the manual editor.
            let catalog = profiles
                .iter()
                .map(|profile| grok_catalog_entry(profile, None))
                .collect::<Vec<_>>();
            settings["modelCatalog"] = json!({ "models": catalog });
            if let Some(first) = first_model {
                settings["defaultModelKey"] = json!(first);
            }
        }
        "kimi" => {
            let catalog = profiles.iter().map(kimi_catalog_entry).collect::<Vec<_>>();
            settings["modelCatalog"] = json!({ "models": catalog });
            if let Some(first) = first_model {
                settings["defaultModelKey"] = json!(first);
            }
        }
        "geminicli" => {
            if let Some(env) = settings.get_mut("env").and_then(Value::as_object_mut) {
                match &first_model {
                    Some(first) => {
                        env.insert("GEMINI_MODEL".to_string(), json!(first));
                    }
                    None => {
                        env.remove("GEMINI_MODEL");
                    }
                }
            }
        }
        _ => {}
    }
    old
}

async fn sync_takeover_models(
    db: &SqliteDbState,
    cli: Cli,
    cli_provider_id: &str,
    profiles: &[ResolvedCliModelProfile],
) -> Result<Vec<String>, String> {
    let row = db
        .with_conn(|conn| db_get(conn, DbTable::CliProvider(cli), cli_provider_id))?
        .ok_or_else(|| format!("Provider '{cli_provider_id}' was not found"))?;
    let settings_text = row
        .get("settings_config")
        .and_then(Value::as_str)
        .ok_or_else(|| "Provider has no settings_config".to_string())?;
    let mut settings: Value = serde_json::from_str(settings_text)
        .map_err(|error| format!("Invalid provider settings_config: {error}"))?;
    let cli_key = match cli {
        Cli::Claude => "claudecode",
        Cli::ClaudeDesktop => "claudedesktop",
        Cli::Codex => "codex",
        Cli::Grok => "grok",
        Cli::Kimi => "kimi",
        Cli::Gemini => "geminicli",
        _ => return Err("Not a gateway-takeover CLI".to_string()),
    };
    let old = patch_takeover_settings(cli_key, &mut settings, profiles);

    let mut data = row.clone();
    let data_object = data
        .as_object_mut()
        .ok_or_else(|| "Provider row must be a JSON object".to_string())?;
    data_object.insert(
        "settings_config".to_string(),
        json!(serde_json::to_string(&settings)
            .map_err(|error| format!("Failed to serialize provider settings: {error}"))?),
    );
    data_object.remove("id");
    data_object.remove("created_at");
    data_object.remove("updated_at");
    db.with_conn(|conn| db_put(conn, DbTable::CliProvider(cli), cli_provider_id, &data))?;
    Ok(old)
}

async fn sync_zcode_models(
    db: &SqliteDbState,
    cli_provider_id: &str,
    profiles: &[ResolvedCliModelProfile],
) -> Result<Vec<String>, String> {
    let mut settings = read_zcode_settings(db, cli_provider_id)?;
    let old = settings
        .models
        .iter()
        .map(|row| row.model_id.clone())
        .collect::<Vec<_>>();
    settings.models = zcode_model_rows(profiles);
    settings.default_model_id = profiles.first().map(|profile| profile.id.clone());
    let path = crate::coding::zcode::commands::zcode_provider_config_path(db)?;
    crate::coding::zcode::commands::project_zcode_provider_at(&path, &mut settings).await?;

    let row = read_zcode_row(db, cli_provider_id)?;
    let row_id = row
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| "ZCode provider row has no id".to_string())?
        .to_string();
    let mut data = row;
    let data_object = data
        .as_object_mut()
        .ok_or_else(|| "ZCode provider row must be a JSON object".to_string())?;
    data_object.insert(
        "settings_config".to_string(),
        json!(serde_json::to_string(&settings)
            .map_err(|error| format!("Failed to serialize ZCode settings: {error}"))?),
    );
    data_object.remove("created_at");
    data_object.remove("updated_at");
    db.with_conn(|conn| db_put(conn, DbTable::CliProvider(Cli::Zcode), &row_id, &data))?;
    Ok(old)
}

fn read_zcode_row(db: &SqliteDbState, cli_provider_id: &str) -> Result<Value, String> {
    db.with_conn(|conn| {
        if let Some(row) = db_get(conn, DbTable::CliProvider(Cli::Zcode), cli_provider_id)? {
            return Ok(Some(row));
        }
        Ok(db_list(conn, DbTable::CliProvider(Cli::Zcode), None)?
            .into_iter()
            .find(|row| {
                row.get("settings_config")
                    .and_then(Value::as_str)
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .and_then(|settings| {
                        settings
                            .get("providerId")
                            .or_else(|| settings.get("provider_id"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .as_deref()
                    == Some(cli_provider_id)
            }))
    })?
    .ok_or_else(|| format!("ZCode provider '{cli_provider_id}' was not found"))
}

fn read_zcode_settings(
    db: &SqliteDbState,
    cli_provider_id: &str,
) -> Result<ZcodeSettingsConfig, String> {
    let row = read_zcode_row(db, cli_provider_id)?;
    let settings_text = row
        .get("settings_config")
        .and_then(Value::as_str)
        .ok_or_else(|| "ZCode provider has no settings_config".to_string())?;
    serde_json::from_str(settings_text)
        .map_err(|error| format!("Invalid ZCode provider settings: {error}"))
}

fn count_model_changes(old: &[String], models: &[PluginModelInfo]) -> (usize, usize) {
    let new_ids = models
        .iter()
        .map(|model| model.id.as_str())
        .collect::<Vec<_>>();
    let added = new_ids
        .iter()
        .filter(|id| !old.iter().any(|old_id| old_id == *id))
        .count();
    let updated = new_ids
        .iter()
        .filter(|id| old.iter().any(|old_id| old_id == *id))
        .count();
    (added, updated)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_sync_cli_provider_models<R: crate::host::Runtime>(
    app: AppHandle<R>,
    db: State<'_, SqliteDbState>,
    manager: State<'_, PluginManagerState>,
    gateway: State<'_, ProxyGatewayState>,
    cli_key: String,
    cli_provider_id: String,
    plugin_provider_id: String,
) -> Result<SyncPluginModelsResult, String> {
    let agent = match agent_id_from_cli_key(&cli_key) {
        Some(agent_id) => Some(require_enabled_agent(manager.inner(), &agent_id)?),
        None => None,
    };
    let cli_key = match &agent {
        Some(agent) => agent.cli_key(),
        None => normalize_cli_key(&cli_key)?,
    };
    let is_model_router = is_model_router_provider(&plugin_provider_id, None);
    // Custom channels are stored in SQLite too; they never need the Bun host,
    // so skip the plugin listing entirely.
    let is_custom = custom_channels::is_custom_provider(&plugin_provider_id, None);
    let rows = if is_model_router || is_custom {
        Vec::new()
    } else {
        gateway_bridge::list_plugin_provider_rows(manager.inner(), true).await?
    };
    let virtual_row;
    let row = if is_model_router {
        virtual_row = model_router::provider_row_from_enabled_routes_with_manager(
            &db,
            Some(manager.inner()),
        )?;
        &virtual_row
    } else if is_custom {
        virtual_row = custom_channels::provider_row_for_cli(&db, &plugin_provider_id)?;
        &virtual_row
    } else {
        rows.iter()
            .find(|row| row.id == plugin_provider_id)
            .ok_or_else(|| {
                format!(
                    "Plugin provider '{plugin_provider_id}' is not offered by any installed plugin"
                )
            })?
    };

    let settings = load_settings_from_sqlite_state(&db)?;
    let (origin, _) = gateway_origin(&settings, Some(&gateway));
    let route_records = if is_model_router {
        Some(model_router::list_enabled_routable_routes_with_manager(
            &db,
            Some(manager.inner()),
        )?)
    } else {
        None
    };

    if let Some(agent) = &agent {
        let models = gateway_bridge::models_for_cli(row, PluginAccountStrategy::AutoRotate, None);
        let existing = agent_store::list_agent_providers_in_scope(&db, &agent.provider_scope())?
            .into_iter()
            .find(|provider| provider.plugin_provider_id.as_deref() == Some(row.id.as_str()));
        let old = existing
            .as_ref()
            .map(|provider| {
                provider
                    .models
                    .iter()
                    .map(|model| model.id.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let name = existing
            .as_ref()
            .map(|provider| provider.name.clone())
            .unwrap_or_else(|| {
                if row.name.trim().is_empty() {
                    row.id.clone()
                } else {
                    row.name.clone()
                }
            });
        let endpoint = plugin_direct_base_url(&origin, &row.id);
        let record = agent_store::upsert_plugin_provider_in_scope(
            &db,
            &agent.provider_scope(),
            &row.id,
            &name,
            &endpoint,
            agent_models_from_plugin(Some(db.inner()), &models, route_records.as_deref()),
        )?;
        let _ = app.emit("config-changed", "window");
        let (added, updated) = count_model_changes(&old, &models);
        return Ok(SyncPluginModelsResult {
            cli_key: agent.cli_key(),
            cli_provider_id: record.id,
            model_count: models.len(),
            added,
            updated,
        });
    }

    let (old, models) = if let Some(cli) = takeover_cli(&cli_key) {
        let provider_id = if cli_provider_id.trim().is_empty() {
            format!("plugin-{}", row.id)
        } else {
            cli_provider_id.trim().to_string()
        };
        let stored = stored_plugin_account_ref(&db, cli, &provider_id);
        let strategy = stored
            .as_ref()
            .map(|reference| reference.account_strategy)
            .unwrap_or_default();
        let account_key = match strategy {
            PluginAccountStrategy::Single if !is_model_router && !is_custom => single_account_key(
                manager.inner(),
                &row.id,
                stored.and_then(|reference| reference.account_key),
            ),
            _ => None,
        };
        let models = gateway_bridge::models_for_cli(row, strategy, account_key.as_deref());
        let profiles = resolve_cli_model_profiles(
            Some(db.inner()),
            &models,
            route_records.as_deref(),
            takeover_preset_npms(&cli_key),
        );
        let old = sync_takeover_models(&db, cli, &provider_id, &profiles).await?;
        (old, models)
    } else {
        let cli = file_cli(&cli_key)
            .ok_or_else(|| format!("'{cli_key}' has no plugin integration path"))?;
        let models = gateway_bridge::models_for_cli(row, PluginAccountStrategy::AutoRotate, None);
        let profiles = resolve_cli_model_profiles(
            Some(db.inner()),
            &models,
            route_records.as_deref(),
            file_cli_preset_npms(cli),
        );
        let old = if cli == FileCli::Zcode {
            sync_zcode_models(&db, &cli_provider_id, &profiles).await?
        } else {
            sync_file_provider_models(
                &app,
                &db,
                cli,
                &cli_provider_id,
                &row.id,
                &origin,
                &profiles,
            )
            .await?
        };
        emit_file_cli_sync_events(&app, cli);
        (old, models)
    };
    let _ = app.emit("config-changed", "window");

    let (added, updated) = count_model_changes(&old, &models);
    Ok(SyncPluginModelsResult {
        cli_key,
        cli_provider_id,
        model_count: models.len(),
        added,
        updated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::CliConfigKind;
    use crate::plugins::model_router::{
        upsert_model_route, ModelRouteTargetInput, PluginModelRouteUpsertInput,
    };

    fn install_model_router_route(db: &SqliteDbState, model_id: &str) {
        upsert_model_route(
            db,
            PluginModelRouteUpsertInput {
                model_id: model_id.to_string(),
                targets: Some(vec![ModelRouteTargetInput {
                    provider_id: "channel-a".to_string(),
                    target_model: format!("{model_id}-vendor"),
                    ..ModelRouteTargetInput::default()
                }]),
                ..PluginModelRouteUpsertInput::default()
            },
        )
        .expect("install model route");
    }

    fn model_router_add_input(cli_key: &str) -> AddPluginProviderToCliInput {
        AddPluginProviderToCliInput {
            cli_key: cli_key.to_string(),
            plugin_spec: "builtin:model-router".to_string(),
            provider_id: "model-router".to_string(),
            display_name: None,
            account_strategy: PluginAccountStrategy::default(),
            account_key: None,
            model_ids: Vec::new(),
            api_key_id: None,
        }
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn model_router_takeover_add_and_sync_are_idempotent() {
        use crate::host::Manager;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        install_model_router_route(&db, "alpha-model");
        install_model_router_route(&db, "beta-model");

        for _ in 0..2 {
            let result = crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
                app.handle().clone(),
                app.state::<SqliteDbState>(),
                app.state::<PluginManagerState>(),
                app.state::<ProxyGatewayState>(),
                model_router_add_input("claudecode"),
            ))
            .expect("add model router provider");
            assert_eq!(result.provider_id, "model-router");
            assert_eq!(result.mode, "gateway_takeover");
            assert_eq!(result.model_count, 2);
            assert!(
                result.endpoint_url.ends_with("/plugin/model-router/v1"),
                "{}",
                result.endpoint_url
            );
        }

        let rows = db
            .with_conn(|conn| db_list(conn, DbTable::CliProvider(Cli::Claude), None))
            .expect("list Claude providers");
        assert_eq!(rows.len(), 1, "re-adding must update the same record");
        let record = &rows[0];
        assert_eq!(
            record["meta"]["pluginProvider"]["providerId"],
            "model-router"
        );
        assert_eq!(
            record["meta"]["pluginProvider"]["pluginSpec"],
            "builtin:model-router"
        );
        let settings: Value =
            serde_json::from_str(record["settings_config"].as_str().unwrap()).expect("settings");
        let base_url = settings["env"]["ANTHROPIC_BASE_URL"].as_str().unwrap();
        assert!(base_url.ends_with("/plugin/model-router"), "{base_url}");
        assert_eq!(settings["env"]["ANTHROPIC_MODEL"], "alpha-model");

        for _ in 0..2 {
            let result = crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
                app.handle().clone(),
                app.state::<SqliteDbState>(),
                app.state::<PluginManagerState>(),
                app.state::<ProxyGatewayState>(),
                "claudecode".to_string(),
                "plugin-model-router".to_string(),
                "model-router".to_string(),
            ))
            .expect("sync model router provider");
            assert_eq!(result.model_count, 2);
            assert_eq!((result.added, result.updated), (1, 1));
        }
        let rows = db
            .with_conn(|conn| db_list(conn, DbTable::CliProvider(Cli::Claude), None))
            .expect("list Claude providers");
        assert_eq!(rows.len(), 1, "syncing must not duplicate the record");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn model_router_file_cli_add_and_sync_are_idempotent() {
        use crate::host::Manager;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let config_path = dir.path().join("opencode.json");
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Common),
                "common",
                &json!({ "config_path": config_path.to_string_lossy() }),
            )
        })
        .expect("point OpenCode at the temp config");
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        install_model_router_route(&db, "alpha-model");
        install_model_router_route(&db, "beta-model");

        for _ in 0..2 {
            let result = crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
                app.handle().clone(),
                app.state::<SqliteDbState>(),
                app.state::<PluginManagerState>(),
                app.state::<ProxyGatewayState>(),
                model_router_add_input("opencode"),
            ))
            .expect("add model router provider");
            assert_eq!(result.mode, "direct_plugin_route");
            assert_eq!(result.model_count, 2);
            assert!(
                result.endpoint_url.ends_with("/plugin/model-router/v1"),
                "{}",
                result.endpoint_url
            );
        }

        let read_config = |path: &std::path::Path| -> Value {
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).expect("config json")
        };
        let config = read_config(&config_path);
        let providers = config["provider"].as_object().expect("provider map");
        assert_eq!(providers.len(), 1, "re-adding must not duplicate providers");
        let provider = &providers["plugin-model-router"];
        assert!(provider["options"]["baseURL"]
            .as_str()
            .unwrap()
            .ends_with("/plugin/model-router/v1"));
        let model_ids = provider["models"]
            .as_object()
            .expect("model map")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(model_ids.len(), 2);
        assert!(model_ids.contains(&"alpha-model".to_string()));
        assert!(model_ids.contains(&"beta-model".to_string()));

        for _ in 0..2 {
            let result = crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
                app.handle().clone(),
                app.state::<SqliteDbState>(),
                app.state::<PluginManagerState>(),
                app.state::<ProxyGatewayState>(),
                "opencode".to_string(),
                "plugin-model-router".to_string(),
                "model-router".to_string(),
            ))
            .expect("sync model router provider");
            assert_eq!(result.model_count, 2);
            assert_eq!((result.added, result.updated), (0, 2));
        }
        let config = read_config(&config_path);
        assert_eq!(config["provider"].as_object().unwrap().len(), 1);
        assert_eq!(
            config["provider"]["plugin-model-router"]["models"]
                .as_object()
                .unwrap()
                .len(),
            2,
            "syncing must not accumulate stale or duplicate models"
        );
    }

    fn custom_channel_with_model(db: &SqliteDbState, model_id: &str) -> String {
        custom_channels::create_custom_channel(
            db,
            custom_channels::CustomChannelCreateInput {
                name: "Custom Channel".to_string(),
                protocol: "openai-chat".to_string(),
                base_url: "https://api.custom.example".to_string(),
                api_key: "sk-test-1234567890".to_string(),
                key_strategy: None,
                header_overrides: None,
                body_overrides: None,
                transform_options: None,
                endpoints: None,
                model_protocols: None,
                tags: None,
                models: vec![custom_channels::CustomChannelModel {
                    id: model_id.to_string(),
                    name: String::new(),
                    api_id: String::new(),
                }],
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                enabled: None,
                remark: None,
                usage_query: None,
                proxy: None,
                rate_limit: None,
            },
        )
        .expect("create custom channel")
        .id
    }

    fn custom_channel_add_input(cli_key: &str, provider_id: &str) -> AddPluginProviderToCliInput {
        AddPluginProviderToCliInput {
            cli_key: cli_key.to_string(),
            plugin_spec: custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC.to_string(),
            provider_id: provider_id.to_string(),
            display_name: None,
            account_strategy: PluginAccountStrategy::default(),
            account_key: None,
            model_ids: Vec::new(),
            api_key_id: None,
        }
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn custom_channel_takeover_add_and_sync_fill_preset_capabilities() {
        use crate::host::Manager;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        let channel_id = custom_channel_with_model(&db, "deepseek-chat");

        let result = crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            custom_channel_add_input("codex", &channel_id),
        ))
        .expect("add custom channel to Codex");
        assert_eq!(result.provider_id, channel_id);
        assert_eq!(result.mode, "gateway_takeover");
        assert_eq!(result.model_count, 1);
        assert!(
            result
                .endpoint_url
                .ends_with(&format!("/plugin/{channel_id}/v1")),
            "{}",
            result.endpoint_url
        );

        let rows = db
            .with_conn(|conn| db_list(conn, DbTable::CliProvider(Cli::Codex), None))
            .expect("list Codex providers");
        assert_eq!(rows.len(), 1);
        let record = &rows[0];
        assert_eq!(
            record["meta"]["pluginProvider"]["providerId"],
            channel_id.as_str()
        );
        assert_eq!(
            record["meta"]["pluginProvider"]["pluginSpec"],
            custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC
        );
        let settings: Value =
            serde_json::from_str(record["settings_config"].as_str().unwrap()).expect("settings");
        assert_eq!(
            settings["modelCatalog"]["models"][0]["model"],
            "deepseek-chat"
        );
        assert_eq!(
            settings["modelCatalog"]["models"][0]["contextWindow"], 128_000,
            "the preset catalogue must fill capabilities for custom channels too"
        );
        assert_eq!(
            settings["modelCatalog"]["models"][0]["displayName"],
            "DeepSeek Chat"
        );

        for _ in 0..2 {
            let result = crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
                app.handle().clone(),
                app.state::<SqliteDbState>(),
                app.state::<PluginManagerState>(),
                app.state::<ProxyGatewayState>(),
                "codex".to_string(),
                format!("plugin-{channel_id}"),
                channel_id.clone(),
            ))
            .expect("sync custom channel");
            assert_eq!(result.model_count, 1);
            assert_eq!(result.added, 0);
        }
        let rows = db
            .with_conn(|conn| db_list(conn, DbTable::CliProvider(Cli::Codex), None))
            .expect("list Codex providers");
        assert_eq!(rows.len(), 1, "syncing must not duplicate the record");
        let settings: Value =
            serde_json::from_str(rows[0]["settings_config"].as_str().unwrap()).expect("settings");
        assert_eq!(
            settings["modelCatalog"]["models"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            settings["modelCatalog"]["models"][0]["contextWindow"],
            128_000
        );
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn custom_channel_file_cli_add_and_sync_are_idempotent() {
        use crate::host::Manager;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let config_path = dir.path().join("opencode.json");
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Common),
                "common",
                &json!({ "config_path": config_path.to_string_lossy() }),
            )
        })
        .expect("point OpenCode at the temp config");
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        let channel_id = custom_channel_with_model(&db, "deepseek-chat");

        let result = crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            custom_channel_add_input("opencode", &channel_id),
        ))
        .expect("add custom channel to OpenCode");
        assert_eq!(result.mode, "direct_plugin_route");
        assert_eq!(result.model_count, 1);
        assert!(
            result
                .endpoint_url
                .ends_with(&format!("/plugin/{channel_id}/v1")),
            "{}",
            result.endpoint_url
        );

        let read_config = |path: &std::path::Path| -> Value {
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).expect("config json")
        };
        let provider_id = format!("plugin-{channel_id}");
        let config = read_config(&config_path);
        let provider = &config["provider"][&provider_id];
        assert!(provider["options"]["baseURL"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/plugin/{channel_id}/v1")));
        assert_eq!(
            provider["models"]["deepseek-chat"]["limit"],
            json!({"context": 128_000, "output": 8_192}),
            "preset limits must be projected into OpenCode's schema"
        );

        for _ in 0..2 {
            let result = crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
                app.handle().clone(),
                app.state::<SqliteDbState>(),
                app.state::<PluginManagerState>(),
                app.state::<ProxyGatewayState>(),
                "opencode".to_string(),
                provider_id.clone(),
                channel_id.clone(),
            ))
            .expect("sync custom channel");
            assert_eq!(result.model_count, 1);
            assert_eq!(result.added, 0);
        }
        let config = read_config(&config_path);
        assert_eq!(
            config["provider"][&provider_id]["models"]
                .as_object()
                .unwrap()
                .len(),
            1,
            "syncing must not accumulate stale or duplicate models"
        );
    }

    #[test]
    fn every_coding_tab_is_listed_once() {
        let targets = cli_targets();
        let keys = targets
            .iter()
            .map(|target| target.cli_key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            keys,
            vec![
                "claudecode",
                "claudedesktop",
                "codex",
                "grok",
                "kimi",
                "geminicli",
                "zcode",
                "workbuddy",
                "codebuddy",
                "opencode",
                "openclaw",
                "pi",
                "oh_my_pi",
                "omo_native",
                "hermes",
                "dsh",
            ]
        );
        for target in &targets {
            assert!(matches!(
                target.mode.as_str(),
                "gateway_takeover" | "direct_plugin_route"
            ));
            assert!(target.icon.is_none(), "static tabs carry no agent icon");
            assert!(target.supported);
            assert!(target.reason.is_none());
        }
    }

    #[test]
    fn agent_cli_targets_carry_the_manifest_icon() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, dir.path().join("app-data"));
        agent_store::set_builtin_agent_installed(manager.db(), "antigravity_app", true).unwrap();

        let targets = cli_targets_for_manager(&manager);
        let agent = targets
            .iter()
            .find(|target| target.cli_key == "agent:antigravity_app")
            .expect("built-in Antigravity agent target");
        assert_eq!(agent.mode, "agent_cli");
        assert_eq!(agent.icon.as_deref(), Some("antigravity"));
    }

    /// Install one local plugin package whose `agent.js` exports `agent`.
    fn install_agent_package(
        db: &SqliteDbState,
        root: &std::path::Path,
        plugin_id: &str,
        agent: Value,
    ) {
        let package = root.join(plugin_id);
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            json!({
                "name": plugin_id,
                "version": "1.0.0",
                "magpie": { "agent": "./agent.js" },
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            package.join("agent.js"),
            format!(
                "export const agent = {};",
                serde_json::to_string(&agent).unwrap()
            ),
        )
        .unwrap();
        crate::plugins::store::upsert_installed_plugin(
            db,
            &crate::plugins::types::InstalledPluginRecord {
                id: plugin_id.to_string(),
                spec: plugin_id.to_string(),
                package_name: plugin_id.to_string(),
                display_name: "Agent Plugin".to_string(),
                version: "1.0.0".to_string(),
                kind: crate::plugins::types::PluginKind::Agent,
                enabled: true,
                source_type: "local".to_string(),
                local_path: package.to_string_lossy().to_string(),
                contributions: crate::plugins::types::PluginContributions {
                    has_agent: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
    }

    fn install_usage_only_agent(db: &SqliteDbState, root: &std::path::Path) {
        install_agent_package(
            db,
            root,
            "usage-only-plugin",
            json!({
                "id": "usage_only_agent",
                "name": "Usage Only Agent",
                "sessions": {
                    "readOnly": true,
                    "roots": [{
                        "id": "logs",
                        "kind": "dir",
                        "path": "~/.usage-only-agent/logs"
                    }],
                    "usage": { "enabled": true, "parserRevision": 1 }
                }
            }),
        );
    }

    #[test]
    fn usage_only_agents_get_no_cli_target() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        install_agent_package(
            &db,
            dir.path(),
            "normal-plugin",
            json!({
                "id": "normal_agent",
                "name": "Normal Agent",
                "config": "~/.normal-agent/config.json"
            }),
        );
        install_usage_only_agent(&db, dir.path());
        install_agent_package(
            &db,
            dir.path(),
            "hidden-tab-plugin",
            json!({
                "id": "hidden_tab_agent",
                "name": "Hidden Tab Agent",
                "config": "~/.hidden-tab-agent/config.json",
                "ui": { "showTab": false }
            }),
        );

        let targets = cli_targets_for_manager(&manager);
        let keys = targets
            .iter()
            .map(|target| target.cli_key.as_str())
            .collect::<Vec<_>>();
        assert!(keys.contains(&"agent:normal_agent"));
        assert!(
            !keys.contains(&"agent:usage_only_agent"),
            "usage-only collectors must not add a top-level CLI tab"
        );
        assert!(
            !keys.contains(&"agent:hidden_tab_agent"),
            "ui.showTab = false must hide the top-level CLI tab"
        );
    }

    #[test]
    fn require_enabled_agent_rejects_usage_only_agents() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        install_agent_package(
            &db,
            dir.path(),
            "normal-plugin",
            json!({
                "id": "normal_agent",
                "name": "Normal Agent",
                "config": "~/.normal-agent/config.json"
            }),
        );
        install_usage_only_agent(&db, dir.path());

        let normal = require_enabled_agent(&manager, "normal_agent").expect("normal agent");
        assert_eq!(normal.id, "normal_agent");

        let error = require_enabled_agent(&manager, "usage_only_agent").unwrap_err();
        assert_eq!(
            error,
            "Agent 'usage_only_agent' is a usage-only plugin without a CLI config target"
        );
    }

    #[test]
    fn uninstalled_builtin_agents_get_no_cli_target() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, dir.path().join("app-data"));

        let targets = cli_targets_for_manager(&manager);
        assert!(targets
            .iter()
            .all(|target| !target.cli_key.starts_with("agent:")));
    }

    #[test]
    fn agent_cli_keys_keep_the_plugin_id_case() {
        assert_eq!(
            agent_id_from_cli_key(" agent:Antigravity_App "),
            Some("Antigravity_App".to_string())
        );
        assert_eq!(agent_id_from_cli_key("agent:"), None);
        assert_eq!(agent_id_from_cli_key("codex"), None);
    }

    #[test]
    fn plugin_models_keep_their_ids_when_added_to_an_agent() {
        let models = vec![PluginModelInfo {
            id: "claude-sonnet".to_string(),
            name: String::new(),
            ..PluginModelInfo::default()
        }];
        let records = agent_models_from_plugin(None, &models, None);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "claude-sonnet");
        assert_eq!(records[0].name, "claude-sonnet");
        assert!(records[0].reasoning_efforts.is_empty());
        assert_eq!(records[0].default_effort, None);
    }

    #[test]
    fn agent_models_extract_reasoning_efforts_from_variants_and_route_cards() {
        // Preset variants contribute the legal effort levels in fixed order.
        let preset_records = agent_models_from_plugin(None, &model_info("gemini-4-neon"), None);
        assert!(preset_records[0].supports_thinking);
        assert_eq!(
            preset_records[0].reasoning_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(preset_records[0].default_effort, None);

        // A model-router card's effort list (including non-agent levels such
        // as `none`) becomes the model's legal agent efforts.
        let route: PluginModelRouteRecord = serde_json::from_value(json!({
            "id": "route-efforts",
            "modelId": "gemini-4-neon",
            "enabled": true,
            "modelCard": {
                "reasoningEfforts": ["high", "low", "none", "max"]
            }
        }))
        .expect("route record with reasoning efforts");
        let records =
            agent_models_from_plugin(None, &model_info("gemini-4-neon"), Some(&[route]));
        assert!(records[0].supports_thinking);
        assert_eq!(
            records[0].reasoning_efforts,
            vec!["low", "high", "max"],
            "unknown or non-agent levels are dropped in fixed order"
        );
        assert_eq!(records[0].default_effort, None);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn model_router_cards_reach_agent_cli_models() {
        use crate::host::Manager;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        agent_store::set_builtin_agent_installed(&db, "antigravity_app", true)
            .expect("install built-in agent");

        let created = upsert_model_route(
            &db,
            PluginModelRouteUpsertInput {
                model_id: "card-model".to_string(),
                model_card: Some(crate::plugins::model_router::PluginModelRouteCard {
                    context_limit: Some(200_000),
                    max_output_tokens: Some(8_192),
                    tool_call: true,
                    vision: true,
                    reasoning: true,
                    input_modalities: vec!["text".to_string(), "image".to_string()],
                    output_modalities: vec!["text".to_string()],
                    ..crate::plugins::model_router::PluginModelRouteCard::default()
                }),
                targets: Some(vec![ModelRouteTargetInput {
                    provider_id: "channel-a".to_string(),
                    target_model: "vendor-a".to_string(),
                    ..ModelRouteTargetInput::default()
                }]),
                ..PluginModelRouteUpsertInput::default()
            },
        )
        .expect("install model route with a card");

        let add_input = AddPluginProviderToCliInput {
            cli_key: "agent:antigravity_app".to_string(),
            plugin_spec: "builtin:model-router".to_string(),
            provider_id: "model-router".to_string(),
            display_name: None,
            account_strategy: PluginAccountStrategy::default(),
            account_key: None,
            model_ids: Vec::new(),
            api_key_id: None,
        };
        let result = crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            add_input,
        ))
        .expect("add the router provider to an Agent CLI");
        assert_eq!(result.mode, "agent_cli");
        assert_eq!(result.model_count, 1);

        let stored_model = |db: &SqliteDbState| {
            // The built-in Antigravity agents share one provider scope, so the
            // row is stored under `agent:antigravity`, not `agent:<id>`.
            agent_store::list_agent_providers_in_scope(
                db,
                crate::plugins::agent_rt::store::ANTIGRAVITY_SHARED_PROVIDER_SCOPE,
            )
            .expect("list agent providers")
            .into_iter()
            .find(|provider| provider.plugin_provider_id.as_deref() == Some("model-router"))
                .and_then(|provider| {
                    provider
                        .models
                        .into_iter()
                        .find(|model| model.id == "card-model")
                })
                .expect("stored card model")
        };
        let model = stored_model(&db);
        assert_eq!(model.max_context_tokens, Some(200_000));
        assert_eq!(model.max_output_tokens, Some(8_192));
        assert!(model.supports_images);
        assert!(model.supports_thinking);

        // Changing the card and syncing refreshes the Agent CLI entry too.
        upsert_model_route(
            &db,
            PluginModelRouteUpsertInput {
                id: Some(created.id.clone()),
                model_id: "card-model".to_string(),
                model_card: Some(crate::plugins::model_router::PluginModelRouteCard {
                    context_limit: Some(64_000),
                    max_output_tokens: Some(2_048),
                    input_modalities: vec!["text".to_string()],
                    ..crate::plugins::model_router::PluginModelRouteCard::default()
                }),
                ..PluginModelRouteUpsertInput::default()
            },
        )
        .expect("update the model card");
        crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            "agent:antigravity_app".to_string(),
            String::new(),
            "model-router".to_string(),
        ))
        .expect("sync the Agent CLI provider");

        let model = stored_model(&db);
        assert_eq!(model.max_context_tokens, Some(64_000));
        assert_eq!(model.max_output_tokens, Some(2_048));
        assert!(!model.supports_images, "the card now declares text only");
        assert!(!model.supports_thinking);
    }

    #[test]
    fn wildcard_listen_host_is_written_as_loopback() {
        let settings = ProxyGatewaySettings {
            listen_host: "0.0.0.0".to_string(),
            listen_port: 37123,
            ..Default::default()
        };
        assert_eq!(local_gateway_origin(&settings), "http://127.0.0.1:37123");
        assert_eq!(
            plugin_direct_base_url("http://127.0.0.1:37123", "demo"),
            "http://127.0.0.1:37123/plugin/demo/v1"
        );
        assert_eq!(
            plugin_root_url("http://127.0.0.1:37123", "demo"),
            "http://127.0.0.1:37123/plugin/demo"
        );
    }

    fn sample_models() -> Vec<PluginModelInfo> {
        vec![
            PluginModelInfo {
                id: "alpha-model".to_string(),
                name: "Alpha Model".to_string(),
                npm: "@ai-sdk/openai-compatible".to_string(),
                ..PluginModelInfo::default()
            },
            PluginModelInfo {
                id: "beta-model".to_string(),
                name: String::new(),
                npm: String::new(),
                ..PluginModelInfo::default()
            },
        ]
    }

    fn sample_profiles() -> Vec<ResolvedCliModelProfile> {
        resolve_cli_model_profiles(None, &sample_models(), None, OPENAI_COMPATIBLE_PRESET_NPMS)
    }

    #[test]
    fn takeover_settings_cover_every_gateway_cli() {
        let profiles = sample_profiles();
        for (cli_key, cli) in [
            ("claudecode", Cli::Claude),
            ("claudedesktop", Cli::ClaudeDesktop),
            ("codex", Cli::Codex),
            ("grok", Cli::Grok),
            ("kimi", Cli::Kimi),
            ("geminicli", Cli::Gemini),
        ] {
            assert_eq!(takeover_cli(cli_key), Some(cli));
            let settings = takeover_settings(
                cli_key,
                "http://127.0.0.1:37123/plugin/demo",
                "http://127.0.0.1:37123/plugin/demo/v1",
                &profiles,
                AiProtocol::OpenAiChat,
                PLUGIN_API_KEY,
            )
            .expect("takeover settings");
            assert!(settings.is_object(), "{cli_key} settings must be an object");
            if cli_key == "codex" {
                let config = settings["config"].as_str().expect("codex config");
                assert!(
                    config.contains(r#"model_provider = "custom""#),
                    "codex takeover must reuse the shared custom provider id: {config}"
                );
                assert!(
                    config.contains("[model_providers.custom]"),
                    "codex takeover must define the shared custom provider table: {config}"
                );
                assert!(
                    !config.contains("[model_providers.plugin]"),
                    "codex takeover must not introduce a plugin provider id: {config}"
                );
            }
        }
    }

    #[test]
    fn takeover_record_round_trips_plugin_metadata() {
        let provider_ref = PluginProviderRef {
            plugin_spec: "@acme/plugin".to_string(),
            provider_id: "demo".to_string(),
            account_key: None,
            account_strategy: PluginAccountStrategy::Single,
        };
        let record = takeover_record(
            "Demo",
            &provider_ref,
            AiProtocol::AnthropicMessages,
            json!({ "env": { "ANTHROPIC_MODEL": "alpha-model" } }),
        );
        assert_eq!(record["category"], "custom");
        assert_eq!(record["meta"]["apiFormat"], "anthropic_messages");
        assert_eq!(record["meta"]["pluginProvider"]["providerId"], "demo");
        assert_eq!(
            record["meta"]["pluginProvider"]["accountStrategy"],
            "single"
        );
        let settings: Value =
            serde_json::from_str(record["settings_config"].as_str().unwrap()).unwrap();
        assert_eq!(settings["env"]["ANTHROPIC_MODEL"], "alpha-model");
    }

    #[test]
    fn patching_takeover_models_keeps_the_first_default() {
        let profiles = sample_profiles();
        let mut settings = json!({
            "modelCatalog": { "models": [{ "model": "alpha-model" }] },
            "defaultModelKey": "alpha-model",
        });
        let old = patch_takeover_settings("kimi", &mut settings, &profiles);
        assert_eq!(old, vec!["alpha-model".to_string()]);
        assert_eq!(settings["defaultModelKey"], "alpha-model");
        assert_eq!(
            settings["modelCatalog"]["models"].as_array().unwrap().len(),
            2
        );
        assert_eq!(
            settings["modelCatalog"]["models"][1]["displayName"],
            "beta-model"
        );
    }

    #[test]
    fn patching_codex_takeover_models_clears_dangling_auto_review_override() {
        let profiles = sample_profiles();
        let mut settings = json!({
            "modelCatalog": { "models": [{ "model": "retired-model" }] },
            "autoReviewModelOverride": "retired-model",
            "auto_review_model_override": "retired-model"
        });
        patch_takeover_settings("codex", &mut settings, &profiles);
        assert!(settings.get("autoReviewModelOverride").is_none());
        assert!(settings.get("auto_review_model_override").is_none());

        let mut kept = json!({
            "autoReviewModelOverride": " beta-model ",
            "auto_review_model_override": "alpha-model"
        });
        patch_takeover_settings("codex", &mut kept, &profiles);
        assert_eq!(kept["autoReviewModelOverride"], json!(" beta-model "));
        assert_eq!(kept["auto_review_model_override"], json!("alpha-model"));
    }

    #[test]
    fn patching_codex_takeover_models_clears_override_when_profiles_are_empty() {
        let mut settings = json!({
            "autoReviewModelOverride": "alpha-model"
        });
        patch_takeover_settings("codex", &mut settings, &[]);
        assert!(settings.get("autoReviewModelOverride").is_none());
        assert_eq!(settings["modelCatalog"], json!({ "models": [] }));
    }

    #[test]
    fn model_change_counts_split_added_and_updated() {
        let models = sample_models();
        let old = vec!["alpha-model".to_string(), "retired-model".to_string()];
        assert_eq!(count_model_changes(&old, &models), (1, 1));
    }

    #[test]
    fn file_clients_cover_every_direct_route_tab() {
        for cli_key in [
            "opencode",
            "openclaw",
            "pi",
            "oh_my_pi",
            "omo_native",
            "hermes",
            "dsh",
            "zcode",
            "workbuddy",
            "codebuddy",
        ] {
            assert!(
                file_cli(cli_key).is_some(),
                "{cli_key} must map to a file CLI"
            );
        }
        assert!(normalize_cli_key("unknown").is_err());
    }

    fn sample_provider_ref() -> PluginProviderRef {
        PluginProviderRef {
            plugin_spec: "@acme/plugin".to_string(),
            provider_id: "demo".to_string(),
            account_key: None,
            account_strategy: PluginAccountStrategy::AutoRotate,
        }
    }

    #[test]
    fn takeover_records_load_as_plugin_providers() {
        use crate::coding::proxy_gateway::types::GatewayCliKey;

        let profiles = sample_profiles();
        for (cli_key, gateway_key) in [
            ("claudecode", GatewayCliKey::Claude),
            ("codex", GatewayCliKey::Codex),
            ("kimi", GatewayCliKey::Kimi),
            ("geminicli", GatewayCliKey::Gemini),
        ] {
            let settings = takeover_settings(
                cli_key,
                "http://127.0.0.1:37123/plugin/demo",
                "http://127.0.0.1:37123/plugin/demo/v1",
                &profiles,
                AiProtocol::OpenAiChat,
                PLUGIN_API_KEY,
            )
            .expect("takeover settings");
            let mut record = takeover_record(
                "Demo",
                &sample_provider_ref(),
                AiProtocol::OpenAiChat,
                settings,
            );
            record["id"] = json!("plugin-demo");

            let provider = crate::coding::proxy_gateway::provider_from_record_for_test(
                gateway_key,
                record.clone(),
            )
            .expect("record parses")
            .expect("plugin record is enabled");
            let plugin = provider
                .plugin_provider
                .as_ref()
                .unwrap_or_else(|| panic!("{cli_key} must load as a plugin provider"));
            assert_eq!(plugin.provider_id, "demo");
            assert_eq!(provider.target_protocol, AiProtocol::OpenAiChat);

            let settings: Value =
                serde_json::from_str(record["settings_config"].as_str().unwrap()).unwrap();
            match cli_key {
                "claudecode" => assert_eq!(settings["env"]["ANTHROPIC_MODEL"], "alpha-model"),
                "codex" | "kimi" => {
                    let catalog = settings["modelCatalog"]["models"].as_array().unwrap();
                    assert_eq!(catalog.len(), 2, "{cli_key} keeps every selected model");
                }
                "geminicli" => assert_eq!(settings["env"]["GEMINI_MODEL"], "alpha-model"),
                _ => {}
            }
        }
    }

    #[test]
    fn opencode_provider_write_preserves_other_providers_and_unknown_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("opencode.json");
        std::fs::write(
            &path,
            r#"{
                "$schema": "https://opencode.ai/config.json",
                "unknownSection": { "keep": true },
                "provider": {
                    "keep": {
                        "npm": "@ai-sdk/openai-compatible",
                        "options": { "baseURL": "https://keep.test/v1", "apiKey": "sk-keep" },
                        "models": { "keep-model": { "name": "Keep Model" } }
                    }
                }
            }"#,
        )
        .unwrap();

        crate::coding::open_code::commands::upsert_opencode_provider_at(
            &path,
            "plugin-demo",
            json!({
                "name": "Demo",
                "npm": "@ai-sdk/openai-compatible",
                "options": {
                    "baseURL": "http://127.0.0.1:37123/plugin/demo/v1",
                    "apiKey": PLUGIN_API_KEY,
                },
                "models": opencode_model_map(&sample_profiles()),
            }),
        )
        .expect("write OpenCode config");

        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["unknownSection"]["keep"], true);
        assert_eq!(
            after["provider"]["keep"]["options"]["baseURL"],
            "https://keep.test/v1"
        );
        assert_eq!(
            after["provider"]["plugin-demo"]["options"]["baseURL"],
            "http://127.0.0.1:37123/plugin/demo/v1"
        );
        assert!(after["provider"]["plugin-demo"]["models"]["alpha-model"].is_object());
    }

    #[test]
    fn pi_provider_write_preserves_other_providers_and_unknown_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{
                "unknownTopLevel": 7,
                "providers": {
                    "keep": {
                        "api": "openai-completions",
                        "baseUrl": "https://keep.test/v1",
                        "apiKey": "sk-keep",
                        "models": [{ "id": "keep-model" }]
                    }
                }
            }"#,
        )
        .unwrap();

        crate::coding::pi::commands::upsert_pi_models_provider_at(
            &path,
            "plugin-demo",
            json!({
                "api": "openai-completions",
                "baseUrl": "http://127.0.0.1:37123/plugin/demo/v1",
                "apiKey": PLUGIN_API_KEY,
                "models": pi_model_entries(&sample_profiles()),
            }),
        )
        .expect("write Pi models");

        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["unknownTopLevel"], 7);
        assert_eq!(after["providers"]["keep"]["apiKey"], "sk-keep");
        assert_eq!(
            after["providers"]["plugin-demo"]["baseUrl"],
            "http://127.0.0.1:37123/plugin/demo/v1"
        );
        assert_eq!(
            after["providers"]["plugin-demo"]["models"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn hermes_provider_write_preserves_other_sections_and_providers() {
        let app = tauri::test::mock_app();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.yaml");
        std::fs::write(
            &path,
            "model: keep-model\n# user comment\ncustom_providers:\n  - name: keep\n    display_name: Keep\n    api_mode: openai\n    base_url: https://keep.test/v1\n    api_key: sk-keep\n    models:\n      keep-model: {}\nother_section:\n  keep: true\n",
        )
        .unwrap();

        crate::coding::hermes::commands::upsert_hermes_models_provider_at(
            app.handle(),
            &path,
            "plugin-demo",
            json!({
                "display_name": "Demo",
                "api_mode": "openai",
                "base_url": "http://127.0.0.1:37123/plugin/demo/v1",
                "api_key": PLUGIN_API_KEY,
                "models": hermes_model_map(&sample_profiles()),
            }),
        )
        .expect("write Hermes config");

        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("# user comment"), "comments must survive");
        assert!(after.contains("other_section:"));
        let parsed: serde_yaml::Value = serde_yaml::from_str(&after).unwrap();
        let parsed: Value = serde_json::to_value(parsed).unwrap();
        let providers = parsed["custom_providers"].as_array().unwrap();
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[0]["name"], "keep");
        assert_eq!(providers[1]["name"], "plugin-demo");
        assert_eq!(providers[1]["api_key"], PLUGIN_API_KEY);
        assert!(providers[1]["models"]["alpha-model"].is_object());
    }

    #[test]
    fn workbuddy_models_write_preserves_other_entries_and_top_level_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::write(
            root.join("models.json"),
            r#"{
                "version": 2,
                "models": [
                    {
                        "id": "keep-model",
                        "url": "https://keep.test/v1/chat/completions",
                        "apiKey": "sk-keep"
                    }
                ]
            }"#,
        )
        .unwrap();

        let mut document = ModelsDocument::load(root).expect("load models.json");
        apply_workbuddy_models(
            &mut document,
            "http://127.0.0.1:37123/plugin/demo/v1",
            &sample_profiles(),
            PLUGIN_API_KEY,
        );
        document.save(root).expect("save models.json");

        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("models.json")).unwrap())
                .unwrap();
        assert_eq!(after["version"], 2);
        let models = after["models"].as_array().unwrap();
        assert!(models.iter().any(|entry| entry["id"] == "keep-model"));
        let plugin_entry = models
            .iter()
            .find(|entry| entry["id"] == "alpha-model")
            .expect("plugin model entry");
        assert_eq!(plugin_entry["apiKey"], PLUGIN_API_KEY);
        let url = plugin_entry["url"].as_str().unwrap();
        assert!(
            url.contains("/plugin/demo/v1"),
            "endpoint must point at the plugin route: {url}"
        );
    }

    #[test]
    fn pi_model_sync_updates_models_and_keeps_custom_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("models.json");
        std::fs::write(
            &path,
            r#"{
                "providers": {
                    "plugin-demo": {
                        "api": "openai-completions",
                        "baseUrl": "http://127.0.0.1:37123/plugin/demo/v1",
                        "apiKey": "ai-toolbox-plugin",
                        "displayName": "User Rename",
                        "customFlag": true,
                        "models": [{ "id": "old-model" }]
                    }
                }
            }"#,
        )
        .unwrap();

        let mut entry =
            crate::coding::pi::commands::read_pi_models_provider_at(&path, "plugin-demo")
                .unwrap()
                .expect("provider entry");
        let old = model_ids_from_value(entry.get("models").unwrap());
        assert_eq!(old, vec!["old-model".to_string()]);
        patch_entry_models(FileCli::Pi, &mut entry, &sample_profiles());
        crate::coding::pi::commands::upsert_pi_models_provider_at(&path, "plugin-demo", entry)
            .unwrap();

        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let provider = &after["providers"]["plugin-demo"];
        assert_eq!(provider["displayName"], "User Rename");
        assert_eq!(provider["customFlag"], true);
        assert_eq!(provider["models"].as_array().unwrap().len(), 2);
        let (added, updated) = count_model_changes(&old, &sample_models());
        assert_eq!((added, updated), (2, 0));
    }

    fn model_info(model_id: &str) -> Vec<PluginModelInfo> {
        vec![PluginModelInfo {
            id: model_id.to_string(),
            name: String::new(),
            ..PluginModelInfo::default()
        }]
    }

    fn profiles_for(model_id: &str, npms: &[&str]) -> Vec<ResolvedCliModelProfile> {
        resolve_cli_model_profiles(None, &model_info(model_id), None, npms)
    }

    #[test]
    fn preset_attributes_fill_every_file_cli_model() {
        let model_id = "claude-sonnet-5-5";
        let profiles = profiles_for(model_id, OPENAI_COMPATIBLE_PRESET_NPMS);
        assert!(
            profiles[0].matched_preset,
            "the bundled preset should match"
        );

        // OpenCode: full capability set + npm-normalised variants.
        let opencode = opencode_model_map(&profiles);
        let entry = &opencode[model_id];
        assert_eq!(entry["name"], "Claude Sonnet 5.5");
        assert_eq!(
            entry["limit"],
            json!({ "context": 1_000_000, "output": 128_000 })
        );
        assert_eq!(
            entry["modalities"],
            json!({ "input": ["text", "image", "pdf"], "output": ["text"] })
        );
        assert_eq!(entry["reasoning"], true);
        assert_eq!(entry["tool_call"], true);
        assert_eq!(entry["attachment"], true);
        assert_eq!(entry["temperature"], false);
        assert_eq!(entry["variants"]["high"]["effort"], "high");
        assert!(
            entry["variants"]["high"].get("thinkingConfig").is_none(),
            "Anthropic variants carry `effort`, not `thinkingConfig`"
        );

        // OpenClaw keeps the full preset modality list.
        let openclaw = openclaw_model_entries(&profiles);
        assert_eq!(openclaw[0]["contextWindow"], 1_000_000);
        assert_eq!(openclaw[0]["maxTokens"], 128_000);
        assert_eq!(openclaw[0]["reasoning"], true);
        assert_eq!(openclaw[0]["input"], json!(["text", "image", "pdf"]));

        // Pi / OMO Native: input filtered to text/image and a thinking map.
        let pi = pi_model_entries(&profiles);
        assert_eq!(pi[0]["input"], json!(["text", "image"]));
        assert_eq!(pi[0]["contextWindow"], 1_000_000);
        assert_eq!(pi[0]["maxTokens"], 128_000);
        assert_eq!(pi[0]["reasoning"], true);
        assert_eq!(
            pi[0]["thinkingLevelMap"],
            json!({
                "low": "low",
                "medium": "medium",
                "high": "high",
                "xhigh": "xhigh",
                "max": "max",
            })
        );

        // OMP expresses thinking as `{ mode, efforts, defaultLevel }`.
        let omp = omp_model_entries(&profiles);
        assert_eq!(
            omp[0]["thinking"],
            json!({
                "mode": "effort",
                "efforts": ["low", "medium", "high", "xhigh", "max"],
                "defaultLevel": "high",
            })
        );
        assert!(omp[0].get("thinkingLevelMap").is_none());

        // DSH keeps only its whitelisted fields and never writes `null` efforts.
        let dsh = dsh_model_entries(&profiles);
        assert_eq!(
            dsh[0]["reasoningEfforts"],
            json!({
                "low": "low",
                "medium": "medium",
                "high": "high",
                "xhigh": "xhigh",
                "max": "max",
            })
        );
        assert!(dsh[0].get("input").is_none());
        assert!(dsh[0].get("cost").is_none());

        // Hermes keys models by id and only adds reasoning when supported.
        let hermes = hermes_model_map(&profiles);
        assert_eq!(hermes[model_id]["name"], "Claude Sonnet 5.5");
        assert_eq!(hermes[model_id]["context_length"], 1_000_000);
        assert_eq!(hermes[model_id]["max_tokens"], 128_000);
        assert_eq!(hermes[model_id]["reasoning"], true);

        // Agent CLI records carry both limits and both capability flags.
        let agent_records = agent_models_from_plugin(None, &model_info(model_id), None);
        assert_eq!(agent_records[0].name, "Claude Sonnet 5.5");
        assert_eq!(agent_records[0].max_context_tokens, Some(1_000_000));
        assert_eq!(agent_records[0].max_output_tokens, Some(128_000));
        assert!(agent_records[0].supports_images);
        assert!(agent_records[0].supports_thinking);
    }

    #[test]
    fn workbuddy_preset_fields_skip_number_and_boolean_mismatches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let profiles = profiles_for("claude-sonnet-5-5", OPENAI_COMPATIBLE_PRESET_NPMS);
        let mut document = ModelsDocument::load(dir.path()).expect("empty models document");
        apply_workbuddy_models(
            &mut document,
            "http://127.0.0.1:37123/plugin/demo/v1",
            &profiles,
            PLUGIN_API_KEY,
        );
        document.save(dir.path()).expect("save models.json");

        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("models.json")).unwrap())
                .unwrap();
        let entry = after["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == "claude-sonnet-5-5")
            .expect("plugin model entry");
        assert_eq!(entry["maxInputTokens"], 1_000_000);
        assert_eq!(entry["maxOutputTokens"], 128_000);
        assert_eq!(entry["supportsToolCall"], true);
        assert_eq!(entry["supportsImages"], true);
        assert_eq!(entry["supportsReasoning"], true);
        assert_eq!(
            entry["reasoning"]["supportedEfforts"],
            json!(["low", "medium", "high", "xhigh", "max"])
        );
        assert!(
            entry.get("temperature").is_none(),
            "models.json temperature is numeric; the preset boolean must not be copied"
        );
        assert!(entry.pointer("/reasoning/canDisableThinking").is_none());
        assert!(entry.pointer("/reasoning/defaultEffort").is_none());
    }

    #[test]
    fn codex_and_grok_preset_fields_respect_their_schemas() {
        // Codex drops pdf/video modalities but keeps text/image/audio.
        let codex_profiles = profiles_for("gemini-2.5-flash", CODEX_PRESET_NPMS);
        let codex = codex_catalog_entry(&codex_profiles[0]);
        assert_eq!(codex["model"], "gemini-2.5-flash");
        assert_eq!(
            codex["modalities"]["input"],
            json!(["text", "image", "audio"])
        );
        assert_eq!(codex["modalities"]["output"], json!(["text"]));
        assert_eq!(codex["supportsImage"], true);
        assert_eq!(codex["attachment"], true);

        let claude_codex =
            codex_catalog_entry(&profiles_for("claude-sonnet-5-5", CODEX_PRESET_NPMS)[0]);
        assert_eq!(
            claude_codex["reasoningLevels"],
            json!(["low", "medium", "high", "xhigh", "max"])
        );
        assert_eq!(claude_codex["defaultReasoningLevel"], "high");

        // Grok maps `max` efforts to `xhigh` and never writes an output cap.
        let grok = grok_catalog_entry(
            &profiles_for("deepseek-v4.1-flash", GROK_PRESET_NPMS)[0],
            Some("http://127.0.0.1:37123/plugin/demo/v1"),
        );
        assert_eq!(grok["key"], "deepseek-v4.1-flash");
        assert_eq!(grok["baseUrl"], "http://127.0.0.1:37123/plugin/demo/v1");
        assert_eq!(grok["contextWindow"], 1_000_000);
        assert_eq!(grok["attachment"], true);
        assert_eq!(grok["supportsImage"], true);
        assert_eq!(grok["supportsReasoningEffort"], true);
        assert_eq!(grok["reasoningEfforts"], json!(["low", "high", "xhigh"]));
        assert_eq!(grok["reasoningEffort"], "high");
        assert!(
            grok.get("maxCompletionTokens").is_none(),
            "Grok must not cap responses from the preset output limit"
        );

        // ZCode writes context/max-output/modality flags but not tool support.
        let zcode_rows = zcode_model_rows(&profiles_for("claude-sonnet-5-5", ZCODE_PRESET_NPMS));
        let row = &zcode_rows[0];
        assert_eq!(row.model_id, "claude-sonnet-5-5");
        assert_eq!(row.display_name.as_deref(), Some("Claude Sonnet 5.5"));
        let properties = row.properties.as_ref().expect("zcode properties");
        assert_eq!(properties.context_window, Some(1_000_000));
        let input_format = properties.input_format.as_ref().expect("input format");
        assert_eq!(input_format.supports_text, Some(true));
        assert_eq!(input_format.supports_image, Some(true));
        assert_eq!(input_format.supports_pdf, Some(true));
        assert_eq!(input_format.supports_video, None);
        assert_eq!(input_format.supports_audio, None);
        assert_eq!(properties.supports_tool_call, None);
        let option_specs = row.option_specs.as_ref().expect("option specs");
        assert_eq!(
            option_specs
                .max_output_tokens
                .as_ref()
                .and_then(|spec| spec.max),
            Some(128_000)
        );

        // Kimi capabilities come from modalities + tool/reasoning flags.
        let kimi = kimi_catalog_entry(
            &profiles_for("claude-sonnet-5-5", OPENAI_COMPATIBLE_PRESET_NPMS)[0],
        );
        assert_eq!(kimi["key"], "claude-sonnet-5-5");
        assert_eq!(kimi["model"], "claude-sonnet-5-5");
        assert_eq!(kimi["provider"], "plugin");
        assert_eq!(kimi["maxContextSize"], 1_000_000);
        assert_eq!(kimi["maxOutputSize"], 128_000);
        assert_eq!(
            kimi["capabilities"],
            json!(["image_in", "tool_use", "thinking"])
        );
    }

    #[test]
    fn codex_catalog_default_reasoning_level_skips_persistent_mode() {
        let mut variants = Map::new();
        variants.insert("low".to_string(), json!({}));
        variants.insert("persistent".to_string(), json!({}));
        let profile = ResolvedCliModelProfile {
            id: "persistent-model".to_string(),
            name: "Persistent Model".to_string(),
            reasoning: Some(true),
            variants: Some(variants),
            ..Default::default()
        };

        let entry = codex_catalog_entry(&profile);
        assert_eq!(entry["reasoningLevels"], json!(["low", "persistent"]));
        assert_eq!(
            entry["defaultReasoningLevel"], "low",
            "persistent must not win the implicit default just by sorting last"
        );

        let mut variants = Map::new();
        variants.insert("persistent".to_string(), json!({}));
        let profile = ResolvedCliModelProfile {
            id: "persistent-only".to_string(),
            name: "Persistent Only".to_string(),
            reasoning: Some(true),
            variants: Some(variants),
            ..Default::default()
        };

        let entry = codex_catalog_entry(&profile);
        assert_eq!(entry["reasoningLevels"], json!(["persistent"]));
        assert_eq!(
            entry["defaultReasoningLevel"], "persistent",
            "a sole persistent level is the only possible default"
        );
    }

    #[test]
    fn model_router_card_overrides_preset_and_keeps_the_model_id_case() {
        let route: PluginModelRouteRecord = serde_json::from_value(json!({
            "id": "route-1",
            "modelId": "Claude-Sonnet-5-5",
            "displayName": "Team Claude",
            "enabled": true,
            "modelCard": {
                "contextLimit": 200_000,
                "maxOutputTokens": 8_192,
                "toolCall": false,
                "vision": true,
                "reasoning": false,
                "temperature": true,
                "inputModalities": ["text"],
                "outputModalities": []
            }
        }))
        .expect("route record");
        let profiles = resolve_cli_model_profiles(
            None,
            &model_info("Claude-Sonnet-5-5"),
            Some(&[route]),
            OPENAI_COMPATIBLE_PRESET_NPMS,
        );
        let profile = &profiles[0];
        assert_eq!(profile.id, "Claude-Sonnet-5-5", "id casing must survive");
        assert_eq!(profile.name, "Team Claude", "route display name wins");
        assert_eq!(profile.context_limit, Some(200_000));
        assert_eq!(profile.output_limit, Some(8_192));
        assert_eq!(
            profile.input_modalities,
            vec!["text".to_string(), "image".to_string()],
            "card vision injects image input"
        );
        assert_eq!(profile.reasoning, Some(false));
        assert_eq!(profile.tool_call, Some(false));
        assert_eq!(profile.temperature, Some(true));
        assert_eq!(
            profile.attachment,
            Some(true),
            "attachment always comes from the preset"
        );
        assert!(profile.variants.is_some());

        let entry = &opencode_model_map(&profiles)["Claude-Sonnet-5-5"];
        assert_eq!(
            entry["limit"],
            json!({ "context": 200_000, "output": 8_192 })
        );
        assert_eq!(entry["reasoning"], false);
        assert_eq!(entry["tool_call"], false);
        assert_eq!(entry["temperature"], true);
        assert_eq!(entry["modalities"]["input"], json!(["text", "image"]));
        assert_eq!(entry["variants"]["high"]["effort"], "high");

        // An untouched (default) card must fall back to the preset booleans.
        let empty_route: PluginModelRouteRecord = serde_json::from_value(json!({
            "id": "route-2",
            "modelId": "Claude-Sonnet-5-5",
            "displayName": "Friendly Alias",
            "enabled": true
        }))
        .expect("empty-card route record");
        let profiles = resolve_cli_model_profiles(
            None,
            &model_info("Claude-Sonnet-5-5"),
            Some(&[empty_route]),
            OPENAI_COMPATIBLE_PRESET_NPMS,
        );
        let profile = &profiles[0];
        assert_eq!(profile.name, "Friendly Alias");
        assert_eq!(profile.context_limit, Some(1_000_000));
        assert_eq!(profile.output_limit, Some(128_000));
        assert_eq!(profile.reasoning, Some(true));
        assert_eq!(profile.tool_call, Some(true));
        assert_eq!(profile.attachment, Some(true));
    }

    fn seed_model_pricing(
        db: &SqliteDbState,
        model_id: &str,
        input: &str,
        output: &str,
        cache_read: &str,
        cache_write: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO model_pricing (
                    model_id, display_name, input_cost_per_million, output_cost_per_million,
                    cache_read_cost_per_million, cache_creation_cost_per_million
                ) VALUES (?1, ?1, ?2, ?3, ?4, ?5)
                ON CONFLICT(model_id) DO UPDATE SET
                    input_cost_per_million = excluded.input_cost_per_million,
                    output_cost_per_million = excluded.output_cost_per_million,
                    cache_read_cost_per_million = excluded.cache_read_cost_per_million,
                    cache_creation_cost_per_million = excluded.cache_creation_cost_per_million",
                rusqlite::params![model_id, input, output, cache_read, cache_write],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("seed model pricing");
    }

    #[test]
    fn model_pricing_table_fills_pi_omp_omo_native_and_openclaw_costs() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        seed_model_pricing(&db, "priced-plugin-model", "1.5", "6", "0.15", "1.875");
        seed_model_pricing(&db, "route-priced-model", "2.0", "8", "0.2", "2.5");

        // Old databases may still carry a card-level `cost` block. It must be
        // ignored: the gateway pricing table is the only price source.
        let route: PluginModelRouteRecord = serde_json::from_value(json!({
            "id": "route-priced",
            "modelId": "route-priced-model",
            "enabled": true,
            "modelCard": {
                "cost": { "input": 99.0, "output": 99.0 }
            }
        }))
        .expect("route record with legacy cost");

        // One plain plugin/custom-channel model and one model-router model:
        // both take their prices from the table.
        let models = vec![
            PluginModelInfo {
                id: "priced-plugin-model".to_string(),
                ..PluginModelInfo::default()
            },
            PluginModelInfo {
                id: "route-priced-model".to_string(),
                ..PluginModelInfo::default()
            },
        ];
        let profiles = resolve_cli_model_profiles(
            Some(&db),
            &models,
            Some(&[route]),
            OPENAI_COMPATIBLE_PRESET_NPMS,
        );
        assert_eq!(
            profiles[0].cost,
            Some(PresetModelCost {
                input: Some(1.5),
                output: Some(6.0),
                cache_read: Some(0.15),
                cache_write: Some(1.875),
            })
        );
        assert_eq!(
            profiles[1].cost,
            Some(PresetModelCost {
                input: Some(2.0),
                output: Some(8.0),
                cache_read: Some(0.2),
                cache_write: Some(2.5),
            }),
            "the table price wins over the legacy card cost"
        );

        let expected_plugin_cost = json!({
            "input": 1.5,
            "output": 6.0,
            "cacheRead": 0.15,
            "cacheWrite": 1.875,
        });
        let expected_route_cost = json!({
            "input": 2.0,
            "output": 8.0,
            "cacheRead": 0.2,
            "cacheWrite": 2.5,
        });
        for entries in [
            pi_model_entries(&profiles),
            omp_model_entries(&profiles),
            openclaw_model_entries(&profiles),
        ] {
            assert_eq!(entries[0]["cost"], expected_plugin_cost);
            assert_eq!(entries[1]["cost"], expected_route_cost);
        }
    }

    #[test]
    fn pi_cost_value_fills_missing_cache_rates_with_zero() {
        let missing_cache_write = PresetModelCost {
            input: Some(1.5),
            output: Some(6.0),
            cache_read: Some(0.15),
            cache_write: None,
        };
        assert_eq!(
            pi_cost_value_from_preset(&missing_cache_write),
            Some(json!({
                "input": 1.5,
                "output": 6.0,
                "cacheRead": 0.15,
                "cacheWrite": 0,
            }))
        );

        let missing_cache_read = PresetModelCost {
            input: Some(2.0),
            output: Some(8.0),
            cache_read: None,
            cache_write: Some(2.5),
        };
        assert_eq!(
            pi_cost_value_from_preset(&missing_cache_read),
            Some(json!({
                "input": 2.0,
                "output": 8.0,
                "cacheRead": 0,
                "cacheWrite": 2.5,
            }))
        );

        assert_eq!(
            pi_cost_value_from_preset(&PresetModelCost::default()),
            None
        );
    }

    #[test]
    fn pi_family_model_entries_emit_complete_cost_when_cache_rate_is_missing() {
        let profiles = vec![ResolvedCliModelProfile {
            id: "demo-model".to_string(),
            name: "Demo".to_string(),
            cost: Some(PresetModelCost {
                input: Some(1.5),
                output: Some(6.0),
                cache_read: None,
                cache_write: None,
            }),
            ..ResolvedCliModelProfile::default()
        }];
        let expected = json!({
            "input": 1.5,
            "output": 6.0,
            "cacheRead": 0,
            "cacheWrite": 0,
        });
        assert_eq!(pi_model_entries(&profiles)[0]["cost"], expected);
        assert_eq!(omp_model_entries(&profiles)[0]["cost"], expected);
        assert_eq!(openclaw_model_entries(&profiles)[0]["cost"], expected);
    }

    #[test]
    fn route_card_reasoning_efforts_replace_preset_variants_for_every_cli() {
        let route: PluginModelRouteRecord = serde_json::from_value(json!({
            "id": "route-efforts",
            "modelId": "gemini-4-neon",
            "enabled": true,
            "modelCard": {
                "reasoningEfforts": ["low", "high", "max"]
            }
        }))
        .expect("route record with reasoning efforts");
        let profiles = resolve_cli_model_profiles(
            None,
            &model_info("gemini-4-neon"),
            Some(&[route]),
            OPENAI_COMPATIBLE_PRESET_NPMS,
        );
        let profile = &profiles[0];

        // Declaring levels implies reasoning support even when the card's
        // boolean stays at its default.
        assert_eq!(profile.reasoning, Some(true));
        let variants = profile.variants.as_ref().expect("synthesized variants");
        assert_eq!(variants.len(), 3, "only the selected levels survive");
        assert_eq!(
            variants["high"]["thinkingConfig"]["thinkingLevel"], "high",
            "a preset variant with the same key is reused verbatim"
        );
        assert_eq!(variants["max"]["reasoningEffort"], "max");

        // OpenCode: all levels, with thinkingConfig converted for the
        // OpenAI-compatible plugin npm.
        let opencode = opencode_model_map(&profiles);
        let entry = &opencode["gemini-4-neon"];
        let variants = entry["variants"].as_object().expect("opencode variants");
        assert_eq!(variants.len(), 3);
        assert_eq!(variants["high"]["reasoningEffort"], "high");
        assert!(variants["high"].get("thinkingConfig").is_none());
        assert_eq!(variants["max"]["reasoningEffort"], "max");

        // Codex catalog: reasoningLevels / defaultReasoningLevel.
        let codex = codex_catalog_entry(profile);
        assert_eq!(codex["reasoningLevels"], json!(["low", "high", "max"]));
        assert_eq!(codex["defaultReasoningLevel"], "high");

        // Grok folds `max` onto `xhigh` and keeps the canonical order.
        let grok = grok_catalog_entry(profile, None);
        assert_eq!(grok["reasoningEfforts"], json!(["low", "high", "xhigh"]));
        assert_eq!(grok["reasoningEffort"], "high");

        // DSH/Pi: the level map carries exactly the selected levels.
        let dsh = dsh_model_entries(&profiles);
        assert_eq!(
            dsh[0]["reasoningEfforts"],
            json!({ "low": "low", "high": "high", "max": "max" })
        );

        // OMP: one `thinking` block with the supported efforts.
        let omp = omp_model_entries(&profiles);
        assert_eq!(
            omp[0]["thinking"],
            json!({
                "mode": "effort",
                "efforts": ["low", "high", "max"],
                "defaultLevel": "high"
            })
        );
    }

    #[test]
    fn opencode_variants_follow_the_provider_npm_and_limits_stay_paired() {
        let profiles = profiles_for("gemini-2.5-flash", OPENAI_COMPATIBLE_PRESET_NPMS);
        let entry = &opencode_model_map(&profiles)["gemini-2.5-flash"];
        let variants = entry["variants"].as_object().expect("variants");
        assert_eq!(variants["no-thinking"]["reasoningEffort"], "none");
        assert!(
            variants["no-thinking"].get("thinkingConfig").is_none(),
            "derivable thinking levels become reasoningEffort"
        );
        assert!(
            variants["auto"].get("thinkingConfig").is_some(),
            "dynamic thinking has no effort equivalent and stays untouched"
        );
        assert!(variants["auto"].get("reasoningEffort").is_none());
        assert_eq!(
            entry["limit"],
            json!({ "context": 1_048_576, "output": 65_536 })
        );

        // A preset without limits never produces half a `limit` object, and an
        // unmatched model keeps the OpenAI-compatible fetch defaults.
        let nano = profiles_for("gpt-5.4-nano", OPENAI_COMPATIBLE_PRESET_NPMS);
        let entry = &opencode_model_map(&nano)["gpt-5.4-nano"];
        assert!(entry.get("limit").is_none());
        assert!(entry.get("modalities").is_none());
        assert_eq!(entry["reasoning"], true);
        assert_eq!(entry["tool_call"], true);
        assert_eq!(entry["options"]["store"], false);

        let unknown = profiles_for("not-a-preset-model", OPENAI_COMPATIBLE_PRESET_NPMS);
        let entry = &opencode_model_map(&unknown)["not-a-preset-model"];
        assert_eq!(
            entry["modalities"],
            json!({ "input": ["text"], "output": ["text"] })
        );
        assert_eq!(entry["reasoning"], true);
        assert_eq!(entry["tool_call"], true);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn syncing_an_opencode_provider_restores_preset_capabilities() {
        use crate::host::Manager;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let config_path = dir.path().join("opencode.json");
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Common),
                "common",
                &json!({ "config_path": config_path.to_string_lossy() }),
            )
        })
        .expect("point OpenCode at the temp config");
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        install_model_router_route(&db, "Claude-Sonnet-5-5");

        crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            model_router_add_input("opencode"),
        ))
        .expect("add model router provider");

        let read_config = |path: &std::path::Path| -> Value {
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).expect("config json")
        };
        let config = read_config(&config_path);
        let added = &config["provider"]["plugin-model-router"]["models"]["Claude-Sonnet-5-5"];
        assert_eq!(added["limit"]["context"], 1_000_000);
        assert_eq!(added["limit"]["output"], 128_000);

        // Simulate an entry written before capabilities were filled.
        let mut config = config;
        config["provider"]["plugin-model-router"]["models"]["Claude-Sonnet-5-5"] =
            json!({ "name": "Claude Sonnet 5.5" });
        std::fs::write(&config_path, serde_json::to_string_pretty(&config).unwrap()).unwrap();

        crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            "opencode".to_string(),
            "plugin-model-router".to_string(),
            "model-router".to_string(),
        ))
        .expect("sync model router provider");

        let config = read_config(&config_path);
        let models = config["provider"]["plugin-model-router"]["models"]
            .as_object()
            .expect("model map");
        let synced = &models["Claude-Sonnet-5-5"];
        assert_eq!(
            synced["limit"],
            json!({ "context": 1_000_000, "output": 128_000 }),
            "sync backfills the limits"
        );
        assert_eq!(synced["reasoning"], true);
        assert_eq!(synced["tool_call"], true);
        assert_eq!(synced["attachment"], true);
        assert_eq!(synced["temperature"], false);
        assert_eq!(synced["variants"]["high"]["effort"], "high");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn syncing_a_codex_provider_restores_preset_catalog_capabilities() {
        use crate::host::Manager;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        install_model_router_route(&db, "Claude-Sonnet-5-5");

        crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            model_router_add_input("codex"),
        ))
        .expect("add model router provider");

        let row = db
            .with_conn(|conn| {
                db_get(
                    conn,
                    DbTable::CliProvider(Cli::Codex),
                    "plugin-model-router",
                )
            })
            .expect("read codex provider")
            .expect("codex provider row");
        let mut settings: Value =
            serde_json::from_str(row["settings_config"].as_str().unwrap()).unwrap();
        let added = &settings["modelCatalog"]["models"][0];
        assert_eq!(added["model"], "Claude-Sonnet-5-5");
        assert_eq!(added["contextWindow"], 1_000_000);
        assert_eq!(added["modalities"]["input"], json!(["text", "image"]));

        // Simulate a catalog row that lost its capabilities.
        settings["modelCatalog"] = json!({
            "models": [{ "model": "Claude-Sonnet-5-5", "displayName": "Claude Sonnet 5.5" }]
        });
        let mut data = row.clone();
        data["settings_config"] = json!(serde_json::to_string(&settings).unwrap());
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::CliProvider(Cli::Codex),
                "plugin-model-router",
                &data,
            )
        })
        .expect("write stripped codex provider");

        crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            "codex".to_string(),
            "plugin-model-router".to_string(),
            "model-router".to_string(),
        ))
        .expect("sync codex provider");

        let row = db
            .with_conn(|conn| {
                db_get(
                    conn,
                    DbTable::CliProvider(Cli::Codex),
                    "plugin-model-router",
                )
            })
            .expect("read codex provider")
            .expect("codex provider row");
        let settings: Value =
            serde_json::from_str(row["settings_config"].as_str().unwrap()).unwrap();
        let synced = &settings["modelCatalog"]["models"][0];
        assert_eq!(synced["model"], "Claude-Sonnet-5-5");
        assert_eq!(synced["contextWindow"], 1_000_000);
        assert_eq!(synced["modalities"]["input"], json!(["text", "image"]));
        assert_eq!(synced["supportsImage"], true);
        assert_eq!(synced["attachment"], true);
        assert_eq!(
            synced["reasoningLevels"],
            json!(["low", "medium", "high", "xhigh", "max"])
        );
        assert_eq!(synced["defaultReasoningLevel"], "high");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn syncing_an_agent_cli_provider_backfills_preset_capabilities() {
        use crate::host::Manager;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        agent_store::set_builtin_agent_installed(&db, "antigravity_app", true)
            .expect("install built-in agent");
        install_model_router_route(&db, "Claude-Sonnet-5-5");

        crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            model_router_add_input("agent:antigravity_app"),
        ))
        .expect("add the router provider to an Agent CLI");

        let stored_model = |db: &SqliteDbState| {
            agent_store::list_agent_providers_in_scope(
                db,
                crate::plugins::agent_rt::store::ANTIGRAVITY_SHARED_PROVIDER_SCOPE,
            )
            .expect("list agent providers")
            .into_iter()
            .find(|provider| provider.plugin_provider_id.as_deref() == Some("model-router"))
            .and_then(|provider| {
                provider
                    .models
                    .into_iter()
                    .find(|model| model.id == "Claude-Sonnet-5-5")
            })
            .expect("stored preset model")
        };
        let model = stored_model(&db);
        assert_eq!(model.max_context_tokens, Some(1_000_000));
        assert_eq!(model.max_output_tokens, Some(128_000));
        assert!(model.supports_images);
        assert!(model.supports_thinking);

        crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            "agent:antigravity_app".to_string(),
            String::new(),
            "model-router".to_string(),
        ))
        .expect("sync the Agent CLI provider");

        let model = stored_model(&db);
        assert_eq!(model.max_context_tokens, Some(1_000_000));
        assert_eq!(model.max_output_tokens, Some(128_000));
        assert!(model.supports_images);
        assert!(model.supports_thinking);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn takeover_add_writes_selected_api_key_and_sync_preserves_it() {
        use crate::host::Manager;
        use crate::plugins::api_keys::store::create_api_key;
        use crate::plugins::api_keys::types::CreatePluginApiKeyInput;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        install_model_router_route(&db, "Claude-Sonnet-5-5");

        let (key, secret) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "CLI takeover key".to_string(),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .expect("create api key");

        let mut input = model_router_add_input("codex");
        input.api_key_id = Some(key.id.clone());
        crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            input,
        ))
        .expect("add codex provider");

        let codex_key = |db: &SqliteDbState| -> String {
            let row = db
                .with_conn(|conn| {
                    db_get(conn, DbTable::CliProvider(Cli::Codex), "plugin-model-router")
                })
                .expect("read codex provider")
                .expect("codex provider row");
            let settings: Value =
                serde_json::from_str(row["settings_config"].as_str().unwrap()).unwrap();
            settings["auth"]["OPENAI_API_KEY"]
                .as_str()
                .expect("codex auth key")
                .to_string()
        };
        assert_eq!(codex_key(&db), secret);

        crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            "codex".to_string(),
            "plugin-model-router".to_string(),
            "model-router".to_string(),
        ))
        .expect("sync codex provider");
        assert_eq!(codex_key(&db), secret, "sync must keep the real key");

        // Without api_key_id the historical placeholder is written.
        crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            model_router_add_input("claudecode"),
        ))
        .expect("add claude provider without key");
        let row = db
            .with_conn(|conn| {
                db_get(conn, DbTable::CliProvider(Cli::Claude), "plugin-model-router")
            })
            .expect("read claude provider")
            .expect("claude provider row");
        let settings: Value =
            serde_json::from_str(row["settings_config"].as_str().unwrap()).unwrap();
        assert_eq!(settings["env"]["ANTHROPIC_AUTH_TOKEN"], PLUGIN_API_KEY);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn agent_cli_add_writes_selected_api_key_and_sync_preserves_it() {
        use crate::host::Manager;
        use crate::plugins::api_keys::store::create_api_key;
        use crate::plugins::api_keys::types::CreatePluginApiKeyInput;

        let dir = tempfile::tempdir().expect("tempdir");
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(db.clone());
        app.manage(manager);
        app.manage(ProxyGatewayState::default());
        agent_store::set_builtin_agent_installed(&db, "antigravity_app", true)
            .expect("install built-in agent");
        install_model_router_route(&db, "Claude-Sonnet-5-5");

        let (key, secret) = create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Agent CLI key".to_string(),
                ..CreatePluginApiKeyInput::default()
            },
        )
        .expect("create api key");

        let mut input = model_router_add_input("agent:antigravity_app");
        input.api_key_id = Some(key.id.clone());
        let result = crate::host::async_runtime::block_on(plugins_add_provider_to_cli(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            input,
        ))
        .expect("add agent provider");
        assert_eq!(result.mode, "agent_cli");

        let stored_key = |db: &SqliteDbState| -> String {
            agent_store::list_agent_providers_in_scope(
                db,
                crate::plugins::agent_rt::store::ANTIGRAVITY_SHARED_PROVIDER_SCOPE,
            )
            .expect("list agent providers")
            .into_iter()
            .find(|provider| provider.plugin_provider_id.as_deref() == Some("model-router"))
            .expect("agent router provider")
            .api_key
        };
        assert_eq!(stored_key(&db), secret);

        crate::host::async_runtime::block_on(plugins_sync_cli_provider_models(
            app.handle().clone(),
            app.state::<SqliteDbState>(),
            app.state::<PluginManagerState>(),
            app.state::<ProxyGatewayState>(),
            "agent:antigravity_app".to_string(),
            String::new(),
            "model-router".to_string(),
        ))
        .expect("sync agent provider");
        assert_eq!(stored_key(&db), secret, "sync must keep the real key");
    }
}
