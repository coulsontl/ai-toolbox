use crate::coding::proxy_gateway::types::{
    normalize_pricing_model_source, normalize_service_tier, CodexChatReasoningMeta,
    CustomHeaderOverride, GatewayCliKey, GatewayProviderProfileReference, GatewayProxyMode,
    ModelRewriteRule, ModelServiceTierRule, ProviderGatewayMeta, ProviderPriorityEntry,
    ProxyGatewaySettings,
};
use crate::coding::proxy_gateway::{
    aggregate_naming::{
        build_aggregate_slug_table, split_model_at_site_slug, split_site_model_slug,
        AggregateNamingConfig, AggregateNamingMode, AggregateSlugEntry,
    },
    cli_proxy::manifest::CliProxyManifest,
    paths::ProxyGatewayPaths,
    provider_profiles::{
        find_gateway_profile_endpoint, is_supported_profile_tool,
        load_gateway_provider_profiles_for_runtime,
    },
    provider_protocol::{
        gateway_profile_tool_for_cli, json_bool_value, json_string_compat, json_value_string,
    },
    transformer::AiProtocol,
};
use crate::coding::{claude_code, claude_desktop, codex, gemini_cli, grok, kimi};
use crate::db::helpers::db_list;
use crate::db::schema::{
    Cli, DbTable, OrderDirection, OrderField, OrderSpec, ScopedTable, TableScope,
};
use crate::db::SqliteDbState;
use serde_json::Value;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SELECTION_MANIFEST_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct SelectionManifestCacheEntry {
    loaded_at: Instant,
    selection: Option<GatewayProviderSelection>,
}

fn selection_manifest_cache() -> &'static Mutex<HashMap<String, SelectionManifestCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, SelectionManifestCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UpstreamProvider {
    pub(crate) cli_key: GatewayCliKey,
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) base_url: String,
    pub(crate) api_key: String,
    pub(crate) target_protocol: AiProtocol,
    pub(crate) supports_websockets: Option<bool>,
    pub(crate) auth_strategy: ProviderAuthStrategy,
    pub(crate) is_full_url: bool,
    /// A protocol-specific request path override from a custom channel. When
    /// set, it replaces the default forwarded path for the target protocol.
    pub(crate) custom_path: Option<String>,
    pub(crate) sort_index: Option<i32>,
    pub(crate) meta: ProviderGatewayMeta,
    pub(crate) model_mapping: UpstreamModelMapping,
    /// Set when this provider's transport is delegated to the plugin host.
    pub(crate) plugin_provider: Option<crate::plugins::gateway_bridge::PluginProviderRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderAuthStrategy {
    Bearer,
    AnthropicApiKey,
    GoogleApiKey,
    GoogleOAuth,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UpstreamModelMapping {
    pub(crate) default_model: Option<String>,
    /// Codex provider-level auto-review model override from
    /// `settingsConfig.autoReviewModelOverride`. Used on failover guardian
    /// requests so each candidate channel owns its own review model.
    pub(crate) auto_review_model: Option<String>,
    /// Per-task auxiliary routes from `settingsConfig.auxiliaryModels`.
    /// Missing keys mean "automatic" and are intentionally absent, not stored
    /// as an `auto` value.
    pub(crate) auxiliary_models:
        std::collections::BTreeMap<String, super::compat::codex_aux_task::CodexAuxiliaryModelRoute>,
    /// Models named by the provider's native `[memories]` block. A request that
    /// already asks for one of them is treated as user-configured and is not
    /// auto-fallback-rewritten.
    pub(crate) native_memory_models: Vec<String>,
    pub(crate) haiku_model: Option<String>,
    pub(crate) sonnet_model: Option<String>,
    pub(crate) opus_model: Option<String>,
    pub(crate) fable_model: Option<String>,
    pub(crate) reasoning_model: Option<String>,
    /// User-defined exact rewrite rules from provider `data.meta.modelRewrites`
    /// (issue #321). Applied before every per-CLI mapping in every proxy mode.
    pub(crate) rewrite_rules: Vec<ModelRewriteRule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GatewayProviderSelection {
    pub(crate) mode: GatewayProxyMode,
    pub(crate) primary_provider_id: String,
    /// Aggregate mode only: the sites the user selected, in display order.
    /// Empty in single/failover mode, and ignored there.
    pub(crate) aggregate_provider_ids: Vec<String>,
    /// Aggregate mode only: the separator between site id and model name.
    pub(crate) aggregate_separator: String,
    /// Aggregate mode only: user aliases for selected sites.
    pub(crate) aggregate_aliases: std::collections::BTreeMap<String, String>,
    /// Aggregate mode only: template used by the Codex catalog and router.
    pub(crate) aggregate_naming: AggregateNamingMode,
    /// Aggregate mode only: bare model names promoted into the visible catalog.
    /// Unticked names stay addressable as hidden aliases unless an identical
    /// site slug already exists. Empty means "promote none; publish every bare
    /// model as addressable", matching the manifest.
    pub(crate) aggregate_subagent_exposed_models: Vec<String>,
    /// Aggregate mode only: slug table persisted at engage time. Empty when the
    /// manifest predates it, in which case routing rebuilds the table from the
    /// live candidates (`aggregate_provider_ids` + `aggregate_naming`).
    pub(crate) aggregate_slug_table: Vec<AggregateSlugEntry>,
    /// Aggregate mode only: whether a failed request may be retried on another
    /// selected site. `false` (also the value for manifests written before the
    /// field existed) pins each request to the single site it names.
    pub(crate) cross_site_failover: bool,
}

pub(crate) async fn load_candidate_providers(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
) -> Result<Vec<UpstreamProvider>, String> {
    load_candidate_providers_with_settings(db, cli_key, None).await
}

pub(crate) async fn load_candidate_providers_with_settings(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    settings: Option<&ProxyGatewaySettings>,
) -> Result<Vec<UpstreamProvider>, String> {
    load_candidate_providers_with_settings_and_selection(db, cli_key, settings, None, None).await
}

pub(crate) async fn load_candidate_providers_with_settings_and_selection(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    settings: Option<&ProxyGatewaySettings>,
    selection: Option<&GatewayProviderSelection>,
    listen_addr: Option<SocketAddr>,
) -> Result<Vec<UpstreamProvider>, String> {
    let table = match cli_key {
        GatewayCliKey::Claude => DbTable::CliProvider(Cli::Claude),
        GatewayCliKey::ClaudeDesktop => DbTable::CliProvider(Cli::ClaudeDesktop),
        GatewayCliKey::Codex => DbTable::CliProvider(Cli::Codex),
        GatewayCliKey::Grok => DbTable::CliProvider(Cli::Grok),
        GatewayCliKey::Kimi => DbTable::CliProvider(Cli::Kimi),
        GatewayCliKey::Gemini => DbTable::CliProvider(Cli::Gemini),
        GatewayCliKey::Antigravity => DbTable::CliProvider(Cli::Antigravity),
        GatewayCliKey::Workbuddy => DbTable::CliProvider(Cli::Workbuddy),
        GatewayCliKey::Codebuddy => DbTable::CliProvider(Cli::Codebuddy),
        GatewayCliKey::OpenCode => {
            return Err(
                "OpenCode adapter is intentionally out of scope for the gateway MVP".to_string(),
            )
        }
    };
    let order = OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("updated_at", OrderDirection::Desc)?,
    ]);
    let records = db.with_conn(|conn| db_list(conn, table, Some(&order)))?;
    let root_compat_enabled = crate::plugins::store::get_model_router_root_compat(db);

    let mut providers = Vec::new();
    let mut parse_errors = Vec::new();
    for record in records {
        match provider_from_record_with_listen_addr_and_root_compat(
            cli_key,
            record,
            settings,
            listen_addr,
            root_compat_enabled,
        ) {
            Ok(Some(provider)) => providers.push(provider),
            Ok(None) => {}
            Err(error) => parse_errors.push(error),
        }
    }
    sort_candidate_providers(&mut providers);

    if providers.is_empty() && !parse_errors.is_empty() {
        return Err(parse_errors.join("; "));
    }

    apply_provider_selection(providers, selection)
}

/// Candidate providers for a plugin CLI (`/agent/<id>/...`).
///
/// The records live in `cli_provider` under the dynamic `agent:<id>` scope and
/// use the agent-specific shape (base URL + key + model catalog). Each record
/// declares the wire protocol of its upstream (`api_format`); the route's
/// `cli_key` still selects the pipeline the caller speaks.
///
/// Single-provider agents only ever talk to the applied row. Failover agents
/// may fall back to the other enabled rows, with the applied row first.
pub(crate) async fn load_agent_candidate_providers(
    db: &SqliteDbState,
    provider_scope: &str,
    cli_key: GatewayCliKey,
    settings: Option<&ProxyGatewaySettings>,
    supports_failover: bool,
    listen_addr: Option<SocketAddr>,
) -> Result<Vec<UpstreamProvider>, String> {
    let table = ScopedTable::new(
        "cli_provider",
        TableScope::dynamic_cli(provider_scope.to_string()),
    );
    let order = OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("created_at", OrderDirection::Asc)?,
    ]);
    let records = db.with_conn(|conn| db_list(conn, table, Some(&order)))?;
    let mut providers = Vec::new();
    let mut parse_errors = Vec::new();
    let mut applied_provider_ids = std::collections::HashSet::new();
    let gateway_addrs =
        super::super::self_loop::gateway_addrs_with_active(listen_addr, settings);
    let root_compat_enabled = crate::plugins::store::get_model_router_root_compat(db);
    for record in records {
        let record: crate::plugins::agent_rt::store::AgentProviderRecord =
            match serde_json::from_value(record) {
                Ok(record) => record,
                Err(error) => {
                    parse_errors.push(format!("Invalid agent provider record: {error}"));
                    continue;
                }
            };
        if record.is_disabled || record.base_url.trim().is_empty() {
            continue;
        }
        if !supports_failover && !record.is_applied {
            continue;
        }
        if record.is_applied {
            applied_provider_ids.insert(record.id.clone());
        }
        // Agent providers may carry the same gateway metadata as native CLI
        // providers (`customHeaders`, `modelRewrites`, `costMultiplier`, …).
        // Reuse the one parser so both record shapes cannot drift. The record's
        // `models[]` is projected into the `settings_config.modelCatalog`
        // shape so per-model image capability reaches `meta` exactly like a
        // native provider (the parser reads that shape, not `models[]`).
        // `allow_reference_tool = true`: the borrowed `cli_key` only selects
        // the wire pipeline, so `meta.gatewayProfile` resolves against the
        // whitelisted tool the record declares instead of the CLI binding.
        let metadata = provider_meta_from_record_inner(
            cli_key,
            &agent_provider_meta_record(record.meta.as_ref(), &record.models),
            settings,
            true,
        );
        let (base_url, mut is_full_url) =
            normalize_provider_base_url(record.base_url, metadata.is_full_url);
        // A provider added from the plugin center carries its plugin link on
        // the record itself; trust it even if the gateway port changed later.
        // Only records without any plugin link fall back to matching this
        // gateway's own `/plugin/<id>/v1` route in-process.
        let plugin_provider = record
            .plugin_provider_id
            .as_deref()
            .map(str::trim)
            .filter(|provider_id| !provider_id.is_empty())
            .map(|plugin_provider_id| crate::plugins::gateway_bridge::PluginProviderRef {
                plugin_spec: String::new(),
                provider_id: plugin_provider_id.to_string(),
                account_key: None,
                account_strategy:
                    crate::plugins::gateway_bridge::PluginAccountStrategy::AutoRotate,
            })
            .or_else(|| metadata.plugin_provider.clone())
            .or_else(|| {
                super::super::self_loop::extract_local_gateway_plugin_provider_id_with_root_compat(
                    &base_url,
                    &gateway_addrs,
                    root_compat_enabled,
                )
                .map(|plugin_provider_id| {
                    crate::plugins::gateway_bridge::PluginProviderRef {
                        plugin_spec: String::new(),
                        provider_id: plugin_provider_id,
                        account_key: None,
                        account_strategy:
                            crate::plugins::gateway_bridge::PluginAccountStrategy::AutoRotate,
                    }
                })
            });
        if plugin_provider.is_some() {
            // Plugin endpoints replace the stored URL, so a `##` full-URL
            // marker must not suppress protocol path appending (matches
            // `provider_from_record_with_listen_addr` / upstream dispatch).
            is_full_url = false;
        }
        let target_protocol =
            AiProtocol::from_api_format(&record.api_format).unwrap_or(AiProtocol::OpenAiChat);
        let default_auth = match target_protocol {
            AiProtocol::AnthropicMessages => ProviderAuthStrategy::AnthropicApiKey,
            AiProtocol::GeminiNative => gemini_auth_strategy(&record.api_key),
            AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => ProviderAuthStrategy::Bearer,
        };
        let mut auth_strategy = auth_strategy_for_target_protocol(
            target_protocol,
            metadata.api_key_field.as_deref(),
            &record.api_key,
            default_auth,
        );
        if target_protocol == AiProtocol::AnthropicMessages
            && anthropic_platform_uses_bearer_auth(&metadata)
        {
            auth_strategy = ProviderAuthStrategy::Bearer;
        }
        let default_model = record
            .default_model
            .trim()
            .to_string();
        let rewrite_rules = model_rewrite_rules_from_meta(&metadata);
        providers.push(UpstreamProvider {
            cli_key,
            id: record.id,
            name: record.name,
            base_url,
            api_key: record.api_key,
            target_protocol,
            supports_websockets: None,
            auth_strategy,
            is_full_url,
            sort_index: Some(record.sort_index as i32),
            meta: metadata,
            model_mapping: UpstreamModelMapping {
                default_model: (!default_model.is_empty()).then_some(default_model),
                rewrite_rules,
                ..UpstreamModelMapping::default()
            },
            custom_path: None,
            plugin_provider,
        });
    }
    sort_candidate_providers(&mut providers);
    if supports_failover {
        providers.sort_by_key(|provider| !applied_provider_ids.contains(&provider.id));
    }
    if providers.is_empty() && !parse_errors.is_empty() {
        return Err(parse_errors.join("; "));
    }
    Ok(providers)
}

/// Build the `provider_meta_from_record` input for an agent provider record.
///
/// Agent records keep model capabilities in `models[]` instead of the native
/// `settings_config.modelCatalog.models` array. `supports_images` is a two-state
/// boolean that defaults to `false` for legacy and freshly-fetched models, so
/// only explicit `true` entries are projected as `supportsImage: true`
/// (`image_capable_models`); `false` is omitted so unknown/default models are
/// not forced into `text_only_models` and keep default passthrough behavior.
fn agent_provider_meta_record(
    meta: Option<&Value>,
    models: &[crate::plugins::agent_rt::store::AgentModelRecord],
) -> Value {
    let catalog_models = models
        .iter()
        .filter(|model| !model.id.trim().is_empty() && model.supports_images)
        .map(|model| {
            serde_json::json!({
                "model": model.id.trim(),
                "supportsImage": true,
            })
        })
        .collect::<Vec<_>>();
    let mut record = serde_json::json!({ "meta": meta.cloned().unwrap_or(Value::Null) });
    if !catalog_models.is_empty() {
        record["settings_config"] =
            serde_json::json!({ "modelCatalog": { "models": catalog_models } });
    }
    record
}

pub(crate) async fn load_provider_by_id_for_connectivity_test(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    provider_id: &str,
    settings: Option<&ProxyGatewaySettings>,
) -> Result<UpstreamProvider, String> {
    let table = match cli_key {
        GatewayCliKey::Claude => DbTable::CliProvider(Cli::Claude),
        GatewayCliKey::ClaudeDesktop => DbTable::CliProvider(Cli::ClaudeDesktop),
        GatewayCliKey::Codex => DbTable::CliProvider(Cli::Codex),
        GatewayCliKey::Grok => DbTable::CliProvider(Cli::Grok),
        GatewayCliKey::Kimi => DbTable::CliProvider(Cli::Kimi),
        GatewayCliKey::Gemini => DbTable::CliProvider(Cli::Gemini),
        GatewayCliKey::Antigravity => DbTable::CliProvider(Cli::Antigravity),
        GatewayCliKey::Workbuddy => DbTable::CliProvider(Cli::Workbuddy),
        GatewayCliKey::Codebuddy => DbTable::CliProvider(Cli::Codebuddy),
        GatewayCliKey::OpenCode => {
            return Err(
                "OpenCode adapter is intentionally out of scope for the gateway MVP".to_string(),
            )
        }
    };
    let records = db.with_conn(|conn| db_list(conn, table, None))?;
    let record = records
        .into_iter()
        .find(|record| record.get("id").and_then(Value::as_str) == Some(provider_id))
        .ok_or_else(|| {
            format!(
                "Provider '{provider_id}' was not found for {}",
                cli_key.as_str()
            )
        })?;
    provider_from_record_with_root_compat(
        cli_key,
        record,
        settings,
        crate::plugins::store::get_model_router_root_compat(db),
    )?
    .ok_or_else(|| {
        format!(
            "Provider '{provider_id}' is disabled or not eligible for Gateway connectivity testing"
        )
    })
}

/// Async variant for request hot paths: avoids blocking a Tokio worker on disk I/O.
pub(crate) async fn load_gateway_provider_selection_async(
    paths: Option<&ProxyGatewayPaths>,
    cli_key: GatewayCliKey,
) -> Result<Option<GatewayProviderSelection>, String> {
    let Some(paths) = paths else {
        return Ok(None);
    };
    let manifest_path = paths.manifest_path(cli_key);
    let cache_key = format!("{}:{}", cli_key.as_str(), manifest_path.display());
    if let Ok(cache) = selection_manifest_cache().lock() {
        if let Some(entry) = cache.get(&cache_key) {
            if entry.loaded_at.elapsed() < SELECTION_MANIFEST_CACHE_TTL {
                return Ok(entry.selection.clone());
            }
        }
    }
    let selection = if !tokio::fs::try_exists(&manifest_path)
        .await
        .map_err(|error| {
            format!(
                "Failed to check gateway manifest {}: {}",
                manifest_path.display(),
                error
            )
        })? {
        None
    } else {
        let content = tokio::fs::read_to_string(&manifest_path)
            .await
            .map_err(|error| {
                format!(
                    "Failed to read gateway manifest {}: {}",
                    manifest_path.display(),
                    error
                )
            })?;
        let manifest = serde_json::from_str::<CliProxyManifest>(&content).map_err(|error| {
            format!(
                "Failed to parse gateway manifest {}: {}",
                manifest_path.display(),
                error
            )
        })?;
        if !manifest.enabled {
            None
        } else {
            let aggregate = manifest.aggregate.clone().unwrap_or_default();
            Some(GatewayProviderSelection {
                mode: manifest.mode,
                primary_provider_id: manifest.primary_provider_id,
                aggregate_provider_ids: aggregate.provider_ids,
                aggregate_separator: aggregate.separator,
                aggregate_aliases: aggregate.aliases,
                aggregate_naming: aggregate.naming,
                aggregate_subagent_exposed_models: aggregate.subagent_exposed_models,
                aggregate_slug_table: aggregate.slug_table,
                cross_site_failover: aggregate.cross_site_failover,
            })
        }
    };
    if let Ok(mut cache) = selection_manifest_cache().lock() {
        cache.insert(
            cache_key,
            SelectionManifestCacheEntry {
                loaded_at: Instant::now(),
                selection: selection.clone(),
            },
        );
    }
    Ok(selection)
}

/// Drop cached selection manifests after engage/disengage so the next request
/// re-reads disk instead of waiting for the 30s TTL.
pub(crate) fn clear_gateway_provider_selection_cache() {
    if let Ok(mut cache) = selection_manifest_cache().lock() {
        cache.clear();
    }
}

pub(crate) fn provider_priority_entries(
    providers: &[UpstreamProvider],
) -> Vec<ProviderPriorityEntry> {
    providers
        .iter()
        .enumerate()
        .map(|(index, provider)| ProviderPriorityEntry {
            provider_id: provider.id.clone(),
            label: format!("P{index}"),
        })
        .collect()
}

fn apply_provider_selection(
    mut providers: Vec<UpstreamProvider>,
    selection: Option<&GatewayProviderSelection>,
) -> Result<Vec<UpstreamProvider>, String> {
    let Some(selection) = selection else {
        return Ok(providers);
    };

    let primary_index = providers
        .iter()
        .position(|provider| provider.id == selection.primary_provider_id);
    match selection.mode {
        GatewayProxyMode::Single => {
            let Some(primary_index) = primary_index else {
                return Err(format!(
                    "Primary gateway proxy provider '{}' was not found for {}",
                    selection.primary_provider_id,
                    selection.mode.as_str()
                ));
            };
            Ok(vec![providers.remove(primary_index)])
        }
        GatewayProxyMode::Failover => {
            if let Some(primary_index) = primary_index {
                let primary_provider = providers.remove(primary_index);
                let mut ordered_providers = Vec::with_capacity(providers.len() + 1);
                ordered_providers.push(primary_provider);
                ordered_providers.extend(providers);
                Ok(ordered_providers)
            } else {
                Ok(providers)
            }
        }
        // Aggregate mode keeps every candidate so the request-time model prefix
        // can pick the target. Selected sites are promoted to the front in the
        // order the user arranged them; unselected sites stay available as
        // fallbacks (they are only used when another site declares the same
        // upstream model).
        GatewayProxyMode::Aggregate => {
            let selected = &selection.aggregate_provider_ids;
            if selected.is_empty() {
                return Ok(providers);
            }
            let mut ordered = Vec::with_capacity(providers.len());
            for id in selected {
                if let Some(index) = providers.iter().position(|provider| &provider.id == id) {
                    ordered.push(providers.remove(index));
                }
            }
            ordered.extend(providers);
            Ok(ordered)
        }
    }
}

/// The resolved target of one aggregate-mode request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AggregateRoute {
    /// Site id parsed from the model prefix, when the request carried one.
    pub(crate) site_id: Option<String>,
    /// Model name to forward upstream (prefix stripped).
    pub(crate) upstream_model: String,
    /// `true` when the exact model slug selected a site and must bypass model
    /// rewrite/default mapping.
    pub(crate) explicit: bool,
}

/// Resolve which site should serve an aggregate-mode request.
///
/// Order of resolution:
/// 1. The slug table persisted in the manifest at engage time.
/// 2. Explicit `<site_id><sep><model>` prefix naming a known site.
/// 3. First candidate whose declared model catalog contains the requested
///    model name (mirrors the non-aggregate "bare model name" behaviour).
///
/// `providers` must already be ordered by preference.
///
/// The persisted table comes first because it is what the Codex catalog was
/// generated from: re-deriving it here would renumber `model_only` `#N` slugs
/// whenever a selected site stops being an enabled candidate, silently routing
/// an already-published slug to a different site. Manifests written before the
/// table was persisted fall through to the rebuild.
#[cfg(test)]
pub(crate) fn resolve_aggregate_route(
    requested_model: &str,
    separator: &str,
    providers: &[UpstreamProvider],
) -> AggregateRoute {
    let selection = GatewayProviderSelection {
        mode: GatewayProxyMode::Aggregate,
        primary_provider_id: providers
            .first()
            .map(|provider| provider.id.clone())
            .unwrap_or_default(),
        aggregate_provider_ids: providers
            .iter()
            .map(|provider| provider.id.clone())
            .collect(),
        aggregate_separator: separator.to_string(),
        aggregate_aliases: std::collections::BTreeMap::new(),
        aggregate_naming: AggregateNamingMode::SiteModel,
        aggregate_subagent_exposed_models: Vec::new(),
        aggregate_slug_table: Vec::new(),
        // Route resolution does not consult the failover policy.
        cross_site_failover: true,
    };
    resolve_aggregate_route_with_selection(requested_model, &selection, providers).unwrap_or_else(
        |_| AggregateRoute {
            site_id: None,
            upstream_model: requested_model.to_string(),
            explicit: false,
        },
    )
}

pub(crate) fn resolve_aggregate_route_with_selection(
    requested_model: &str,
    selection: &GatewayProviderSelection,
    providers: &[UpstreamProvider],
) -> Result<AggregateRoute, String> {
    let naming = AggregateNamingConfig {
        separator: selection.aggregate_separator.clone(),
        aliases: selection.aggregate_aliases.clone(),
        naming: selection.aggregate_naming,
        subagent_exposed_models: selection.aggregate_subagent_exposed_models.clone(),
    };
    // Prefer the table the catalog was published from; only rebuild it (from
    // whichever selected sites are still enabled candidates) for manifests that
    // predate the persisted table.
    let rebuilt_table;
    let table = if selection.aggregate_slug_table.is_empty() {
        let selected_sites = selection
            .aggregate_provider_ids
            .iter()
            .filter_map(|site_id| {
                providers
                    .iter()
                    .find(|provider| &provider.id == site_id)
                    .map(|provider| (provider.id.clone(), provider.meta.declared_models.clone()))
            })
            .collect::<Vec<_>>();
        rebuilt_table = build_aggregate_slug_table(
            &selected_sites,
            &naming.separator,
            &naming.aliases,
            naming.naming,
        )?;
        rebuilt_table.as_slice()
    } else {
        selection.aggregate_slug_table.as_slice()
    };
    if let Some(entry) = table.iter().find(|entry| entry.slug == requested_model) {
        return Ok(AggregateRoute {
            site_id: Some(entry.site_id.clone()),
            upstream_model: entry.upstream_model.clone(),
            explicit: true,
        });
    }

    // Preserve the historical provider-id prefix contract even after a user
    // opts into aliases or a different catalog template. This also keeps every
    // enabled (unselected) candidate addressable in aggregate mode.
    let all_ids = providers
        .iter()
        .map(|provider| (provider.id.as_str(), provider.id.as_str()));
    let parsed = match naming.naming {
        AggregateNamingMode::SiteModel => split_site_model_slug(
            requested_model,
            &naming.separator,
            providers.iter().map(|provider| {
                (
                    provider.id.as_str(),
                    crate::coding::proxy_gateway::aggregate_naming::aggregate_site_prefix(
                        provider.id.as_str(),
                        &naming.aliases,
                    ),
                )
            }),
        ),
        AggregateNamingMode::ModelAtSite => split_model_at_site_slug(
            requested_model,
            &naming.separator,
            providers.iter().map(|provider| {
                (
                    provider.id.as_str(),
                    crate::coding::proxy_gateway::aggregate_naming::aggregate_site_prefix(
                        provider.id.as_str(),
                        &naming.aliases,
                    ),
                )
            }),
        ),
        AggregateNamingMode::ModelOnly => None,
    }
    .or_else(|| split_site_model_slug(requested_model, &naming.separator, all_ids));
    if let Some((site_id, upstream_model)) = parsed {
        return Ok(AggregateRoute {
            site_id: Some(site_id),
            upstream_model,
            explicit: true,
        });
    }

    Ok(AggregateRoute {
        site_id: None,
        upstream_model: requested_model.to_string(),
        explicit: false,
    })
}

fn sort_candidate_providers(providers: &mut [UpstreamProvider]) {
    providers.sort_by(|left, right| {
        left.sort_index
            .unwrap_or(0)
            .cmp(&right.sort_index.unwrap_or(0))
            .then_with(|| left.name.cmp(&right.name))
    });
}

/// Extract the plugin API key stored in a plugin-backed provider record's
/// `settings_config` for the given CLI.
///
/// Takeover records keep the configured secret in the same field the CLI
/// adapter reads, so the gateway can authenticate the request against the
/// plugin API key table. Returns `None` when the record carries no non-empty
/// key so callers fall back to the historical placeholder.
fn plugin_provider_record_api_key(cli_key: GatewayCliKey, record: &Value) -> Option<String> {
    let settings_config = record
        .get("settings_config")
        .or_else(|| record.get("settingsConfig"))
        .or_else(|| record.pointer("/data/settings_config"))
        .or_else(|| record.pointer("/data/settingsConfig"))?;
    let settings = match settings_config {
        Value::String(text) => serde_json::from_str::<Value>(text).ok()?,
        Value::Object(_) => settings_config.clone(),
        _ => return None,
    };
    let non_empty = |value: Option<&Value>| -> Option<String> {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    match cli_key {
        GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => {
            non_empty(settings.pointer("/env/ANTHROPIC_AUTH_TOKEN"))
                .or_else(|| non_empty(settings.pointer("/env/ANTHROPIC_API_KEY")))
        }
        GatewayCliKey::Codex => non_empty(settings.pointer("/auth/OPENAI_API_KEY")),
        GatewayCliKey::Grok => non_empty(settings.pointer("/auth/API_KEY")),
        GatewayCliKey::Kimi => non_empty(settings.pointer("/auth/API_KEY")).or_else(|| {
            settings
                .get("providerConfigs")
                .and_then(Value::as_object)
                .and_then(|configs| {
                    configs
                        .values()
                        .find_map(|config| non_empty(config.get("api_key")))
                })
        }),
        GatewayCliKey::Gemini => non_empty(settings.pointer("/env/GEMINI_API_KEY")),
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            let settings_config_text = match settings_config {
                Value::String(text) => text.clone(),
                _ => serde_json::to_string(&settings).ok()?,
            };
            crate::coding::workbuddy_family::gateway_provider::channel_from_settings_config(
                &settings_config_text,
            )
            .map(|(_, api_key)| api_key.trim().to_string())
            .filter(|api_key| !api_key.is_empty())
        }
        GatewayCliKey::Antigravity | GatewayCliKey::OpenCode => None,
    }
}

/// Build the gateway view of a provider record whose transport lives in a
/// plugin. The base URL is resolved per request from the plugin host
/// (`plugins::gateway_bridge`), and the placeholder base URL only keeps URL
/// construction total. The API key is the configured plugin secret when the
/// record stores one, otherwise the historical `"plugin-managed"` placeholder.
fn plugin_provider_from_record(
    cli_key: GatewayCliKey,
    record: &Value,
    meta: ProviderGatewayMeta,
    plugin_provider: crate::plugins::gateway_bridge::PluginProviderRef,
) -> Result<Option<UpstreamProvider>, String> {
    if json_bool_compat(record, "is_disabled", "isDisabled").unwrap_or(false) {
        return Ok(None);
    }
    let id = json_string_compat(record, "id", "id")
        .or_else(|| {
            record
                .pointer("/data/id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| "Plugin provider record has no id".to_string())?;
    let name = json_string_compat(record, "name", "name").unwrap_or_else(|| id.clone());
    let target_protocol = meta
        .api_format
        .as_deref()
        .and_then(AiProtocol::from_api_format)
        .unwrap_or(AiProtocol::OpenAiChat);
    let api_key = plugin_provider_record_api_key(cli_key, record)
        .unwrap_or_else(|| "plugin-managed".to_string());
    Ok(Some(UpstreamProvider {
        supports_websockets: None,
        cli_key,
        id,
        name,
        base_url: "https://plugin.local".to_string(),
        api_key,
        target_protocol,
        auth_strategy: ProviderAuthStrategy::Bearer,
        is_full_url: false,
        sort_index: record
            .get("sort_index")
            .or_else(|| record.get("sortIndex"))
            .and_then(Value::as_i64)
            .map(|value| value as i32),
        meta,
        model_mapping: UpstreamModelMapping::default(),
        custom_path: None,
        plugin_provider: Some(plugin_provider),
    }))
}

/// Test-only entry point so plugin integration tests can assert that a record
/// built by `plugins::cli_integration` loads as a plugin-backed upstream.
#[cfg(test)]
pub(crate) fn provider_from_record_for_test(
    cli_key: GatewayCliKey,
    record: Value,
) -> Result<Option<UpstreamProvider>, String> {
    provider_from_record(cli_key, record, None)
}

#[cfg(test)]
fn provider_from_record(
    cli_key: GatewayCliKey,
    record: Value,
    settings: Option<&ProxyGatewaySettings>,
) -> Result<Option<UpstreamProvider>, String> {
    provider_from_record_with_listen_addr(cli_key, record, settings, None)
}

fn provider_from_record_with_root_compat(
    cli_key: GatewayCliKey,
    record: Value,
    settings: Option<&ProxyGatewaySettings>,
    root_compat_enabled: bool,
) -> Result<Option<UpstreamProvider>, String> {
    provider_from_record_with_listen_addr_and_root_compat(
        cli_key,
        record,
        settings,
        None,
        root_compat_enabled,
    )
}

#[cfg(test)]
fn provider_from_record_with_listen_addr(
    cli_key: GatewayCliKey,
    record: Value,
    settings: Option<&ProxyGatewaySettings>,
    listen_addr: Option<SocketAddr>,
) -> Result<Option<UpstreamProvider>, String> {
    provider_from_record_with_listen_addr_and_root_compat(
        cli_key,
        record,
        settings,
        listen_addr,
        false,
    )
}

fn provider_from_record_with_listen_addr_and_root_compat(
    cli_key: GatewayCliKey,
    record: Value,
    settings: Option<&ProxyGatewaySettings>,
    listen_addr: Option<SocketAddr>,
    root_compat_enabled: bool,
) -> Result<Option<UpstreamProvider>, String> {
    let mut provider = provider_from_record_inner(cli_key, record, settings)?;
    if let Some(ref mut upstream) = provider {
        if upstream.plugin_provider.is_none() {
            let gateway_addrs =
                super::super::self_loop::gateway_addrs_with_active(listen_addr, settings);
            if let Some(provider_id) =
                super::super::self_loop::extract_local_gateway_plugin_provider_id_with_root_compat(
                    &upstream.base_url,
                    &gateway_addrs,
                    root_compat_enabled,
                )
            {
                upstream.plugin_provider =
                    Some(crate::plugins::gateway_bridge::PluginProviderRef {
                        plugin_spec: String::new(),
                        provider_id,
                        account_key: None,
                        account_strategy:
                            crate::plugins::gateway_bridge::PluginAccountStrategy::AutoRotate,
                    });
                // The plugin endpoint is a base URL again: the `##` suffix that
                // marked it as a full URL must not suppress path appending.
                upstream.is_full_url = false;
            }
        }
    }
    Ok(provider)
}

fn provider_from_record_inner(
    cli_key: GatewayCliKey,
    record: Value,
    settings: Option<&ProxyGatewaySettings>,
) -> Result<Option<UpstreamProvider>, String> {
    let meta = provider_meta_from_record(cli_key, &record, settings);
    if let Some(plugin_provider) = meta.plugin_provider.clone() {
        return plugin_provider_from_record(cli_key, &record, meta, plugin_provider);
    }
    match cli_key {
        GatewayCliKey::Claude => {
            let provider = claude_code::adapter::from_db_value_provider(record);
            if provider.is_disabled {
                return Ok(None);
            }
            if is_official_provider_category(&provider.category) {
                return Ok(None);
            }
            let settings =
                parse_json_config(&provider.settings_config, "Claude provider settings_config")?;
            let env = settings.get("env").and_then(Value::as_object);
            let target_protocol = claude_target_protocol(&meta, &settings);
            let (api_key, mut auth_strategy) = claude_auth_from_settings(
                env,
                &settings,
                target_protocol,
                meta.api_key_field.as_deref(),
                &provider.name,
            )?;
            if target_protocol == AiProtocol::AnthropicMessages
                && anthropic_platform_uses_bearer_auth(&meta)
            {
                auth_strategy = ProviderAuthStrategy::Bearer;
            }
            let base_url = json_object_string(env, "ANTHROPIC_BASE_URL")
                .unwrap_or_else(|| "https://api.anthropic.com".to_string());
            let (base_url, is_full_url) = normalize_provider_base_url(base_url, meta.is_full_url);
            let model_mapping = UpstreamModelMapping {
                rewrite_rules: model_rewrite_rules_from_meta(&meta),
                ..claude_model_mapping_from_settings(&settings)
            };
            Ok(Some(UpstreamProvider {
                supports_websockets: None,
                cli_key,
                id: provider.id,
                name: provider.name,
                base_url,
                api_key,
                target_protocol,
                auth_strategy,
                is_full_url,
                sort_index: provider.sort_index,
                meta,
                model_mapping,

                custom_path: None,
                plugin_provider: None,
            }))
        }
        GatewayCliKey::Codex => {
            let provider = codex::adapter::from_db_value_provider(record);
            if provider.is_disabled {
                return Ok(None);
            }
            if is_official_provider_category(&provider.category) {
                return Ok(None);
            }
            let settings =
                parse_json_config(&provider.settings_config, "Codex provider settings_config")?;
            let auth = settings.get("auth").and_then(Value::as_object);
            let api_key = json_object_string(auth, "OPENAI_API_KEY").ok_or_else(|| {
                format!("Codex provider '{}' has no OPENAI_API_KEY", provider.name)
            })?;
            let config_toml = settings.get("config").and_then(Value::as_str).unwrap_or("");
            let base_url = codex_base_url_from_config(config_toml)
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
            let (base_url, is_full_url) = normalize_provider_base_url(base_url, meta.is_full_url);
            let target_protocol = codex_target_protocol(&meta, &settings, &base_url);
            let mut auth_strategy = auth_strategy_for_target_protocol(
                target_protocol,
                meta.api_key_field.as_deref(),
                &api_key,
                ProviderAuthStrategy::Bearer,
            );
            if target_protocol == AiProtocol::AnthropicMessages
                && anthropic_platform_uses_bearer_auth(&meta)
            {
                auth_strategy = ProviderAuthStrategy::Bearer;
            }
            Ok(Some(UpstreamProvider {
                supports_websockets:
                    super::super::provider_protocol::codex_supports_websockets_from_config(
                        config_toml,
                    ),
                cli_key,
                id: provider.id,
                name: provider.name,
                base_url,
                api_key,
                target_protocol,
                auth_strategy,
                is_full_url,
                sort_index: provider.sort_index,
                model_mapping: {
                    let default_model = codex_model_from_config(config_toml);
                    let auto_review_model =
                        codex_auto_review_model_from_settings(&settings).or_else(|| {
                            settings
                                .get("modelCatalog")
                                .and_then(codex_auto_review_model_from_catalog)
                        });
                    UpstreamModelMapping {
                        default_model: default_model.clone(),
                        rewrite_rules: model_rewrite_rules_from_meta(&meta),
                        auto_review_model: validate_codex_auto_review_model(
                            auto_review_model,
                            &settings,
                            default_model.as_deref(),
                        ),
                        auxiliary_models: codex_auxiliary_models_from_settings(&settings),
                        native_memory_models: codex_native_memory_models_from_config(config_toml),
                        ..UpstreamModelMapping::default()
                    }
                },
                meta,

                custom_path: None,
                plugin_provider: None,
            }))
        }
        GatewayCliKey::Grok => {
            let provider = grok::adapter::provider_from_db_value(record);
            if provider.is_disabled || is_official_provider_category(&provider.category) {
                return Ok(None);
            }
            let settings =
                parse_json_config(&provider.settings_config, "Grok provider settings_config")?;
            let config_toml = settings.get("config").and_then(Value::as_str).unwrap_or("");
            let selected_model = grok_selected_model_from_settings(&settings, config_toml);
            let api_key = settings
                .pointer("/auth/API_KEY")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    selected_model
                        .as_ref()
                        .and_then(|model| model.api_key.clone())
                })
                .ok_or_else(|| format!("Grok provider '{}' has no API_KEY", provider.name))?;
            let base_url = selected_model
                .as_ref()
                .and_then(|model| model.base_url.clone())
                .unwrap_or_else(|| "https://api.x.ai/v1".to_string());
            let (base_url, is_full_url) = normalize_provider_base_url(base_url, meta.is_full_url);
            let target_protocol = meta
                .api_format
                .as_deref()
                .and_then(AiProtocol::from_api_format)
                .or_else(|| {
                    selected_model
                        .as_ref()
                        .and_then(|model| model.api_backend.as_deref())
                        .and_then(AiProtocol::from_api_format)
                })
                .unwrap_or(AiProtocol::OpenAiChat);
            let mut auth_strategy = auth_strategy_for_target_protocol(
                target_protocol,
                meta.api_key_field.as_deref(),
                &api_key,
                ProviderAuthStrategy::Bearer,
            );
            if target_protocol == AiProtocol::AnthropicMessages
                && anthropic_platform_uses_bearer_auth(&meta)
            {
                auth_strategy = ProviderAuthStrategy::Bearer;
            }
            Ok(Some(UpstreamProvider {
                supports_websockets: None,
                cli_key,
                id: provider.id,
                name: provider.name,
                base_url,
                api_key,
                target_protocol,
                auth_strategy,
                is_full_url,
                sort_index: provider.sort_index,
                model_mapping: UpstreamModelMapping {
                    default_model: selected_model.and_then(|model| model.model_id),
                    rewrite_rules: model_rewrite_rules_from_meta(&meta),
                    ..UpstreamModelMapping::default()
                },
                meta,

                custom_path: None,
                plugin_provider: None,
            }))
        }
        GatewayCliKey::Kimi => {
            let provider = kimi::adapter::provider_from_db_value(record);
            if provider.is_disabled || is_official_provider_category(&provider.category) {
                return Ok(None);
            }
            let settings =
                parse_json_config(&provider.settings_config, "Kimi provider settings_config")?;
            let (selected_provider, selected_key) = kimi_selected_provider_entry(&settings)
                .map(|(config, key)| (Some(config), key))
                .unwrap_or((None, None));
            if selected_key.is_none() {
                let config_count = settings
                    .get("providerConfigs")
                    .and_then(Value::as_object)
                    .map(|configs| configs.len())
                    .unwrap_or(0);
                if config_count > 1 {
                    log::warn!(
                        "[proxy-gateway] Kimi provider '{}' has an incomplete defaultModelKey -> modelCatalog chain; the gateway candidate falls back to the first providerConfigs entry while the takeover patch targets the managed:kimi-code table",
                        provider.id
                    );
                }
            }
            // The Kimi CLI allows per-provider keys in `[providers.<key>].api_key`,
            // which survives adoption as `providerConfigs.<key>.api_key`; records
            // without any resolvable key (e.g. official OAuth setups adopted as
            // custom) are skipped like official instead of failing the whole
            // candidate list and turning the CLI takeover status into an error.
            let api_key = settings
                .pointer("/auth/API_KEY")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    selected_provider
                        .and_then(|config| config.get("api_key"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string)
                });
            let Some(api_key) = api_key else {
                return Ok(None);
            };
            let base_url = selected_provider
                .and_then(|config| config.get("base_url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(kimi::constants::KIMI_OFFICIAL_API_BASE_URL)
                .to_string();
            let (base_url, is_full_url) = normalize_provider_base_url(base_url, meta.is_full_url);
            let target_protocol = meta
                .api_format
                .as_deref()
                .and_then(AiProtocol::from_api_format)
                .unwrap_or(AiProtocol::OpenAiChat);
            let mut auth_strategy = auth_strategy_for_target_protocol(
                target_protocol,
                meta.api_key_field.as_deref(),
                &api_key,
                ProviderAuthStrategy::Bearer,
            );
            if target_protocol == AiProtocol::AnthropicMessages
                && anthropic_platform_uses_bearer_auth(&meta)
            {
                auth_strategy = ProviderAuthStrategy::Bearer;
            }
            Ok(Some(UpstreamProvider {
                supports_websockets: None,
                cli_key,
                id: provider.id,
                name: provider.name,
                base_url,
                api_key,
                target_protocol,
                auth_strategy,
                is_full_url,
                sort_index: provider.sort_index,
                model_mapping: UpstreamModelMapping {
                    default_model: settings
                        .get("defaultModelKey")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string),
                    rewrite_rules: model_rewrite_rules_from_meta(&meta),
                    ..UpstreamModelMapping::default()
                },
                meta,

                custom_path: None,
                plugin_provider: None,
            }))
        }
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            let provider =
                crate::coding::workbuddy_family::gateway_provider::provider_from_db_value(record);
            if provider.is_disabled || is_official_provider_category(&provider.category) {
                return Ok(None);
            }
            // A row exists only because the gateway wrote it on engage. If its
            // channel pair is unreadable or its channel left `models.json`, skip
            // it — one malformed record must not blank out every candidate.
            let Some((base_url, api_key)) =
                crate::coding::workbuddy_family::gateway_provider::channel_from_settings_config(
                    &provider.settings_config,
                )
            else {
                return Ok(None);
            };
            let (base_url, is_full_url) = normalize_provider_base_url(base_url, meta.is_full_url);
            let target_protocol = meta
                .api_format
                .as_deref()
                .and_then(AiProtocol::from_api_format)
                .unwrap_or(AiProtocol::OpenAiChat);
            let mut auth_strategy = auth_strategy_for_target_protocol(
                target_protocol,
                meta.api_key_field.as_deref(),
                &api_key,
                ProviderAuthStrategy::Bearer,
            );
            if target_protocol == AiProtocol::AnthropicMessages
                && anthropic_platform_uses_bearer_auth(&meta)
            {
                auth_strategy = ProviderAuthStrategy::Bearer;
            }
            Ok(Some(UpstreamProvider {
                supports_websockets: None,
                cli_key,
                id: provider.id,
                name: provider.name,
                base_url,
                api_key,
                target_protocol,
                auth_strategy,
                is_full_url,
                sort_index: provider.sort_index,
                model_mapping: UpstreamModelMapping {
                    rewrite_rules: model_rewrite_rules_from_meta(&meta),
                    ..UpstreamModelMapping::default()
                },
                meta,

                custom_path: None,
                plugin_provider: None,
            }))
        }
        GatewayCliKey::Gemini => {
            let provider = gemini_cli::adapter::from_db_value_provider(record);
            if provider.is_disabled {
                return Ok(None);
            }
            if is_official_provider_category(&provider.category) {
                return Ok(None);
            }
            let settings = parse_json_config(
                &provider.settings_config,
                "Gemini CLI provider settings_config",
            )?;
            let env = settings.get("env").and_then(Value::as_object);
            let base_url = json_object_string(env, "GOOGLE_GEMINI_BASE_URL")
                .or_else(|| json_object_string(env, "GOOGLE_VERTEX_BASE_URL"))
                .unwrap_or_else(|| "https://generativelanguage.googleapis.com/v1beta".to_string());
            let (base_url, is_full_url) = normalize_provider_base_url(base_url, meta.is_full_url);
            let target_protocol = gemini_target_protocol(&meta, &settings);
            let (api_key, mut auth_strategy) = gemini_auth_from_settings(
                env,
                &settings,
                target_protocol,
                meta.api_key_field.as_deref(),
                &provider.name,
            )?;
            if target_protocol == AiProtocol::AnthropicMessages
                && anthropic_platform_uses_bearer_auth(&meta)
            {
                auth_strategy = ProviderAuthStrategy::Bearer;
            }
            Ok(Some(UpstreamProvider {
                supports_websockets: None,
                cli_key,
                id: provider.id,
                name: provider.name,
                base_url,
                api_key,
                target_protocol,
                auth_strategy,
                is_full_url,
                sort_index: provider.sort_index,
                model_mapping: UpstreamModelMapping {
                    rewrite_rules: model_rewrite_rules_from_meta(&meta),
                    ..UpstreamModelMapping::default()
                },
                meta,

                custom_path: None,
                plugin_provider: None,
            }))
        }
        GatewayCliKey::Antigravity => Ok(None),
        // Claude Desktop reuses the Claude Code settings shape: its 3P profile
        // points at the local gateway while the DB record still holds the real
        // upstream channel config, so the same env-headedness applies here.
        GatewayCliKey::ClaudeDesktop => {
            let provider = claude_desktop::adapter::from_db_value_provider(record);
            if provider.is_disabled {
                return Ok(None);
            }
            if is_official_provider_category(&provider.category) {
                return Ok(None);
            }
            let settings = parse_json_config(
                &provider.settings_config,
                "Claude Desktop provider settings_config",
            )?;
            let env = settings.get("env").and_then(Value::as_object);
            let target_protocol = claude_target_protocol(&meta, &settings);
            let (api_key, mut auth_strategy) = claude_auth_from_settings(
                env,
                &settings,
                target_protocol,
                meta.api_key_field.as_deref(),
                &provider.name,
            )?;
            if target_protocol == AiProtocol::AnthropicMessages
                && anthropic_platform_uses_bearer_auth(&meta)
            {
                auth_strategy = ProviderAuthStrategy::Bearer;
            }
            let base_url = json_object_string(env, "ANTHROPIC_BASE_URL")
                .unwrap_or_else(|| "https://api.anthropic.com".to_string());
            let (base_url, is_full_url) = normalize_provider_base_url(base_url, meta.is_full_url);
            let model_mapping = UpstreamModelMapping {
                rewrite_rules: model_rewrite_rules_from_meta(&meta),
                ..claude_desktop_model_mapping(&provider.meta, &settings)
            };
            Ok(Some(UpstreamProvider {
                supports_websockets: None,
                cli_key,
                id: provider.id,
                name: provider.name,
                base_url,
                api_key,
                target_protocol,
                auth_strategy,
                is_full_url,
                sort_index: provider.sort_index,
                meta,
                model_mapping,

                custom_path: None,
                plugin_provider: None,
            }))
        }
        GatewayCliKey::OpenCode => unreachable!("OpenCode is rejected before query"),
    }
}

fn is_official_provider_category(category: &str) -> bool {
    category.trim().eq_ignore_ascii_case("official")
}

fn normalize_provider_base_url(base_url: String, is_full_url: bool) -> (String, bool) {
    if let Some(raw_url) = base_url.trim().strip_suffix("##") {
        return (raw_url.trim_end().to_string(), true);
    }
    (base_url, is_full_url)
}

fn anthropic_platform_uses_bearer_auth(meta: &ProviderGatewayMeta) -> bool {
    meta.provider_type
        .as_deref()
        .map(|value| value.trim().to_ascii_lowercase().replace(['_', ' '], "-"))
        .is_some_and(|value| {
            matches!(
                value.as_str(),
                "bedrock" | "anthropic-bedrock" | "aws-bedrock" | "longcat" | "long-cat"
            )
        })
}

fn provider_meta_from_record(
    cli_key: GatewayCliKey,
    record: &Value,
    settings: Option<&ProxyGatewaySettings>,
) -> ProviderGatewayMeta {
    provider_meta_from_record_inner(cli_key, record, settings, false)
}

/// Parse provider `meta` into the gateway view.
///
/// `allow_reference_tool` is `false` for native CLI routes, which keep the
/// strict per-CLI `gatewayProfile.tool` binding. Plugin agent providers
/// (`/agent/<id>/*`) pass `true`: their borrowed `cli_key` only selects the
/// wire pipeline, so the reference resolves against the tool declared by the
/// record, restricted to the verified `SUPPORTED_PROFILE_TOOLS` whitelist.
fn provider_meta_from_record_inner(
    cli_key: GatewayCliKey,
    record: &Value,
    settings: Option<&ProxyGatewaySettings>,
    allow_reference_tool: bool,
) -> ProviderGatewayMeta {
    let meta_value = record.get("meta").unwrap_or(&Value::Null);
    let default_cost_multiplier = settings
        .map(|settings| settings.default_cost_multiplier_for(cli_key))
        .unwrap_or_else(|| "1.0".to_string());
    let default_pricing_model_source = settings
        .map(|settings| settings.default_pricing_model_source_for(cli_key))
        .unwrap_or_else(|| "upstream".to_string());
    let mut meta = ProviderGatewayMeta {
        gateway_profile: gateway_profile_reference_from_meta(meta_value),
        provider_type: json_string_compat(meta_value, "provider_type", "providerType"),
        api_format: json_string_compat(meta_value, "api_format", "apiFormat"),
        api_key_field: json_string_compat(meta_value, "api_key_field", "apiKeyField"),
        is_full_url: json_bool_compat(meta_value, "is_full_url", "isFullUrl").unwrap_or(false),
        prompt_cache_key: json_string_compat(meta_value, "prompt_cache_key", "promptCacheKey"),
        reasoning_field: json_string_compat(meta_value, "reasoning_field", "reasoningField"),
        default_max_tokens: json_i64_compat(meta_value, "default_max_tokens", "defaultMaxTokens"),
        codex_chat_reasoning: meta_value
            .get("codex_chat_reasoning")
            .or_else(|| meta_value.get("codexChatReasoning"))
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
        preserve_reasoning_effort: json_bool_compat(
            meta_value,
            "preserve_reasoning_effort",
            "preserveReasoningEffort",
        ),
        image_input_policy: json_string_compat(
            meta_value,
            "image_input_policy",
            "imageInputPolicy",
        ),
        text_only_models: json_string_vec_compat(meta_value, "text_only_models", "textOnlyModels"),
        image_capable_models: json_string_vec_compat(
            meta_value,
            "image_capable_models",
            "imageCapableModels",
        ),
        allow_text_only_model_heuristic: json_bool_compat(
            meta_value,
            "allow_text_only_model_heuristic",
            "allowTextOnlyModelHeuristic",
        )
        .unwrap_or(false),
        cost_multiplier: json_string_compat(meta_value, "cost_multiplier", "costMultiplier")
            .unwrap_or_else(|| default_cost_multiplier.clone()),
        pricing_model_source: json_string_compat(
            meta_value,
            "pricing_model_source",
            "pricingModelSource",
        )
        .map(|value| normalize_pricing_model_source(&value))
        .unwrap_or_else(|| default_pricing_model_source.clone()),
        custom_headers: custom_headers_from_meta(meta_value),
        body_overrides: None,
        transform_options: None,
        model_rewrites: model_rewrites_from_meta(meta_value),
        model_service_tiers: model_service_tiers_from_meta(meta_value),
        declared_models: Vec::new(),
        fast_cost_multiplier: json_string_compat(
            meta_value,
            "fast_cost_multiplier",
            "fastCostMultiplier",
        )
        .filter(|value| !value.trim().is_empty()),
        ultrafast_cost_multiplier: json_string_compat(
            meta_value,
            "ultrafast_cost_multiplier",
            "ultrafastCostMultiplier",
        )
        .filter(|value| !value.trim().is_empty()),
        plugin_provider: meta_value
            .get("plugin_provider")
            .or_else(|| meta_value.get("pluginProvider"))
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
        skip_privacy: json_bool_compat(meta_value, "skip_privacy", "skipPrivacy")
            .unwrap_or(false),
        proxy: None,
    };
    if allow_reference_tool {
        apply_gateway_profile_reference_with_mode(cli_key, &mut meta, true);
    } else {
        apply_gateway_profile_reference(cli_key, &mut meta);
    }
    if meta.provider_type.is_none() {
        meta.provider_type = record
            .get("category")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
    }
    if meta.cost_multiplier.trim().is_empty() {
        meta.cost_multiplier = default_cost_multiplier;
    }
    if meta.pricing_model_source.trim().is_empty() {
        meta.pricing_model_source = default_pricing_model_source;
    }
    merge_model_catalog_image_capabilities(&mut meta, record.get("settings_config"));
    meta.declared_models = declared_models_from_settings(record.get("settings_config"));
    meta
}

/// Read the upstream model ids a provider declares: its `modelCatalog.models`
/// mapping rows, plus the default model its own Codex `config` points at.
///
/// Used by aggregate mode to decide which sites may serve a given model, as a
/// fallback or as a bare-model target. Providers without a declared catalog
/// (and without their own default model) return an empty list, which callers
/// treat as "offers nothing" and exclude.
///
/// This list is kept in step with the published Codex aggregate catalog
/// (`codex::commands::aggregate_site_model_specs`) on purpose: every model the
/// catalog publishes — including the hidden bare-name aliases Codex's
/// `spawn_agent` / `[agents]` defaults send — has to be accepted here, or Codex
/// would list a name this router then rejects. Do not widen it further to
/// `model_catalog_model_id` (it also accepts `id`/`name`/`modelId`) or to a
/// root-level `models` array: those are not part of the published catalog.
fn declared_models_from_settings(settings_config: Option<&Value>) -> Vec<String> {
    let Some(settings_config) = settings_config else {
        return Vec::new();
    };
    let settings_value = match settings_config {
        Value::String(text) => serde_json::from_str::<Value>(text).ok(),
        Value::Object(_) => Some(settings_config.clone()),
        _ => None,
    };
    settings_value
        .as_ref()
        .map(crate::coding::codex::commands::codex_declared_models_from_settings)
        .unwrap_or_default()
}

fn gateway_profile_reference_from_meta(value: &Value) -> Option<GatewayProviderProfileReference> {
    let reference = value
        .get("gateway_profile")
        .or_else(|| value.get("gatewayProfile"))?;
    let profile_id = json_string_compat(reference, "profile_id", "profileId")?;
    let endpoint_id = json_string_compat(reference, "endpoint_id", "endpointId")?;
    Some(GatewayProviderProfileReference {
        tool: json_value_string(reference, "tool"),
        profile_id,
        endpoint_id,
    })
}

fn apply_gateway_profile_reference(cli_key: GatewayCliKey, meta: &mut ProviderGatewayMeta) {
    apply_gateway_profile_reference_with_mode(cli_key, meta, false);
}

/// Apply `meta.gatewayProfile` using either the strict native CLI binding
/// (`allow_reference_tool == false`) or the declared-tool whitelist used by
/// plugin agent providers (`allow_reference_tool == true`).
fn apply_gateway_profile_reference_with_mode(
    cli_key: GatewayCliKey,
    meta: &mut ProviderGatewayMeta,
    allow_reference_tool: bool,
) {
    let Some(reference) = meta.gateway_profile.clone() else {
        return;
    };
    let Some(tool) = gateway_profile_resolution_tool(cli_key, &reference, allow_reference_tool)
    else {
        return;
    };
    let Some(catalog) = load_gateway_provider_profiles_for_runtime() else {
        return;
    };
    let Some((profile, endpoint)) = find_gateway_profile_endpoint(
        &catalog,
        &tool,
        reference.profile_id.trim(),
        reference.endpoint_id.trim(),
    ) else {
        return;
    };

    meta.provider_type = json_value_string(profile, "providerType");
    meta.api_format = json_value_string(endpoint, "apiFormat");
    meta.api_key_field = json_value_string(endpoint, "apiKeyField")
        .or_else(|| json_value_string(profile, "apiKeyField"));
    meta.reasoning_field = json_value_string(endpoint, "reasoningField")
        .or_else(|| json_value_string(profile, "reasoningField"));
    meta.default_max_tokens = json_i64_compat(endpoint, "default_max_tokens", "defaultMaxTokens")
        .or_else(|| json_i64_compat(profile, "default_max_tokens", "defaultMaxTokens"));
    meta.image_input_policy = json_value_string(endpoint, "imageInputPolicy")
        .or_else(|| json_value_string(profile, "imageInputPolicy"));
    meta.text_only_models = {
        let endpoint_models =
            json_string_vec_compat(endpoint, "text_only_models", "textOnlyModels");
        if endpoint_models.is_empty() {
            json_string_vec_compat(profile, "text_only_models", "textOnlyModels")
        } else {
            endpoint_models
        }
    };
    meta.image_capable_models = {
        let endpoint_models =
            json_string_vec_compat(endpoint, "image_capable_models", "imageCapableModels");
        if endpoint_models.is_empty() {
            json_string_vec_compat(profile, "image_capable_models", "imageCapableModels")
        } else {
            endpoint_models
        }
    };
    meta.allow_text_only_model_heuristic = json_bool_compat(
        endpoint,
        "allow_text_only_model_heuristic",
        "allowTextOnlyModelHeuristic",
    )
    .or_else(|| {
        json_bool_compat(
            profile,
            "allow_text_only_model_heuristic",
            "allowTextOnlyModelHeuristic",
        )
    })
    .unwrap_or(false);
    // `codexChatReasoning` is Codex-only. Native Codex routes may take it from
    // the profile; plugin agent routes only borrow a CLI pipeline and must not
    // inject it (generic inference from provider_type/api_format still runs
    // later).
    meta.codex_chat_reasoning = if !allow_reference_tool && tool == "codex" {
        codex_chat_reasoning_from_profile_value(endpoint)
            .or_else(|| codex_chat_reasoning_from_profile_value(profile))
    } else {
        None
    };
    // A profile endpoint owns its own reasoning dialect; a user opt-in left on
    // the record must not override the profile's `codexChatReasoning`.
    meta.preserve_reasoning_effort = None;
}

/// The profile tool key that resolves `meta.gatewayProfile`.
///
/// Native CLI routes must match the reference against their own catalog tool
/// (`Kimi` has none). Plugin agent routes borrow a CLI pipeline only for wire
/// conversion, so they use the record's declared tool after trim + lowercase,
/// and only when it passes the verified `SUPPORTED_PROFILE_TOOLS` whitelist.
fn gateway_profile_resolution_tool(
    cli_key: GatewayCliKey,
    reference: &GatewayProviderProfileReference,
    allow_reference_tool: bool,
) -> Option<String> {
    if allow_reference_tool {
        let tool = reference
            .tool
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if tool.is_empty() || !is_supported_profile_tool(&tool) {
            return None;
        }
        return Some(tool);
    }
    let expected_tool = gateway_profile_tool_for_cli(cli_key)?;
    if !gateway_profile_reference_matches_tool(reference, expected_tool) {
        return None;
    }
    Some(expected_tool.to_string())
}

/// Resolve the providerConfigs entry a gateway candidate should mirror.
///
/// Mirrors the CLI's own lookup chain used by the takeover patch
/// (`resolve_kimi_takeover_provider_key`): `defaultModelKey` ->
/// `modelCatalog.models[].provider` -> `providerConfigs[provider]`. Picking
/// the first `providerConfigs` entry blindly would point gateway traffic at
/// the wrong upstream when a record carries multiple providers. The returned
/// key is `None` when the chain is incomplete and the selection fell back to
/// the first entry — the takeover patch resolves the same incomplete chain to
/// the managed official key instead, so with multiple entries candidates and
/// the patch target may diverge for hand-edited records (both still route
/// through the gateway); callers log that case.
fn kimi_selected_provider_entry(settings: &Value) -> Option<(&Value, Option<String>)> {
    let provider_configs = settings.get("providerConfigs").and_then(Value::as_object)?;
    let provider_key = settings
        .get("defaultModelKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|model_key| {
            settings
                .pointer("/modelCatalog/models")
                .and_then(Value::as_array)
                .and_then(|models| {
                    models.iter().find(|model| {
                        model
                            .get("key")
                            .or_else(|| model.get("model"))
                            .and_then(Value::as_str)
                            == Some(model_key)
                    })
                })
                .and_then(|model| model.get("provider"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        });
    if let Some(key) = provider_key {
        if let Some(config) = provider_configs.get(key) {
            return Some((config, Some(key.to_string())));
        }
    }
    provider_configs
        .values()
        .next()
        .map(|config| (config, None))
}

#[derive(Debug, Clone, Default)]
struct GrokSelectedModel {
    model_id: Option<String>,
    base_url: Option<String>,
    api_backend: Option<String>,
    api_key: Option<String>,
}

fn grok_selected_model_from_settings(
    settings: &Value,
    config_toml: &str,
) -> Option<GrokSelectedModel> {
    if !config_toml.trim().is_empty() {
        if let Some(model) = grok_selected_model_from_toml(config_toml) {
            return Some(model);
        }
    }
    let default_key = settings
        .get("defaultModelKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let models = settings.pointer("/modelCatalog/models")?.as_array()?;
    let model = default_key
        .and_then(|key| {
            models.iter().find(|model| {
                model
                    .get("key")
                    .or_else(|| model.get("model"))
                    .and_then(Value::as_str)
                    == Some(key)
            })
        })
        .or_else(|| models.first())?;
    Some(GrokSelectedModel {
        model_id: json_value_string(model, "model").or_else(|| json_value_string(model, "key")),
        base_url: json_value_string(model, "baseUrl")
            .or_else(|| json_value_string(model, "base_url")),
        api_backend: json_value_string(model, "apiBackend")
            .or_else(|| json_value_string(model, "api_backend")),
        api_key: json_value_string(model, "apiKey").or_else(|| json_value_string(model, "api_key")),
    })
}

fn grok_selected_model_from_toml(config_toml: &str) -> Option<GrokSelectedModel> {
    let document = config_toml.parse::<toml_edit::DocumentMut>().ok()?;
    let root = document.as_table();
    let default_key = root
        .get("models")
        .and_then(toml_edit::Item::as_table)
        .and_then(|models| models.get("default"))
        .and_then(toml_edit::Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let models = root.get("model").and_then(toml_edit::Item::as_table)?;
    let table = default_key
        .and_then(|key| models.get(key))
        .and_then(toml_edit::Item::as_table)
        .or_else(|| models.iter().find_map(|(_, item)| item.as_table()))?;
    let string = |key: &str| {
        table
            .get(key)
            .and_then(toml_edit::Item::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Some(GrokSelectedModel {
        model_id: string("model").or_else(|| default_key.map(str::to_string)),
        base_url: string("base_url"),
        api_backend: string("api_backend"),
        api_key: string("api_key"),
    })
}

fn gateway_profile_reference_matches_tool(
    reference: &GatewayProviderProfileReference,
    expected_tool: &str,
) -> bool {
    reference
        .tool
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none_or(|tool| tool.eq_ignore_ascii_case(expected_tool))
}

fn codex_chat_reasoning_from_profile_value(value: &Value) -> Option<CodexChatReasoningMeta> {
    value
        .get("codex_chat_reasoning")
        .or_else(|| value.get("codexChatReasoning"))
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

/// Resolve provider-level custom header overrides from persisted meta.
///
/// Reads `customHeaders` (or snake `custom_headers`) as an array of
/// `CustomHeaderOverride`. For pre-upgrade configs the legacy
/// `customUserAgent`/`custom_user_agent` string is folded into a single
/// `set` row on `User-Agent` — this is a read-only migration; the write
/// path only ever persists `customHeaders`, so a saved record stops
/// carrying the legacy key after its next edit.
fn custom_headers_from_meta(meta_value: &Value) -> Option<Vec<CustomHeaderOverride>> {
    let from_array = meta_value
        .get("custom_headers")
        .or_else(|| meta_value.get("customHeaders"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    serde_json::from_value::<CustomHeaderOverride>(item.clone()).ok()
                })
                .collect::<Vec<_>>()
        });
    if let Some(headers) = from_array {
        if !headers.is_empty() {
            return Some(headers);
        }
    }
    // Read-only legacy fallback: synthesize a `set` row from customUserAgent.
    json_string_compat(meta_value, "custom_user_agent", "customUserAgent").map(|user_agent| {
        vec![CustomHeaderOverride {
            op: "set".to_string(),
            name: "User-Agent".to_string(),
            value: user_agent,
            ..Default::default()
        }]
    })
}

fn model_rewrites_from_meta(meta_value: &Value) -> Option<Vec<ModelRewriteRule>> {
    let rewrites = meta_value
        .get("model_rewrites")
        .or_else(|| meta_value.get("modelRewrites"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value::<ModelRewriteRule>(item.clone()).ok())
                .filter(|rule| !rule.from.trim().is_empty() && !rule.to.trim().is_empty())
                .collect::<Vec<_>>()
        })?;
    if rewrites.is_empty() {
        None
    } else {
        Some(rewrites)
    }
}

fn model_rewrite_rules_from_meta(meta: &ProviderGatewayMeta) -> Vec<ModelRewriteRule> {
    meta.model_rewrites.clone().unwrap_or_default()
}

/// Read the provider's per-model service (speed) tier overrides (issue #414).
///
/// Blank model names and tiers the gateway does not recognize as premium are
/// dropped here so the runtime never re-validates; the tier is kept as the wire
/// value (`priority` / `ultrafast`) and forwarded verbatim.
fn model_service_tiers_from_meta(meta_value: &Value) -> Option<Vec<ModelServiceTierRule>> {
    let rules = meta_value
        .get("model_service_tiers")
        .or_else(|| meta_value.get("modelServiceTiers"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    serde_json::from_value::<ModelServiceTierRule>(item.clone()).ok()
                })
                .filter(|rule| {
                    !rule.model.trim().is_empty()
                        && normalize_service_tier(&rule.service_tier).is_some()
                })
                .collect::<Vec<_>>()
        })?;
    if rules.is_empty() {
        None
    } else {
        Some(rules)
    }
}

fn json_bool_compat(value: &Value, snake_key: &str, camel_key: &str) -> Option<bool> {
    value
        .get(snake_key)
        .or_else(|| value.get(camel_key))
        .and_then(json_bool_value)
}

fn json_i64_compat(value: &Value, snake_key: &str, camel_key: &str) -> Option<i64> {
    value
        .get(snake_key)
        .or_else(|| value.get(camel_key))
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str()?.trim().parse::<i64>().ok())
        })
}

fn json_string_vec_compat(value: &Value, snake_key: &str, camel_key: &str) -> Vec<String> {
    value
        .get(snake_key)
        .or_else(|| value.get(camel_key))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn merge_model_catalog_image_capabilities(
    meta: &mut ProviderGatewayMeta,
    settings_config: Option<&Value>,
) {
    let Some(settings_config) = settings_config else {
        return;
    };
    let settings_value = match settings_config {
        Value::String(text) => serde_json::from_str::<Value>(text).ok(),
        Value::Object(_) => Some(settings_config.clone()),
        _ => None,
    };
    let Some(settings_value) = settings_value else {
        return;
    };
    let Some(models) = settings_value
        .get("modelCatalog")
        .and_then(|catalog| catalog.get("models"))
        .or_else(|| settings_value.get("models"))
        .and_then(Value::as_array)
    else {
        return;
    };

    for model in models {
        let Some(model_id) = model_catalog_model_id(model) else {
            continue;
        };
        match model_catalog_image_support(model) {
            Some(true) => push_unique_string(&mut meta.image_capable_models, model_id),
            Some(false) => push_unique_string(&mut meta.text_only_models, model_id),
            None => {}
        }
    }
}

fn model_catalog_model_id(model: &Value) -> Option<String> {
    [
        model.get("model"),
        model.get("id"),
        model.get("name"),
        model.get("modelId"),
        model.get("model_id"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
    .map(str::trim)
    .filter(|value| !value.is_empty())
    .map(str::to_string)
}

fn model_catalog_image_support(model: &Value) -> Option<bool> {
    if let Some(value) = model
        .get("supportsImage")
        .or_else(|| model.get("supports_image"))
        .or_else(|| model.get("vision"))
        .or_else(|| model.get("attachment"))
        .and_then(Value::as_bool)
    {
        return Some(value);
    }
    [
        model.get("input"),
        model.pointer("/modalities/input"),
        model.get("inputModalities"),
        model.get("input_modalities"),
    ]
    .into_iter()
    .flatten()
    .find_map(input_modalities_support_image)
}

fn input_modalities_support_image(value: &Value) -> Option<bool> {
    let modalities = value.as_array()?;
    Some(modalities.iter().any(|item| {
        item.as_str()
            .map(str::trim)
            .is_some_and(|item| item.eq_ignore_ascii_case("image"))
    }))
}

fn push_unique_string(items: &mut Vec<String>, item: String) {
    if !items.iter().any(|existing| existing == &item) {
        items.push(item);
    }
}

fn claude_target_protocol(meta: &ProviderGatewayMeta, settings: &Value) -> AiProtocol {
    meta.api_format
        .as_deref()
        .and_then(AiProtocol::from_api_format)
        .or_else(|| {
            json_value_string(settings, "api_format")
                .and_then(|value| AiProtocol::from_api_format(&value))
        })
        .or_else(|| {
            json_value_string(settings, "apiFormat")
                .and_then(|value| AiProtocol::from_api_format(&value))
        })
        .or_else(|| {
            settings
                .get("openrouter_compat_mode")
                .and_then(json_bool_value)
                .filter(|enabled| *enabled)
                .map(|_| AiProtocol::OpenAiChat)
        })
        .unwrap_or(AiProtocol::AnthropicMessages)
}

fn codex_target_protocol(
    meta: &ProviderGatewayMeta,
    settings: &Value,
    base_url: &str,
) -> AiProtocol {
    meta.api_format
        .as_deref()
        .and_then(AiProtocol::from_api_format)
        .or_else(|| {
            json_value_string(settings, "api_format")
                .and_then(|value| AiProtocol::from_api_format(&value))
        })
        .or_else(|| {
            json_value_string(settings, "apiFormat")
                .and_then(|value| AiProtocol::from_api_format(&value))
        })
        .or_else(|| {
            codex_wire_api_from_settings(settings)
                .and_then(|value| AiProtocol::from_api_format(&value))
        })
        .unwrap_or_else(|| {
            if is_chat_completions_url(base_url) {
                AiProtocol::OpenAiChat
            } else {
                AiProtocol::OpenAiResponses
            }
        })
}

fn gemini_target_protocol(meta: &ProviderGatewayMeta, settings: &Value) -> AiProtocol {
    meta.api_format
        .as_deref()
        .and_then(AiProtocol::from_api_format)
        .or_else(|| {
            json_value_string(settings, "api_format")
                .and_then(|value| AiProtocol::from_api_format(&value))
        })
        .or_else(|| {
            json_value_string(settings, "apiFormat")
                .and_then(|value| AiProtocol::from_api_format(&value))
        })
        .unwrap_or(AiProtocol::GeminiNative)
}

fn codex_wire_api_from_settings(settings: &Value) -> Option<String> {
    settings
        .get("config")
        .and_then(Value::as_str)
        .and_then(super::super::provider_protocol::codex_wire_api_from_config)
}

fn is_chat_completions_url(url: &str) -> bool {
    let normalized = url.trim_end_matches('/').to_ascii_lowercase();
    normalized.ends_with("/chat/completions") || normalized.contains("/chat/completions?")
}

fn claude_auth_from_settings(
    env: Option<&serde_json::Map<String, Value>>,
    settings: &Value,
    target_protocol: AiProtocol,
    api_key_field: Option<&str>,
    provider_name: &str,
) -> Result<(String, ProviderAuthStrategy), String> {
    let candidates: &[&str] = match target_protocol {
        AiProtocol::GeminiNative => &[
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
        ],
        AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => &[
            "OPENAI_API_KEY",
            "OPENROUTER_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
        ],
        AiProtocol::AnthropicMessages => &["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"],
    };

    for key_name in candidates {
        if let Some(api_key) = json_object_string(env, key_name) {
            let default_strategy = match (*key_name, target_protocol) {
                ("ANTHROPIC_AUTH_TOKEN", AiProtocol::AnthropicMessages) => {
                    ProviderAuthStrategy::Bearer
                }
                (_, AiProtocol::AnthropicMessages) => ProviderAuthStrategy::AnthropicApiKey,
                (_, AiProtocol::GeminiNative) => gemini_auth_strategy(&api_key),
                _ => ProviderAuthStrategy::Bearer,
            };
            return Ok((
                api_key.clone(),
                auth_strategy_for_target_protocol(
                    target_protocol,
                    api_key_field,
                    &api_key,
                    default_strategy,
                ),
            ));
        }
    }

    if let Some(api_key) =
        json_value_string(settings, "apiKey").or_else(|| json_value_string(settings, "api_key"))
    {
        let default_strategy = match target_protocol {
            AiProtocol::AnthropicMessages => ProviderAuthStrategy::AnthropicApiKey,
            AiProtocol::GeminiNative => gemini_auth_strategy(&api_key),
            AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => ProviderAuthStrategy::Bearer,
        };
        return Ok((
            api_key.clone(),
            auth_strategy_for_target_protocol(
                target_protocol,
                api_key_field,
                &api_key,
                default_strategy,
            ),
        ));
    }

    Err(format!(
        "Claude provider '{}' has no API key",
        provider_name
    ))
}

fn gemini_auth_from_settings(
    env: Option<&serde_json::Map<String, Value>>,
    settings: &Value,
    target_protocol: AiProtocol,
    api_key_field: Option<&str>,
    provider_name: &str,
) -> Result<(String, ProviderAuthStrategy), String> {
    let candidates: &[&str] = match target_protocol {
        AiProtocol::AnthropicMessages => &[
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
        ],
        AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => {
            &["OPENAI_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY"]
        }
        AiProtocol::GeminiNative => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
    };

    for key_name in candidates {
        if let Some(api_key) = json_object_string(env, key_name) {
            let default_strategy = match (*key_name, target_protocol) {
                ("ANTHROPIC_AUTH_TOKEN", AiProtocol::AnthropicMessages) => {
                    ProviderAuthStrategy::Bearer
                }
                (_, AiProtocol::AnthropicMessages) => ProviderAuthStrategy::AnthropicApiKey,
                (_, AiProtocol::GeminiNative) => gemini_auth_strategy(&api_key),
                _ => ProviderAuthStrategy::Bearer,
            };
            return Ok((
                api_key.clone(),
                auth_strategy_for_target_protocol(
                    target_protocol,
                    api_key_field,
                    &api_key,
                    default_strategy,
                ),
            ));
        }
    }

    if let Some(api_key) =
        json_value_string(settings, "apiKey").or_else(|| json_value_string(settings, "api_key"))
    {
        let default_strategy = match target_protocol {
            AiProtocol::AnthropicMessages => ProviderAuthStrategy::AnthropicApiKey,
            AiProtocol::GeminiNative => gemini_auth_strategy(&api_key),
            AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => ProviderAuthStrategy::Bearer,
        };
        return Ok((
            api_key.clone(),
            auth_strategy_for_target_protocol(
                target_protocol,
                api_key_field,
                &api_key,
                default_strategy,
            ),
        ));
    }

    Err(format!(
        "Gemini CLI provider '{}' has no API key",
        provider_name
    ))
}

fn auth_strategy_for_target_protocol(
    target_protocol: AiProtocol,
    api_key_field: Option<&str>,
    api_key: &str,
    default_strategy: ProviderAuthStrategy,
) -> ProviderAuthStrategy {
    if let Some(strategy) = auth_strategy_from_api_key_field(api_key_field) {
        return strategy;
    }

    match target_protocol {
        AiProtocol::AnthropicMessages => default_strategy,
        AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => ProviderAuthStrategy::Bearer,
        AiProtocol::GeminiNative => gemini_auth_strategy(api_key),
    }
}

fn auth_strategy_from_api_key_field(value: Option<&str>) -> Option<ProviderAuthStrategy> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "authorization" | "bearer" | "auth_token" | "anthropic_auth_token" => {
            Some(ProviderAuthStrategy::Bearer)
        }
        "x-api-key" | "api_key" | "anthropic_api_key" => {
            Some(ProviderAuthStrategy::AnthropicApiKey)
        }
        "x-goog-api-key" | "google_api_key" | "gemini_api_key" => {
            Some(ProviderAuthStrategy::GoogleApiKey)
        }
        "google_oauth" | "oauth" => Some(ProviderAuthStrategy::GoogleOAuth),
        _ => None,
    }
}

fn gemini_auth_strategy(api_key: &str) -> ProviderAuthStrategy {
    let trimmed = api_key.trim();
    if trimmed.starts_with("ya29.") {
        return ProviderAuthStrategy::GoogleOAuth;
    }
    if trimmed.starts_with('{')
        && serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|value| {
                value
                    .get("access_token")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            })
            .is_some()
    {
        return ProviderAuthStrategy::GoogleOAuth;
    }
    ProviderAuthStrategy::GoogleApiKey
}

fn parse_json_config(raw: &str, label: &str) -> Result<Value, String> {
    serde_json::from_str(raw).map_err(|error| format!("Failed to parse {label}: {error}"))
}

fn claude_model_mapping_from_settings(settings: &Value) -> UpstreamModelMapping {
    let env = settings.get("env").and_then(Value::as_object);
    UpstreamModelMapping {
        default_model: json_value_string(settings, "model")
            .or_else(|| json_object_string(env, "ANTHROPIC_MODEL")),
        haiku_model: json_value_string(settings, "haikuModel")
            .or_else(|| json_object_string(env, "ANTHROPIC_DEFAULT_HAIKU_MODEL")),
        sonnet_model: json_value_string(settings, "sonnetModel")
            .or_else(|| json_object_string(env, "ANTHROPIC_DEFAULT_SONNET_MODEL")),
        opus_model: json_value_string(settings, "opusModel")
            .or_else(|| json_object_string(env, "ANTHROPIC_DEFAULT_OPUS_MODEL")),
        fable_model: json_value_string(settings, "fableModel")
            .or_else(|| json_object_string(env, "ANTHROPIC_DEFAULT_FABLE_MODEL")),
        reasoning_model: json_value_string(settings, "reasoningModel")
            .or_else(|| json_object_string(env, "ANTHROPIC_REASONING_MODEL")),
        ..UpstreamModelMapping::default()
    }
}

/// Claude Desktop model mapping. Starts from env/settings defaults (for the
/// `model` fallback + reasoning slot) then overlays the role routes stored in
/// `meta.claudeDesktopModelRoutes` — the single source of truth that also
/// drives the 3P profile's `inferenceModels`. The 3P app only ever sends the
/// claude-safe route IDs (`claude-sonnet-5` …), so the gateway rewrites them to
/// the real upstream models via this mapping.
fn claude_desktop_model_mapping(meta: &Option<Value>, settings: &Value) -> UpstreamModelMapping {
    let mut mapping = claude_model_mapping_from_settings(settings);
    let Some(routes) = meta
        .as_ref()
        .and_then(|m| {
            m.get("claudeDesktopModelRoutes")
                .or_else(|| m.get("claude_desktop_model_routes"))
        })
        .and_then(Value::as_object)
    else {
        return mapping;
    };
    for (route_id, route) in routes {
        let Some(model) = route
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
        else {
            continue;
        };
        let id = route_id.to_ascii_lowercase();
        if id.contains("sonnet") {
            mapping.sonnet_model = Some(model.to_string());
        } else if id.contains("opus") {
            mapping.opus_model = Some(model.to_string());
        } else if id.contains("fable") {
            mapping.fable_model = Some(model.to_string());
        } else if id.contains("haiku") {
            mapping.haiku_model = Some(model.to_string());
        }
    }
    mapping
}

pub(super) fn json_object_string(
    object: Option<&serde_json::Map<String, Value>>,
    key: &str,
) -> Option<String> {
    object
        .and_then(|object| object.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub(crate) fn codex_base_url_from_config(config_toml: &str) -> Option<String> {
    super::super::provider_protocol::codex_base_url_from_config(config_toml)
}

fn codex_model_from_config(config_toml: &str) -> Option<String> {
    super::super::provider_protocol::codex_model_from_config(config_toml)
}

fn codex_auto_review_model_from_settings(settings: &Value) -> Option<String> {
    settings
        .get("autoReviewModelOverride")
        .or_else(|| settings.get("auto_review_model_override"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

// Match the Codex module's legacy modelCatalog row-level override.
// This covers short-lived drafts and older provider records.
fn codex_auto_review_model_from_catalog(catalog: &Value) -> Option<String> {
    let models = catalog.get("models").and_then(|m| m.as_array())?;
    for item in models {
        if let Some(legacy) = item
            .get("autoReviewModelOverride")
            .or_else(|| item.get("auto_review_model_override"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
        {
            return Some(legacy);
        }
    }
    None
}

/// Ignore a stale `auto_review_model` when the provider maintains a non-empty
/// `modelCatalog`: the override must name a catalog model or the provider's own
/// default model, otherwise failover falls back to `default_model`.
fn validate_codex_auto_review_model(
    auto_review_model: Option<String>,
    settings: &Value,
    default_model: Option<&str>,
) -> Option<String> {
    let model = auto_review_model?;
    let catalog_models: std::collections::BTreeSet<String> = settings
        .get("modelCatalog")
        .and_then(|catalog| catalog.get("models"))
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|item| item.get("model").and_then(Value::as_str))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if catalog_models.is_empty()
        || catalog_models.contains(&model)
        || default_model == Some(model.as_str())
    {
        return Some(model);
    }
    None
}

/// Parse the provider's per-task auxiliary routes. Unknown tasks and malformed
/// entries are ignored: the field is user intent, and a typo must not break the
/// whole provider channel.
fn codex_auxiliary_models_from_settings(
    settings: &Value,
) -> std::collections::BTreeMap<String, super::compat::codex_aux_task::CodexAuxiliaryModelRoute> {
    use super::compat::codex_aux_task::CodexAuxiliaryModelRoute;

    const TASKS: [&str; 5] = ["title", "description", "summary", "prediction", "memory"];
    let Some(object) = settings
        .get("auxiliaryModels")
        .or_else(|| settings.get("auxiliary_models"))
        .and_then(Value::as_object)
    else {
        return std::collections::BTreeMap::new();
    };

    let mut routes = std::collections::BTreeMap::new();
    for task in TASKS {
        let Some(raw) = object.get(task) else {
            continue;
        };
        match raw.get("mode").and_then(Value::as_str) {
            Some("main") => {
                routes.insert(task.to_string(), CodexAuxiliaryModelRoute::Main);
            }
            Some("model") => {
                let Some(model) = raw
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                routes.insert(
                    task.to_string(),
                    CodexAuxiliaryModelRoute::Model {
                        model: model.to_string(),
                    },
                );
            }
            _ => {}
        }
    }
    routes
}

/// Read the native `[memories]` model names from the provider TOML. These are
/// user-configured and must not be auto-fallback-rewritten by the gateway.
fn codex_native_memory_models_from_config(config_toml: &str) -> Vec<String> {
    let Ok(value) = config_toml.parse::<toml::Value>() else {
        return Vec::new();
    };
    let Some(memories) = value.get("memories").and_then(toml::Value::as_table) else {
        return Vec::new();
    };
    let mut models = ["extract_model", "consolidation_model"]
        .iter()
        .filter_map(|key| memories.get(*key).and_then(toml::Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    models.sort();
    models.dedup();
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a single/failover selection with the aggregate fields defaulted.
    fn selection_for(
        mode: GatewayProxyMode,
        primary_provider_id: &str,
    ) -> GatewayProviderSelection {
        GatewayProviderSelection {
            mode,
            primary_provider_id: primary_provider_id.to_string(),
            aggregate_provider_ids: Vec::new(),
            aggregate_separator:
                crate::coding::proxy_gateway::cli_proxy::manifest::AGGREGATE_DEFAULT_SEPARATOR
                    .to_string(),
            aggregate_aliases: std::collections::BTreeMap::new(),
            aggregate_naming: AggregateNamingMode::default(),
            aggregate_subagent_exposed_models: Vec::new(),
            aggregate_slug_table: Vec::new(),
            // Single/failover selections never reach the aggregate gate, so the
            // value is irrelevant; `true` keeps the helper reading as "no
            // aggregate policy applied".
            cross_site_failover: true,
        }
    }

    fn provider(name: &str, sort_index: Option<i32>) -> UpstreamProvider {
        UpstreamProvider {
            supports_websockets: None,
            cli_key: GatewayCliKey::Claude,
            id: name.to_string(),
            name: name.to_string(),
            base_url: "https://api.example.com".to_string(),
            api_key: "key".to_string(),
            target_protocol: AiProtocol::AnthropicMessages,
            auth_strategy: ProviderAuthStrategy::AnthropicApiKey,
            is_full_url: false,
            sort_index,
            meta: ProviderGatewayMeta::default(),
            model_mapping: UpstreamModelMapping::default(),

            custom_path: None,
            plugin_provider: None,
        }
    }

    fn aggregate_selection(ids: &[&str], separator: &str) -> GatewayProviderSelection {
        GatewayProviderSelection {
            mode: GatewayProxyMode::Aggregate,
            primary_provider_id: ids.first().copied().unwrap_or_default().to_string(),
            aggregate_provider_ids: ids.iter().map(|id| id.to_string()).collect(),
            aggregate_separator: separator.to_string(),
            aggregate_aliases: std::collections::BTreeMap::new(),
            aggregate_naming: AggregateNamingMode::default(),
            aggregate_subagent_exposed_models: Vec::new(),
            aggregate_slug_table: Vec::new(),
            cross_site_failover: true,
        }
    }

    #[test]
    fn declared_models_follow_the_published_codex_catalog() {
        // The aggregate catalog publishes each site's own default model as a
        // hidden bare-name alias, so the router has to accept that name here or
        // Codex would offer a name that then 404s.
        let settings = serde_json::json!({
            "config": "model = \"gpt-6-astra\"\nmodel_provider = \"custom\"\n",
            "modelCatalog": { "models": [{ "model": "deepseek-v4.1-flash" }] },
        });
        assert_eq!(
            declared_models_from_settings(Some(&settings)),
            vec!["deepseek-v4.1-flash", "gpt-6-astra"]
        );

        // A mapping row that already declares the default model is not repeated.
        let mapped = serde_json::json!({
            "config": "model = \"gpt-6-astra\"\n",
            "modelCatalog": { "models": [{ "model": "gpt-6-astra" }] },
        });
        assert_eq!(
            declared_models_from_settings(Some(&mapped)),
            vec!["gpt-6-astra"]
        );

        // No mapping and no default model still means "offers nothing".
        assert!(declared_models_from_settings(Some(&serde_json::json!({}))).is_empty());
    }

    #[test]
    fn declared_models_match_aggregate_catalog_when_legacy_root_models_are_present() {
        let settings = serde_json::json!({
            "autoReviewModelOverride": "review-model",
            "models": [{ "model": "legacy-root-model" }],
            "config": "model = \"default-model\"\nmodel_provider = \"custom\"\n"
        });
        let settings_text = serde_json::to_string(&settings).unwrap();
        let catalog_models = crate::coding::codex::commands::codex_aggregate_declared_bare_models(
            &[("site-a".to_string(), "Site A".to_string(), settings.clone())],
        );

        // The aggregate catalog is built from `modelCatalog.models` plus the
        // config default. A legacy root-level `models` array is not published,
        // so runtime membership must not accept it either.
        assert_eq!(catalog_models, vec!["default-model".to_string()]);
        assert_eq!(
            declared_models_from_settings(Some(&serde_json::Value::String(settings_text))),
            catalog_models
        );
    }

    #[test]
    fn aggregate_selection_keeps_every_candidate() {
        let providers = vec![
            provider("site-a", Some(10)),
            provider("site-b", Some(20)),
            provider("site-c", Some(30)),
        ];

        let selection = aggregate_selection(&["site-c", "site-a"], ".");
        let selected = apply_provider_selection(providers, Some(&selection)).unwrap();

        // Selected sites are promoted in the user's order; the rest stay as
        // fallbacks instead of being dropped.
        let ids: Vec<&str> = selected.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["site-c", "site-a", "site-b"]);
    }

    #[test]
    fn aggregate_selection_without_sites_keeps_candidates_in_order() {
        let providers = vec![provider("site-a", Some(10)), provider("site-b", Some(20))];

        let selection = aggregate_selection(&[], ".");
        let selected = apply_provider_selection(providers, Some(&selection)).unwrap();

        let ids: Vec<&str> = selected.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["site-a", "site-b"]);
    }

    #[test]
    fn aggregate_selection_ignores_unknown_site_ids() {
        let providers = vec![provider("site-a", Some(10))];

        let selection = aggregate_selection(&["missing", "site-a"], ".");
        let selected = apply_provider_selection(providers, Some(&selection)).unwrap();

        let ids: Vec<&str> = selected.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["site-a"]);
    }

    #[test]
    fn aggregate_route_splits_site_prefix() {
        let providers = vec![provider("site1", None), provider("site2", None)];

        let route = resolve_aggregate_route("site1/deepseek-v4-flash", "/", &providers);

        assert_eq!(route.site_id.as_deref(), Some("site1"));
        assert_eq!(route.upstream_model, "deepseek-v4-flash");
    }

    #[test]
    fn aggregate_route_uses_default_dot_separator() {
        let providers = vec![provider("76a6ef74", None)];

        let route = resolve_aggregate_route(
            "76a6ef74.deepseek-v4.1-flash-expires-on-0910",
            ".",
            &providers,
        );

        assert_eq!(route.site_id.as_deref(), Some("76a6ef74"));
        // Only the site prefix is stripped; dots inside the model name survive.
        assert_eq!(route.upstream_model, "deepseek-v4.1-flash-expires-on-0910");
    }

    #[test]
    fn aggregate_route_handles_dashed_and_underscored_site_ids() {
        let providers = vec![provider("nofx-a656", None), provider("site_2", None)];

        let dash = resolve_aggregate_route("nofx-a656.gpt-5.6-sol", ".", &providers);
        assert_eq!(dash.site_id.as_deref(), Some("nofx-a656"));
        assert_eq!(dash.upstream_model, "gpt-5.6-sol");

        let underscore = resolve_aggregate_route("site_2.glm-5.3-flash", ".", &providers);
        assert_eq!(underscore.site_id.as_deref(), Some("site_2"));
        assert_eq!(underscore.upstream_model, "glm-5.3-flash");
    }

    #[test]
    fn aggregate_route_falls_back_to_bare_model_without_prefix() {
        let providers = vec![provider("site1", None)];

        let route = resolve_aggregate_route("deepseek-v4-flash", ".", &providers);

        assert_eq!(route.site_id, None);
        assert_eq!(route.upstream_model, "deepseek-v4-flash");
    }

    #[test]
    fn aggregate_route_ignores_unknown_site_prefix() {
        let providers = vec![provider("site1", None)];

        // `site9` is not a candidate, so the whole string stays as the model
        // name and the caller resolves it by declared catalog membership.
        let route = resolve_aggregate_route("site9.deepseek-v4-flash", ".", &providers);

        assert_eq!(route.site_id, None);
        assert_eq!(route.upstream_model, "site9.deepseek-v4-flash");
    }

    #[test]
    fn aggregate_route_requires_separator_after_site_id() {
        let providers = vec![provider("site1", None)];

        // No separator between site id and model: not a prefixed request.
        let route = resolve_aggregate_route("site1deepseek", ".", &providers);

        assert_eq!(route.site_id, None);
    }

    #[test]
    fn aggregate_route_rejects_empty_model_after_separator() {
        let providers = vec![provider("site1", None)];

        let route = resolve_aggregate_route("site1.", ".", &providers);

        assert_eq!(route.site_id, None);
    }

    #[test]
    fn aggregate_route_supports_custom_separator() {
        let providers = vec![provider("site1", None)];

        let route = resolve_aggregate_route("site1>deepseek-v4-flash", ">", &providers);

        assert_eq!(route.site_id.as_deref(), Some("site1"));
        assert_eq!(route.upstream_model, "deepseek-v4-flash");
    }

    #[test]
    fn aggregate_route_replays_the_persisted_slug_table_when_a_site_is_gone() {
        // `model_only` published m / m#2 / m#3 for site-a..c. site-b is no longer
        // an enabled candidate when the request arrives: rebuilding the table
        // would renumber m#2 onto site-c, so the persisted table must win.
        let providers = vec![provider("site-a", Some(10)), provider("site-c", Some(30))];
        let mut selection = aggregate_selection(&["site-a", "site-b", "site-c"], ".");
        selection.aggregate_naming = AggregateNamingMode::ModelOnly;
        selection.aggregate_slug_table = vec![
            AggregateSlugEntry {
                site_id: "site-a".to_string(),
                upstream_model: "m".to_string(),
                slug: "m".to_string(),
            },
            AggregateSlugEntry {
                site_id: "site-b".to_string(),
                upstream_model: "m".to_string(),
                slug: "m#2".to_string(),
            },
            AggregateSlugEntry {
                site_id: "site-c".to_string(),
                upstream_model: "m".to_string(),
                slug: "m#3".to_string(),
            },
        ];

        let route = resolve_aggregate_route_with_selection("m#2", &selection, &providers).unwrap();

        assert_eq!(route.site_id.as_deref(), Some("site-b"));
        assert_eq!(route.upstream_model, "m");
        assert!(route.explicit);
    }

    #[test]
    fn aggregate_separator_validation_rejects_ambiguous_values() {
        assert!(
            super::super::super::cli_proxy::manifest::validate_aggregate_separator(".").is_ok()
        );
        assert!(
            super::super::super::cli_proxy::manifest::validate_aggregate_separator("/").is_ok()
        );
        assert!(
            super::super::super::cli_proxy::manifest::validate_aggregate_separator("").is_err()
        );
        assert!(
            super::super::super::cli_proxy::manifest::validate_aggregate_separator("-").is_err()
        );
        assert!(
            super::super::super::cli_proxy::manifest::validate_aggregate_separator("_").is_err()
        );
        assert!(
            super::super::super::cli_proxy::manifest::validate_aggregate_separator("a").is_err()
        );
    }

    #[test]
    fn candidate_providers_keep_topmost_sort_index_first() {
        let mut providers = vec![
            provider("third", Some(30)),
            provider("first", Some(10)),
            provider("second", Some(20)),
        ];

        sort_candidate_providers(&mut providers);

        let names: Vec<&str> = providers
            .iter()
            .map(|provider| provider.name.as_str())
            .collect();
        assert_eq!(names, vec!["first", "second", "third"]);
    }

    #[test]
    fn grok_selected_model_uses_default_toml_table() {
        let config = r#"
[models]
default = "custom"

[model.other]
model = "other-upstream"
base_url = "https://other.example.com/v1"
api_backend = "chat_completions"

[model.custom]
model = "custom-upstream"
base_url = "https://custom.example.com/v1"
api_backend = "messages"
api_key = "secret"
"#;
        let selected = grok_selected_model_from_toml(config).expect("selected model");
        assert_eq!(selected.model_id.as_deref(), Some("custom-upstream"));
        assert_eq!(
            selected.base_url.as_deref(),
            Some("https://custom.example.com/v1")
        );
        assert_eq!(selected.api_backend.as_deref(), Some("messages"));
        assert_eq!(selected.api_key.as_deref(), Some("secret"));
    }

    #[test]
    fn none_sort_index_treated_as_zero_matching_frontend() {
        let mut providers = vec![provider("second", Some(1)), provider("first", None)];

        sort_candidate_providers(&mut providers);

        let names: Vec<&str> = providers
            .iter()
            .map(|provider| provider.name.as_str())
            .collect();
        assert_eq!(names, vec!["first", "second"]);
    }

    #[test]
    fn single_selection_returns_only_primary_provider() {
        let providers = vec![
            provider("first", Some(10)),
            provider("primary", Some(20)),
            provider("third", Some(30)),
        ];
        let selection = selection_for(GatewayProxyMode::Single, "primary");

        let selected = apply_provider_selection(providers, Some(&selection)).unwrap();

        let names: Vec<&str> = selected
            .iter()
            .map(|provider| provider.name.as_str())
            .collect();
        assert_eq!(names, vec!["primary"]);
    }

    #[test]
    fn failover_selection_promotes_primary_provider_to_p0() {
        let providers = vec![
            provider("first", Some(10)),
            provider("primary", Some(20)),
            provider("third", Some(30)),
        ];
        let selection = selection_for(GatewayProxyMode::Failover, "primary");

        let selected = apply_provider_selection(providers, Some(&selection)).unwrap();

        let names: Vec<&str> = selected
            .iter()
            .map(|provider| provider.name.as_str())
            .collect();
        assert_eq!(names, vec!["primary", "first", "third"]);
    }

    #[test]
    fn failover_selection_keeps_sorted_order_when_primary_is_missing() {
        let providers = vec![provider("first", Some(10)), provider("second", Some(20))];
        let selection = selection_for(GatewayProxyMode::Failover, "missing");

        let selected = apply_provider_selection(providers, Some(&selection)).unwrap();

        let names: Vec<&str> = selected
            .iter()
            .map(|provider| provider.name.as_str())
            .collect();
        assert_eq!(names, vec!["first", "second"]);
    }

    #[test]
    fn kimi_provider_without_api_key_is_skipped_not_error() {
        // Adopted official-OAuth setups (credentials live outside config.toml)
        // carry no resolvable API key; they must not fail the whole candidate
        // list and turn the CLI takeover status into an error.
        let record = serde_json::json!({
            "id": "p1",
            "name": "Adopted Local",
            "category": "custom",
            "settings_config": serde_json::json!({
                "auth": {},
                "defaultModelKey": "kimi-code/k3",
                "providerConfigs": { "kimi-official": { "type": "kimi" } }
            })
            .to_string(),
            "sort_index": 0,
            "is_disabled": false,
        });
        let result =
            provider_from_record(GatewayCliKey::Kimi, record, None).expect("skip must not error");
        assert!(result.is_none());
    }

    #[test]
    fn kimi_provider_falls_back_to_provider_config_api_key() {
        let record = serde_json::json!({
            "id": "p2",
            "name": "Relay",
            "category": "custom",
            "settings_config": serde_json::json!({
                "auth": {},
                "defaultModelKey": "relay/k3",
                "providerConfigs": {
                    "relay": {
                        "type": "openai",
                        "base_url": "https://relay.example.com/v1",
                        "api_key": "sk-relay"
                    }
                }
            })
            .to_string(),
            "sort_index": 0,
        });
        let result = provider_from_record(GatewayCliKey::Kimi, record, None)
            .expect("provider ok")
            .expect("provider present");
        assert_eq!(result.api_key, "sk-relay");
        assert_eq!(result.base_url, "https://relay.example.com/v1");
    }

    #[test]
    fn kimi_custom_relay_record_loads_as_proxyable_candidate() {
        // Regression shape reported from the field: an openai-style relay
        // provider with auth.API_KEY and a catalog model without
        // maxContextSize. It must load as a proxyable candidate so the CLI
        // takeover status stays Direct (can_takeover) and the provider card
        // keeps its gateway proxy button.
        let record = serde_json::json!({
            "id": "relay-1",
            "name": "relay",
            "category": "custom",
            "settings_config": serde_json::json!({
                "providerConfigs": {
                    "custom": {
                        "type": "openai",
                        "base_url": "https://relay.example.com/v1"
                    }
                },
                "modelCatalog": {
                    "models": [
                        { "key": "custom-model", "model": "custom-model", "provider": "custom", "displayName": "Model" }
                    ]
                },
                "defaultModelKey": "custom-model",
                "auth": { "API_KEY": "sk-test-key" }
            })
            .to_string(),
            "sort_index": 1,
            "is_applied": true,
            "is_disabled": false,
        });
        let result = provider_from_record(GatewayCliKey::Kimi, record, None)
            .expect("candidate must load")
            .expect("candidate present");
        assert_eq!(result.api_key, "sk-test-key");
        assert_eq!(result.base_url, "https://relay.example.com/v1");
        assert_eq!(result.target_protocol, AiProtocol::OpenAiChat);
    }

    #[test]
    fn kimi_candidate_resolves_provider_through_model_catalog_chain() {
        // Multi-provider record: the first providerConfigs entry is NOT the
        // active upstream. The candidate must mirror the takeover patch chain
        // (defaultModelKey -> modelCatalog.models[].provider ->
        // providerConfigs[provider]) instead of picking the first entry.
        let record = serde_json::json!({
            "id": "multi",
            "name": "Multi",
            "category": "custom",
            "settings_config": serde_json::json!({
                "providerConfigs": {
                    "first": {
                        "type": "openai",
                        "base_url": "https://first.example.com/v1",
                        "api_key": "sk-first"
                    },
                    "axonhub": {
                        "type": "openai",
                        "base_url": "https://axonhub.example.com/v1",
                        "api_key": "sk-axonhub"
                    }
                },
                "modelCatalog": {
                    "models": [
                        { "key": "k2", "model": "k2", "provider": "axonhub" }
                    ]
                },
                "defaultModelKey": "k2"
            })
            .to_string(),
            "sort_index": 0,
            "is_disabled": false,
        });
        let result = provider_from_record(GatewayCliKey::Kimi, record, None)
            .expect("provider ok")
            .expect("provider present");
        assert_eq!(result.base_url, "https://axonhub.example.com/v1");
        assert_eq!(result.api_key, "sk-axonhub");
        assert_eq!(result.model_mapping.default_model.as_deref(), Some("k2"));
    }

    #[test]
    fn kimi_candidate_falls_back_to_first_provider_config_without_chain() {
        // Incomplete chain (no defaultModelKey / no catalog): the first
        // providerConfigs entry remains the fallback instead of skipping the
        // record.
        let record = serde_json::json!({
            "id": "chainless",
            "name": "Chainless",
            "category": "custom",
            "settings_config": serde_json::json!({
                "providerConfigs": {
                    "solo": {
                        "type": "openai",
                        "base_url": "https://solo.example.com/v1",
                        "api_key": "sk-solo"
                    }
                }
            })
            .to_string(),
            "sort_index": 0,
            "is_disabled": false,
        });
        let result = provider_from_record(GatewayCliKey::Kimi, record, None)
            .expect("provider ok")
            .expect("provider present");
        assert_eq!(result.base_url, "https://solo.example.com/v1");
        assert_eq!(result.api_key, "sk-solo");
        assert_eq!(result.model_mapping.default_model, None);
    }

    #[test]
    fn claude_model_mapping_reads_reasoning_model() {
        let mapping = claude_model_mapping_from_settings(&serde_json::json!({
            "model": "provider-default",
            "fableModel": "provider-fable",
            "reasoningModel": "provider-reasoning",
            "env": {
                "ANTHROPIC_REASONING_MODEL": "env-reasoning"
            }
        }));

        assert_eq!(mapping.default_model.as_deref(), Some("provider-default"));
        assert_eq!(mapping.fable_model.as_deref(), Some("provider-fable"));
        assert_eq!(
            mapping.reasoning_model.as_deref(),
            Some("provider-reasoning")
        );
    }

    #[test]
    fn claude_desktop_model_mapping_reads_role_routes_from_meta() {
        let mapping = claude_desktop_model_mapping(
            &Some(serde_json::json!({
                "claudeDesktopModelRoutes": {
                    "claude-sonnet-5": {"model": "deepseek-sonnet", "supports1m": false},
                    "claude-opus-5": {"model": "deepseek-v4-flash-0731[1M]"},
                    "claude-fable-5": {"model": "deepseek-fable"},
                    "claude-haiku-4-5": {"model": "deepseek-haiku"}
                }
            })),
            &serde_json::json!({}),
        );

        assert_eq!(mapping.sonnet_model.as_deref(), Some("deepseek-sonnet"));
        assert_eq!(
            mapping.opus_model.as_deref(),
            Some("deepseek-v4-flash-0731[1M]")
        );
        assert_eq!(mapping.fable_model.as_deref(), Some("deepseek-fable"));
        assert_eq!(mapping.haiku_model.as_deref(), Some("deepseek-haiku"));
    }

    #[test]
    fn claude_desktop_model_mapping_falls_back_to_settings_when_routes_missing() {
        let mapping = claude_desktop_model_mapping(
            &Some(serde_json::json!({})),
            &serde_json::json!({
                "sonnetModel": "settings-sonnet",
                "env": {"ANTHROPIC_DEFAULT_OPUS_MODEL": "settings-opus"}
            }),
        );

        assert_eq!(mapping.sonnet_model.as_deref(), Some("settings-sonnet"));
        assert_eq!(mapping.opus_model.as_deref(), Some("settings-opus"));
    }

    #[test]
    fn claude_desktop_model_mapping_ignores_empty_route_model() {
        let mapping = claude_desktop_model_mapping(
            &Some(serde_json::json!({
                "claudeDesktopModelRoutes": {
                    "claude-sonnet-5": {"model": "  ", "supports1m": false},
                    "claude-opus-5": {"model": "deepseek-opus"}
                }
            })),
            &serde_json::json!({}),
        );

        assert_eq!(mapping.sonnet_model, None);
        assert_eq!(mapping.opus_model.as_deref(), Some("deepseek-opus"));
    }

    #[test]
    fn codex_provider_loads_default_model_from_config_toml() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-default-model",
                "name": "Codex Default Model",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "autoReviewModelOverride": "review-model",
                    "config": r#"
model = "deepseek-v4-flash"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            result.model_mapping.default_model.as_deref(),
            Some("deepseek-v4-flash")
        );
        assert_eq!(
            result.model_mapping.auto_review_model.as_deref(),
            Some("review-model")
        );
    }

    #[test]
    fn codex_provider_loads_auto_review_model_from_model_catalog_legacy() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-catalog-review",
                "name": "Codex Catalog Review",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "modelCatalog": {
                        "models": [
                            {
                                "model": "deepseek-v4-flash",
                                "autoReviewModelOverride": "catalog-review-model"
                            },
                            {
                                "model": "catalog-review-model"
                            }
                        ]
                    },
                    "config": r#"
model = "deepseek-v4-flash"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            result.model_mapping.auto_review_model.as_deref(),
            Some("catalog-review-model")
        );
    }

    #[test]
    fn codex_provider_top_level_auto_review_overrides_model_catalog_legacy() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-top-level-review",
                "name": "Codex Top Level Review",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "autoReviewModelOverride": "top-level-review",
                    "modelCatalog": {
                        "models": [
                            {
                                "model": "deepseek-v4-flash",
                                "autoReviewModelOverride": "catalog-review-model"
                            },
                            {
                                "model": "top-level-review"
                            },
                            {
                                "model": "catalog-review-model"
                            }
                        ]
                    },
                    "config": r#"
model = "deepseek-v4-flash"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            result.model_mapping.auto_review_model.as_deref(),
            Some("top-level-review")
        );
    }

    #[test]
    fn codex_provider_blank_auto_review_override_falls_back_to_catalog_then_none() {
        let with_catalog = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-blank-top-level",
                "name": "Codex Blank Top Level",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "autoReviewModelOverride": "  ",
                    "modelCatalog": {
                        "models": [
                            {
                                "model": "deepseek-v4-flash",
                                "auto_review_model_override": "catalog-from-blank-top"
                            },
                            {
                                "model": "catalog-from-blank-top"
                            }
                        ]
                    },
                    "config": r#"
model = "deepseek-v4-flash"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            with_catalog.model_mapping.auto_review_model.as_deref(),
            Some("catalog-from-blank-top")
        );

        let blank_only = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-blank-only",
                "name": "Codex Blank Only",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "autoReviewModelOverride": "  ",
                    "config": r#"
model = "deepseek-v4-flash"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(blank_only.model_mapping.auto_review_model, None);
    }

    #[test]
    fn codex_provider_ignores_dangling_auto_review_override_in_non_empty_catalog() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-dangling-review",
                "name": "Codex Dangling Review",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "autoReviewModelOverride": "deleted-review-model",
                    "modelCatalog": {
                        "models": [
                            { "model": "deepseek-v4-flash" }
                        ]
                    },
                    "config": r#"
model = "deepseek-v4-flash"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            result.model_mapping.default_model.as_deref(),
            Some("deepseek-v4-flash")
        );
        // Failover falls back to default_model instead of sending the deleted id.
        assert_eq!(result.model_mapping.auto_review_model, None);
    }

    #[test]
    fn codex_provider_keeps_auto_review_override_matching_default_model() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-default-review",
                "name": "Codex Default Review",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "autoReviewModelOverride": "default-main",
                    "modelCatalog": {
                        "models": [
                            { "model": "deepseek-v4-flash" }
                        ]
                    },
                    "config": r#"
model = "default-main"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            result.model_mapping.auto_review_model.as_deref(),
            Some("default-main")
        );
    }

    #[test]
    fn codex_provider_loads_default_model_from_chat_config_toml() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-chat-model",
                "name": "Codex Chat Model",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "config": r#"
model = "stale-root-model"
model_provider = "custom"
[chat]
model = "qwen3-coder"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            result.model_mapping.default_model.as_deref(),
            Some("qwen3-coder")
        );
    }

    #[test]
    fn codex_provider_without_root_model_keeps_empty_default_model() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-no-model",
                "name": "Codex No Model",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "test-key"},
                    "config": r#"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.openai.com/v1"
"#
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(result.model_mapping.default_model, None);
    }

    #[test]
    fn official_providers_are_not_gateway_candidates() {
        for cli_key in [
            GatewayCliKey::Claude,
            GatewayCliKey::Codex,
            GatewayCliKey::Gemini,
        ] {
            let result = provider_from_record(
                cli_key,
                serde_json::json!({
                    "id": format!("{}-official", cli_key.as_str()),
                    "name": "Official",
                    "category": "official",
                    "settings_config": "{}",
                    "is_disabled": false
                }),
                None,
            )
            .unwrap();

            assert!(result.is_none());
        }
    }

    #[test]
    fn claude_raw_url_suffix_selects_openai_chat_target_and_bearer_auth() {
        let result = provider_from_record(
            GatewayCliKey::Claude,
            serde_json::json!({
                "id": "claude-openai-chat",
                "name": "Claude OpenAI Chat",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "env": {
                        "ANTHROPIC_BASE_URL": "https://openrouter.example.com/v1/chat/completions##",
                        "OPENAI_API_KEY": "openai-key"
                    }
                }).to_string(),
                "meta": {
                    "apiFormat": "openai_chat"
                },
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(result.target_protocol, AiProtocol::OpenAiChat);
        assert_eq!(result.auth_strategy, ProviderAuthStrategy::Bearer);
        assert_eq!(
            result.base_url,
            "https://openrouter.example.com/v1/chat/completions"
        );
        assert!(result.is_full_url);
    }

    #[test]
    fn local_plugin_route_with_raw_url_suffix_clears_is_full_url() {
        let settings = ProxyGatewaySettings {
            listen_host: "127.0.0.1".to_string(),
            listen_port: 37123,
            ..ProxyGatewaySettings::default()
        };
        let result = provider_from_record(
            GatewayCliKey::Claude,
            serde_json::json!({
                "id": "plugin-local",
                "name": "Local plugin",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/plugin/demo##",
                        "ANTHROPIC_AUTH_TOKEN": "placeholder"
                    }
                }).to_string(),
                "is_disabled": false
            }),
            Some(&settings),
        )
        .unwrap()
        .unwrap();

        assert!(result.plugin_provider.is_some());
        assert!(!result.is_full_url);
        assert_eq!(result.base_url, "http://127.0.0.1:37123/plugin/demo");
    }

    #[test]
    fn provider_meta_reads_reasoning_field_policy() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-openrouter",
                "name": "Codex OpenRouter",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "openrouter-key"},
                    "config": r#"
model_provider = "custom"
[model_providers.custom]
base_url = "https://openrouter.ai/api/v1"
"#
                }).to_string(),
                "meta": {
                    "providerType": "openrouter",
                    "apiFormat": "openai_chat",
                    "reasoningField": "reasoning"
                },
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(result.meta.provider_type.as_deref(), Some("openrouter"));
        assert_eq!(result.target_protocol, AiProtocol::OpenAiChat);
        assert_eq!(result.meta.reasoning_field.as_deref(), Some("reasoning"));
    }

    #[test]
    fn provider_meta_reads_codex_chat_reasoning_config() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-deepseek",
                "name": "Codex DeepSeek",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "deepseek-key"},
                    "config": r#"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.deepseek.com/v1"
"#
                }).to_string(),
                "meta": {
                    "providerType": "deepseek",
                    "apiFormat": "openai_chat",
                    "codexChatReasoning": {
                        "supportsThinking": true,
                        "supportsEffort": true,
                        "thinkingParam": "thinking",
                        "effortParam": "reasoning_effort",
                        "effortValueMode": "deepseek",
                        "outputFormat": "reasoning_content"
                    }
                },
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        let config = result
            .meta
            .codex_chat_reasoning
            .as_ref()
            .expect("codex chat reasoning config");
        assert_eq!(config.supports_thinking, Some(true));
        assert_eq!(config.supports_effort, Some(true));
        assert_eq!(config.thinking_param.as_deref(), Some("thinking"));
        assert_eq!(config.effort_param.as_deref(), Some("reasoning_effort"));
        assert_eq!(config.effort_value_mode.as_deref(), Some("deepseek"));
        assert_eq!(config.output_format.as_deref(), Some("reasoning_content"));
    }

    #[test]
    fn provider_meta_extracts_model_catalog_image_capabilities() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-catalog",
                "name": "Codex Catalog",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "catalog-key"},
                    "config": r#"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.example.com/v1"
"#,
                    "modelCatalog": {
                        "models": [
                            {
                                "model": "text-only-model",
                                "modalities": {"input": ["text"], "output": ["text"]}
                            },
                            {
                                "model": "vision-model",
                                "modalities": {"input": ["text", "image"], "output": ["text"]}
                            }
                        ]
                    }
                }).to_string(),
                "meta": {
                    "apiFormat": "openai_chat"
                },
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(
            result.meta.text_only_models,
            vec!["text-only-model".to_string()]
        );
        assert_eq!(
            result.meta.image_capable_models,
            vec!["vision-model".to_string()]
        );
    }

    #[test]
    fn provider_meta_reads_skip_privacy_snake_camel_and_defaults_false() {
        let snake = provider_meta_from_record(
            GatewayCliKey::Codex,
            &serde_json::json!({
                "category": "custom",
                "meta": { "skip_privacy": true }
            }),
            None,
        );
        assert!(snake.skip_privacy);

        let camel = provider_meta_from_record(
            GatewayCliKey::Claude,
            &serde_json::json!({
                "category": "custom",
                "meta": { "skipPrivacy": true }
            }),
            None,
        );
        assert!(camel.skip_privacy);

        let missing = provider_meta_from_record(
            GatewayCliKey::Gemini,
            &serde_json::json!({ "category": "custom", "meta": {} }),
            None,
        );
        assert!(!missing.skip_privacy);
    }

    #[test]
    fn provider_meta_skip_privacy_serializes_snake_case_and_accepts_camel_alias() {
        let camel: ProviderGatewayMeta =
            serde_json::from_value(serde_json::json!({ "skipPrivacy": true })).unwrap();
        assert!(camel.skip_privacy);
        assert_eq!(
            serde_json::to_value(camel).unwrap()["skip_privacy"],
            serde_json::json!(true)
        );

        let defaulted: ProviderGatewayMeta = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(!defaulted.skip_privacy);
    }

    #[test]
    fn provider_meta_reads_model_rewrites_and_filters_blank_rules() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Codex,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "modelRewrites": [
                        { "from": "gpt-5-luna", "to": "gpt-5-mini" },
                        { "from": "", "to": "ignored" },
                        { "from": "x", "to": "  " }
                    ]
                }
            }),
            None,
        );

        assert_eq!(
            meta.model_rewrites,
            Some(vec![ModelRewriteRule {
                from: "gpt-5-luna".to_string(),
                to: "gpt-5-mini".to_string(),
            }])
        );
    }

    #[test]
    fn provider_meta_reads_snake_case_model_rewrites_and_defaults_to_none() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Gemini,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "model_rewrites": [
                        { "from": "gemini-2.5-flash-lite", "to": "gemini-2.5-flash" }
                    ]
                }
            }),
            None,
        );
        assert_eq!(
            meta.model_rewrites,
            Some(vec![ModelRewriteRule {
                from: "gemini-2.5-flash-lite".to_string(),
                to: "gemini-2.5-flash".to_string(),
            }])
        );

        let empty = provider_meta_from_record(
            GatewayCliKey::Gemini,
            &serde_json::json!({ "category": "custom", "meta": {} }),
            None,
        );
        assert_eq!(empty.model_rewrites, None);
    }

    #[test]
    fn provider_meta_reads_model_service_tiers_and_drops_unknown_tiers() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Codex,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "modelServiceTiers": [
                        { "model": "gpt-5.6-sol", "service_tier": "priority" },
                        { "model": "gpt-5.6-astra", "service_tier": "fast" },
                        { "model": "  ", "service_tier": "priority" },
                        { "model": "gpt-5.6-sol", "service_tier": "standard" }
                    ]
                }
            }),
            None,
        );

        assert_eq!(
            meta.model_service_tiers,
            Some(vec![
                ModelServiceTierRule {
                    model: "gpt-5.6-sol".to_string(),
                    service_tier: "priority".to_string(),
                },
                ModelServiceTierRule {
                    model: "gpt-5.6-astra".to_string(),
                    service_tier: "fast".to_string(),
                },
            ])
        );
    }

    #[test]
    fn provider_meta_reads_snake_case_model_service_tiers_and_defaults_to_none() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Codex,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "model_service_tiers": [
                        { "model": "gpt-5.6-sol", "service_tier": "ultrafast" }
                    ]
                }
            }),
            None,
        );
        assert_eq!(
            meta.model_service_tiers,
            Some(vec![ModelServiceTierRule {
                model: "gpt-5.6-sol".to_string(),
                service_tier: "ultrafast".to_string(),
            }])
        );

        let empty = provider_meta_from_record(
            GatewayCliKey::Codex,
            &serde_json::json!({ "category": "custom", "meta": {} }),
            None,
        );
        assert_eq!(empty.model_service_tiers, None);
    }

    #[test]
    fn provider_meta_resolves_gateway_profile_reference_from_catalog() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Codex,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "gatewayProfile": {
                        "tool": "codex",
                        "profileId": "deepseek",
                        "endpointId": "openai_chat"
                    }
                }
            }),
            None,
        );

        assert_eq!(meta.provider_type.as_deref(), Some("deepseek"));
        assert_eq!(meta.api_format.as_deref(), Some("openai_chat"));
        assert_eq!(
            meta.codex_chat_reasoning
                .as_ref()
                .and_then(|config| config.effort_value_mode.as_deref()),
            Some("deepseek")
        );
    }

    #[test]
    fn provider_meta_gateway_profile_reference_preserves_user_owned_fields() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Claude,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "gatewayProfile": {
                        "tool": "claude",
                        "profileId": "deepseek",
                        "endpointId": "openai_chat"
                    },
                    "costMultiplier": "1.25",
                    "pricingModelSource": "requested",
                    "isFullUrl": true,
                    "promptCacheKey": "session-key"
                }
            }),
            None,
        );

        assert_eq!(meta.provider_type.as_deref(), Some("deepseek"));
        assert_eq!(meta.api_format.as_deref(), Some("openai_chat"));
        assert_eq!(meta.cost_multiplier, "1.25");
        assert_eq!(meta.pricing_model_source, "requested");
        assert!(meta.is_full_url);
        assert_eq!(meta.prompt_cache_key.as_deref(), Some("session-key"));
    }

    #[test]
    fn provider_meta_gateway_profile_reference_uses_current_profile_fields() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Gemini,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "gatewayProfile": {
                        "tool": "gemini",
                        "profileId": "openrouter",
                        "endpointId": "openai_chat"
                    }
                }
            }),
            None,
        );

        assert_eq!(meta.provider_type.as_deref(), Some("openrouter"));
        assert_eq!(meta.api_format.as_deref(), Some("openai_chat"));
        assert_eq!(meta.reasoning_field.as_deref(), Some("reasoning"));
    }

    #[test]
    fn provider_meta_gateway_profile_reference_does_not_apply_codex_reasoning_for_gemini() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Gemini,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "gatewayProfile": {
                        "tool": "gemini",
                        "profileId": "openrouter",
                        "endpointId": "openai_chat"
                    },
                    "codexChatReasoning": {
                        "supportsEffort": true,
                        "effortValueMode": "legacy"
                    }
                }
            }),
            None,
        );

        assert_eq!(meta.provider_type.as_deref(), Some("openrouter"));
        assert!(meta.codex_chat_reasoning.is_none());
    }

    #[test]
    fn provider_meta_gateway_profile_reference_falls_back_to_legacy_when_missing() {
        let meta = provider_meta_from_record(
            GatewayCliKey::Codex,
            &serde_json::json!({
                "category": "custom",
                "meta": {
                    "gatewayProfile": {
                        "tool": "codex",
                        "profileId": "missing-profile",
                        "endpointId": "openai_chat"
                    },
                    "providerType": "legacy-provider",
                    "apiFormat": "openai_chat"
                }
            }),
            None,
        );

        assert_eq!(meta.provider_type.as_deref(), Some("legacy-provider"));
        assert_eq!(meta.api_format.as_deref(), Some("openai_chat"));
    }

    #[test]
    fn codex_api_format_meta_selects_anthropic_target() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-anthropic",
                "name": "Codex Anthropic",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "anthropic-key"},
                    "config": r#"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.anthropic.com"
"#
                }).to_string(),
                "meta": {
                    "apiFormat": "anthropic_messages",
                    "apiKeyField": "x-api-key"
                },
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(result.target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(result.auth_strategy, ProviderAuthStrategy::AnthropicApiKey);
    }

    #[test]
    fn codex_slash_api_format_meta_selects_anthropic_target() {
        let result = provider_from_record(
            GatewayCliKey::Codex,
            serde_json::json!({
                "id": "codex-anthropic-slash",
                "name": "Codex Anthropic Slash",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "auth": {"OPENAI_API_KEY": "anthropic-key"},
                    "config": r#"
model_provider = "custom"
[model_providers.custom]
base_url = "https://api.anthropic.com"
"#
                }).to_string(),
                "meta": {
                    "apiFormat": "anthropic/messages",
                    "apiKeyField": "x-api-key"
                },
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(result.target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(result.auth_strategy, ProviderAuthStrategy::AnthropicApiKey);
    }

    #[test]
    fn gemini_api_format_meta_selects_anthropic_target_and_api_key_auth() {
        let result = provider_from_record(
            GatewayCliKey::Gemini,
            serde_json::json!({
                "id": "gemini-anthropic",
                "name": "Gemini Anthropic",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "env": {
                        "GOOGLE_GEMINI_BASE_URL": "https://api.anthropic.com",
                        "GEMINI_API_KEY": "anthropic-key"
                    }
                }).to_string(),
                "meta": {
                    "apiFormat": "anthropic"
                },
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(result.target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(result.auth_strategy, ProviderAuthStrategy::AnthropicApiKey);
        assert_eq!(result.base_url, "https://api.anthropic.com");
    }

    #[test]
    fn gemini_api_format_meta_selects_anthropic_bearer_for_auth_token() {
        let result = provider_from_record(
            GatewayCliKey::Gemini,
            serde_json::json!({
                "id": "gemini-anthropic-token",
                "name": "Gemini Anthropic Token",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "env": {
                        "GOOGLE_GEMINI_BASE_URL": "https://api.anthropic.com",
                        "ANTHROPIC_AUTH_TOKEN": "token"
                    }
                }).to_string(),
                "meta": {
                    "apiFormat": "anthropic"
                },
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(result.target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(result.auth_strategy, ProviderAuthStrategy::Bearer);
    }

    #[test]
    fn gemini_provider_defaults_to_native_protocol_and_google_auth() {
        let result = provider_from_record(
            GatewayCliKey::Gemini,
            serde_json::json!({
                "id": "gemini-native",
                "name": "Gemini Native",
                "category": "custom",
                "settings_config": serde_json::json!({
                    "env": {
                        "GOOGLE_GEMINI_BASE_URL": "https://generativelanguage.googleapis.com/v1beta",
                        "GEMINI_API_KEY": "google-key"
                    }
                }).to_string(),
                "is_disabled": false
            }),
            None,
        )
        .unwrap()
        .unwrap();

        assert_eq!(result.target_protocol, AiProtocol::GeminiNative);
        assert_eq!(result.auth_strategy, ProviderAuthStrategy::GoogleApiKey);
    }

    #[test]
    fn codex_auxiliary_routes_parse_valid_entries_and_ignore_malformed_ones() {
        use crate::coding::proxy_gateway::runtime::compat::codex_aux_task::CodexAuxiliaryModelRoute;

        let settings = serde_json::json!({
            "auxiliaryModels": {
                "title": { "mode": "model", "model": "  gpt-5-mini  " },
                "summary": { "mode": "main" },
                "description": { "mode": "model", "model": "   " },
                "prediction": { "mode": "auto" },
                "memory": "main",
                "unknown": { "mode": "main" }
            }
        });

        let routes = codex_auxiliary_models_from_settings(&settings);

        assert_eq!(routes.len(), 2);
        assert_eq!(
            routes.get("title"),
            Some(&CodexAuxiliaryModelRoute::Model {
                model: "gpt-5-mini".to_string()
            })
        );
        assert_eq!(routes.get("summary"), Some(&CodexAuxiliaryModelRoute::Main));
        assert!(!routes.contains_key("description"));
        assert!(!routes.contains_key("prediction"));
        assert!(!routes.contains_key("memory"));
        assert!(!routes.contains_key("unknown"));
    }

    #[test]
    fn native_memory_models_are_trimmed_deduped_and_ignore_bad_toml() {
        let models = codex_native_memory_models_from_config(
            "[memories]\nextract_model = \" gpt-5-mini \"\nconsolidation_model = \"gpt-5-mini\"\n",
        );
        assert_eq!(models, vec!["gpt-5-mini".to_string()]);

        assert!(codex_native_memory_models_from_config("not toml").is_empty());
        assert!(codex_native_memory_models_from_config("model = \"x\"\n").is_empty());
    }

    #[tokio::test]
    async fn agent_candidates_respect_applied_state_and_api_format() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input = |name: &str, api_format: &str, model: &str| AgentProviderInput {
            name: name.to_string(),
            base_url: "https://example.com/v1".to_string(),
            api_key: "k".to_string(),
            api_format: api_format.to_string(),
            default_model: model.to_string(),
            models: vec![AgentModelDto {
                id: model.to_string(),
                ..AgentModelDto::default()
            }],
            notes: None,
            meta: None,
        };
        let anthropic =
            store::create_agent_provider(&db, "demo", &input("Anthropic", "anthropic", "claude"))
                .unwrap();
        let gemini =
            store::create_agent_provider(&db, "demo", &input("Gemini", "gemini", "gemini-pro"))
                .unwrap();
        store::set_applied_agent_provider(&db, "demo", Some(&anthropic.id)).unwrap();

        let single = load_agent_candidate_providers(
            &db,
            "agent:demo",
            GatewayCliKey::Claude,
            None,
            false,
            None,
        )
        .await
        .unwrap();
        assert_eq!(single.len(), 1, "single mode only talks to the applied row");
        assert_eq!(single[0].id, anthropic.id);
        assert_eq!(single[0].target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(single[0].auth_strategy, ProviderAuthStrategy::AnthropicApiKey);

        let failover = load_agent_candidate_providers(
            &db,
            "agent:demo",
            GatewayCliKey::Claude,
            None,
            true,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            failover
                .iter()
                .map(|provider| provider.id.as_str())
                .collect::<Vec<_>>(),
            vec![anthropic.id.as_str(), gemini.id.as_str()]
        );
        assert_eq!(failover[1].target_protocol, AiProtocol::GeminiNative);
        assert_eq!(failover[1].auth_strategy, ProviderAuthStrategy::GoogleApiKey);
    }

    /// Agent providers can carry the same `meta` gateway settings as native
    /// CLI providers; they must reach `UpstreamProvider.meta`, not be ignored.
    #[tokio::test]
    async fn agent_provider_meta_is_parsed_like_a_native_provider() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input = AgentProviderInput {
            name: "With metadata".to_string(),
            base_url: "https://example.com/v1".to_string(),
            api_key: "k".to_string(),
            api_format: "openai_chat".to_string(),
            default_model: "m".to_string(),
            models: vec![AgentModelDto {
                id: "m".to_string(),
                ..AgentModelDto::default()
            }],
            notes: None,
            meta: Some(serde_json::json!({
                "customHeaders": [{ "op": "set", "name": "X-Test", "value": "1" }],
                "modelRewrites": [{ "from": "old-model", "to": "new-model" }],
                "costMultiplier": "1.5"
            })),
        };
        store::create_agent_provider(&db, "demo", &input).unwrap();

        let candidates =
            load_agent_candidate_providers(&db, "agent:demo", GatewayCliKey::Kimi, None, true, None)
                .await
                .unwrap();
        assert_eq!(candidates.len(), 1);
        let meta = &candidates[0].meta;
        let headers = meta.custom_headers.as_ref().expect("custom headers");
        assert_eq!(headers[0].name, "X-Test");
        assert_eq!(headers[0].value, "1");
        let rewrites = meta.model_rewrites.as_ref().expect("model rewrites");
        assert_eq!(rewrites[0].from, "old-model");
        assert_eq!(rewrites[0].to, "new-model");
        assert_eq!(meta.cost_multiplier, "1.5");
    }

    /// Plugin agent routes borrow a CLI pipeline (for example Kimi for OpenAI
    /// Chat), but keep the built-in preset reference the user picked in the
    /// form. `meta.gatewayProfile` must resolve against the declared tool from
    /// the bundled catalog whitelist even when the borrowed CLI has no profile
    /// tool of its own, while never injecting Codex-only reasoning metadata.
    #[tokio::test]
    async fn agent_provider_resolves_gateway_profile_reference_across_borrowed_cli_key() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input = AgentProviderInput {
            name: "Antigravity preset".to_string(),
            base_url: "https://api.deepseek.com".to_string(),
            api_key: "k".to_string(),
            api_format: "openai_chat".to_string(),
            default_model: "deepseek-v4-flash".to_string(),
            models: vec![AgentModelDto {
                id: "deepseek-v4-flash".to_string(),
                ..AgentModelDto::default()
            }],
            notes: None,
            meta: Some(serde_json::json!({
                "gatewayProfile": {
                    "tool": "codex",
                    "profileId": "deepseek",
                    "endpointId": "openai_chat"
                },
                "costMultiplier": "1.75",
                "customHeaders": [{ "op": "set", "name": "X-Test", "value": "1" }],
                "skipPrivacy": true
            })),
        };
        store::create_agent_provider(&db, "demo", &input).unwrap();

        // `/agent/antigravity_cli/v1/chat/completions` borrows `GatewayCliKey::Kimi`.
        let candidates =
            load_agent_candidate_providers(&db, "agent:demo", GatewayCliKey::Kimi, None, true, None)
                .await
                .unwrap();
        assert_eq!(candidates.len(), 1);
        let meta = &candidates[0].meta;
        assert_eq!(meta.provider_type.as_deref(), Some("deepseek"));
        assert_eq!(meta.api_format.as_deref(), Some("openai_chat"));
        // The deepseek codex openai_chat endpoint declares `codexChatReasoning`,
        // but an agent route borrowing the pipeline must not adopt that
        // Codex-only metadata from the profile.
        assert!(meta.codex_chat_reasoning.is_none());
        // User-owned overrides survive the profile resolution.
        assert_eq!(meta.cost_multiplier, "1.75");
        assert!(meta.skip_privacy);
        let headers = meta.custom_headers.as_ref().expect("custom headers");
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].name, "X-Test");
        assert_eq!(headers[0].value, "1");
    }

    /// Agent provider profile fields beyond `providerType` flow into the
    /// effective meta exactly like native CLI routes.
    #[tokio::test]
    async fn agent_provider_resolves_profile_endpoint_compat_fields() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input = |name: &str, profile_id: &str, endpoint_id: &str| AgentProviderInput {
            name: name.to_string(),
            base_url: "https://example.com/v1".to_string(),
            api_key: "k".to_string(),
            api_format: "openai_chat".to_string(),
            default_model: "m".to_string(),
            models: vec![AgentModelDto {
                id: "m".to_string(),
                ..AgentModelDto::default()
            }],
            notes: None,
            meta: Some(serde_json::json!({
                "gatewayProfile": {
                    "tool": "codex",
                    "profileId": profile_id,
                    "endpointId": endpoint_id
                }
            })),
        };
        store::create_agent_provider(&db, "demo", &input("OpenRouter", "openrouter", "openai_chat"))
            .unwrap();
        store::create_agent_provider(
            &db,
            "demo",
            &input("Copilot", "github_copilot", "openai_chat"),
        )
        .unwrap();

        let candidates =
            load_agent_candidate_providers(&db, "agent:demo", GatewayCliKey::Kimi, None, true, None)
                .await
                .unwrap();
        let openrouter = candidates
            .iter()
            .find(|candidate| candidate.name == "OpenRouter")
            .expect("openrouter candidate");
        assert_eq!(openrouter.meta.provider_type.as_deref(), Some("openrouter"));
        assert_eq!(
            openrouter.meta.reasoning_field.as_deref(),
            Some("reasoning")
        );
        assert!(openrouter.meta.codex_chat_reasoning.is_none());

        let copilot = candidates
            .iter()
            .find(|candidate| candidate.name == "Copilot")
            .expect("copilot candidate");
        assert_eq!(
            copilot.meta.provider_type.as_deref(),
            Some("github_copilot")
        );
        assert_eq!(
            copilot.meta.api_key_field.as_deref(),
            Some("github_access_token")
        );
    }

    /// An agent provider's `gatewayProfile.tool` is resolved against the
    /// verified `SUPPORTED_PROFILE_TOOLS` whitelist. Unsupported tools —
    /// whether absent from the catalog (`kimi`, `unknown`) or present but not
    /// whitelisted (`claude_desktop`) — must leave the reference unresolved.
    #[tokio::test]
    async fn agent_provider_ignores_unsupported_gateway_profile_tool() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input = |name: &str, tool: &str, endpoint_id: &str| AgentProviderInput {
            name: name.to_string(),
            base_url: "https://api.deepseek.com".to_string(),
            api_key: "k".to_string(),
            api_format: "openai_chat".to_string(),
            default_model: "deepseek-v4-flash".to_string(),
            models: vec![AgentModelDto {
                id: "deepseek-v4-flash".to_string(),
                ..AgentModelDto::default()
            }],
            notes: None,
            meta: Some(serde_json::json!({
                "gatewayProfile": {
                    "tool": tool,
                    "profileId": "deepseek",
                    "endpointId": endpoint_id
                }
            })),
        };
        store::create_agent_provider(&db, "demo", &input("Kimi tool", "kimi", "openai_chat"))
            .unwrap();
        store::create_agent_provider(&db, "demo", &input("Unknown tool", "unknown", "openai_chat"))
            .unwrap();
        // `tools.claude_desktop` exists in the bundled catalog but is not one
        // of `SUPPORTED_PROFILE_TOOLS`, so the whitelist must still reject it.
        store::create_agent_provider(
            &db,
            "demo",
            &input("Desktop tool", "claude_desktop", "anthropic"),
        )
        .unwrap();

        let candidates =
            load_agent_candidate_providers(&db, "agent:demo", GatewayCliKey::Kimi, None, true, None)
                .await
                .unwrap();
        assert_eq!(candidates.len(), 3);
        for candidate in &candidates {
            assert_eq!(
                candidate.meta.provider_type, None,
                "unsupported gatewayProfile tool must not resolve for '{}'",
                candidate.name
            );
            assert_eq!(candidate.meta.api_format, None);
            assert!(candidate.meta.codex_chat_reasoning.is_none());
        }
    }

    /// A profile provider type that requires Bearer auth on Anthropic targets
    /// (LongCat) must override the Anthropic `x-api-key` default for agent
    /// providers too.
    #[tokio::test]
    async fn agent_provider_longcat_anthropic_profile_uses_bearer_auth() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input = AgentProviderInput {
            name: "LongCat".to_string(),
            base_url: "https://api.longcat.chat/anthropic".to_string(),
            api_key: "k".to_string(),
            api_format: "anthropic".to_string(),
            default_model: "LongCat-Flash-Chat".to_string(),
            models: vec![AgentModelDto {
                id: "LongCat-Flash-Chat".to_string(),
                ..AgentModelDto::default()
            }],
            notes: None,
            meta: Some(serde_json::json!({
                "gatewayProfile": {
                    "tool": "codex",
                    "profileId": "longcat",
                    "endpointId": "anthropic_messages"
                }
            })),
        };
        store::create_agent_provider(&db, "demo", &input).unwrap();

        let candidates =
            load_agent_candidate_providers(&db, "agent:demo", GatewayCliKey::Claude, None, true, None)
                .await
                .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].target_protocol, AiProtocol::AnthropicMessages);
        assert_eq!(candidates[0].meta.provider_type.as_deref(), Some("longcat"));
        assert_eq!(candidates[0].auth_strategy, ProviderAuthStrategy::Bearer);
    }

    /// Agent providers pass through the same gateway metadata hooks as native
    /// CLI providers: `apiKeyField` overrides the auth strategy, `isFullUrl`
    /// reaches `UpstreamProvider.is_full_url`, and `modelRewrites` reach
    /// `UpstreamModelMapping.rewrite_rules`.
    #[tokio::test]
    async fn agent_provider_applies_api_key_field_is_full_url_and_model_rewrites() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input = AgentProviderInput {
            name: "Anthropic override".to_string(),
            base_url: "https://example.com/v1/messages".to_string(),
            api_key: "k".to_string(),
            api_format: "anthropic".to_string(),
            default_model: "m".to_string(),
            models: vec![AgentModelDto {
                id: "m".to_string(),
                ..AgentModelDto::default()
            }],
            notes: None,
            meta: Some(serde_json::json!({
                "apiKeyField": "authorization",
                "isFullUrl": true,
                "modelRewrites": [{ "from": "old-model", "to": "new-model" }]
            })),
        };
        store::create_agent_provider(&db, "demo", &input).unwrap();

        let candidates =
            load_agent_candidate_providers(&db, "agent:demo", GatewayCliKey::Claude, None, true, None)
                .await
                .unwrap();
        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.target_protocol, AiProtocol::AnthropicMessages);
        // `apiKeyField: "authorization"` overrides the Anthropic x-api-key default.
        assert_eq!(candidate.auth_strategy, ProviderAuthStrategy::Bearer);
        assert!(candidate.is_full_url);
        assert_eq!(candidate.base_url, "https://example.com/v1/messages");
        assert_eq!(
            candidate.model_mapping.rewrite_rules,
            vec![ModelRewriteRule {
                from: "old-model".to_string(),
                to: "new-model".to_string(),
            }]
        );
    }

    /// Agent provider records declare positive vision capability on `models[]`.
    /// `supports_images = true` must reach `image_capable_models`, while the
    /// default `false` (unknown/unset) must NOT force a model into
    /// `text_only_models` and break image passthrough.
    #[tokio::test]
    async fn agent_provider_models_reach_the_predictive_image_policy() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input = AgentProviderInput {
            name: "Agent vision".to_string(),
            base_url: "https://example.com/v1".to_string(),
            api_key: "k".to_string(),
            api_format: "openai_chat".to_string(),
            default_model: "default-model".to_string(),
            models: vec![
                AgentModelDto {
                    id: "glm-5.1".to_string(),
                    supports_images: true,
                    ..AgentModelDto::default()
                },
                AgentModelDto {
                    id: "default-model".to_string(),
                    ..AgentModelDto::default()
                },
            ],
            notes: None,
            meta: Some(serde_json::json!({
                "allowTextOnlyModelHeuristic": true
            })),
        };
        store::create_agent_provider(&db, "demo", &input).unwrap();

        let candidates =
            load_agent_candidate_providers(&db, "agent:demo", GatewayCliKey::Kimi, None, true, None)
                .await
                .unwrap();
        assert_eq!(candidates.len(), 1);
        let meta = &candidates[0].meta;
        assert!(meta
            .image_capable_models
            .contains(&"glm-5.1".to_string()));
        assert!(!meta.text_only_models.contains(&"default-model".to_string()));
        assert!(!meta.text_only_models.contains(&"glm-5.1".to_string()));
        assert!(!meta
            .image_capable_models
            .contains(&"default-model".to_string()));

        let body = |model: &str| {
            serde_json::to_vec(&serde_json::json!({
                "model": model,
                "messages": [{
                    "role": "user",
                    "content": [
                        {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
                    ]
                }]
            }))
            .unwrap()
        };
        // Explicit `supports_images: true` keeps images even when the text-only
        // model heuristic would otherwise strip `glm-5.1`.
        let vision =
            crate::coding::proxy_gateway::runtime::upstream::apply_predictive_media_policy_for_test(
                meta,
                body("glm-5.1"),
            );
        assert_eq!(vision["messages"][0]["content"][0]["type"], "image_url");

        // A default `supports_images: false` model is NOT forced into
        // `text_only_models` and keeps images untouched under auto policy.
        let unknown_auto =
            crate::coding::proxy_gateway::runtime::upstream::apply_predictive_media_policy_for_test(
                meta,
                body("default-model"),
            );
        assert_eq!(unknown_auto["messages"][0]["content"][0]["type"], "image_url");
    }

    fn gateway_settings_on(port: u16) -> ProxyGatewaySettings {
        ProxyGatewaySettings {
            listen_host: "127.0.0.1".to_string(),
            listen_port: port,
            ..ProxyGatewaySettings::default()
        }
    }

    fn claude_plugin_route_record(base_url: &str) -> Value {
        serde_json::json!({
            "id": "plugin-route",
            "name": "Plugin route",
            "category": "custom",
            "settings_config": serde_json::json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "ANTHROPIC_AUTH_TOKEN": "placeholder"
                }
            }).to_string(),
            "is_disabled": false
        })
    }

    #[test]
    fn remote_plugin_urls_are_not_treated_as_local_plugin_routes() {
        let settings = gateway_settings_on(37123);

        for remote in [
            "http://192.0.2.10:37123/plugin/model-router",
            "http://192.0.2.10:37123/plugin/demo/v1",
            "http://127.0.0.1:47123/plugin/model-router",
        ] {
            let result = provider_from_record(
                GatewayCliKey::Claude,
                claude_plugin_route_record(remote),
                Some(&settings),
            )
            .unwrap()
            .unwrap();
            assert!(
                result.plugin_provider.is_none(),
                "{remote} must not be treated as a local plugin route"
            );
        }

        let local = provider_from_record(
            GatewayCliKey::Claude,
            claude_plugin_route_record("http://127.0.0.1:37123/plugin/model-router"),
            Some(&settings),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            local
                .plugin_provider
                .as_ref()
                .map(|reference| reference.provider_id.as_str()),
            Some("model-router")
        );

        // The live listener address is honored alongside the persisted port.
        let active = provider_from_record_with_listen_addr(
            GatewayCliKey::Claude,
            claude_plugin_route_record("http://127.0.0.1:41234/plugin/demo"),
            Some(&settings),
            Some("127.0.0.1:41234".parse().unwrap()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            active
                .plugin_provider
                .as_ref()
                .map(|reference| reference.provider_id.as_str()),
            Some("demo")
        );
    }

    #[tokio::test]
    async fn agent_candidates_prefer_record_plugin_link_over_base_url() {
        use crate::plugins::agent_rt::store::{self, AgentModelDto, AgentProviderInput};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = gateway_settings_on(37123);
        let input = |name: &str, base_url: &str, meta: Option<Value>| AgentProviderInput {
            name: name.to_string(),
            base_url: base_url.to_string(),
            api_key: "k".to_string(),
            api_format: "openai_chat".to_string(),
            default_model: "m".to_string(),
            models: vec![AgentModelDto {
                id: "m".to_string(),
                ..AgentModelDto::default()
            }],
            notes: None,
            meta,
        };

        // Remote `/plugin/model-router` without any plugin link is not local.
        let remote = store::create_agent_provider_in_scope(
            &db,
            "agent:demo",
            &input(
                "Remote",
                "http://192.0.2.10:37123/plugin/model-router/v1",
                None,
            ),
        )
        .unwrap();
        store::create_agent_provider_in_scope(
            &db,
            "agent:demo",
            &input("Remote demo", "http://192.0.2.10:37123/plugin/demo/v1", None),
        )
        .unwrap();
        // A plugin-center record keeps its plugin link even when its base URL
        // port no longer matches the current gateway port.
        let linked = store::upsert_plugin_provider_in_scope(
            &db,
            "agent:demo",
            "model-router",
            "Linked router",
            "http://127.0.0.1:47123/plugin/model-router/v1",
            vec![crate::plugins::agent_rt::store::AgentModelRecord {
                id: "m".to_string(),
                name: "m".to_string(),
                ..Default::default()
            }],
        )
        .unwrap();
        // A meta pluginProvider reference is also trusted.
        let meta_linked = store::create_agent_provider_in_scope(
            &db,
            "agent:demo",
            &input(
                "Meta linked",
                "http://192.0.2.10:37123/plugin/demo/v1",
                Some(serde_json::json!({
                    "pluginProvider": { "pluginSpec": "demo-plugin", "providerId": "demo" }
                })),
            ),
        )
        .unwrap();
        // A plain local `/plugin/<id>` URL is recognized at runtime.
        let local = store::create_agent_provider_in_scope(
            &db,
            "agent:demo",
            &input(
                "Local",
                "http://127.0.0.1:37123/plugin/model-router/v1",
                None,
            ),
        )
        .unwrap();
        // A local `/plugin/<id>##` endpoint must not stay a full URL, or the
        // plugin bridge cannot append protocol paths.
        let local_full_marker = store::create_agent_provider_in_scope(
            &db,
            "agent:demo",
            &input(
                "Local raw full url",
                "http://127.0.0.1:37123/plugin/model-router/v1##",
                None,
            ),
        )
        .unwrap();

        let candidates = load_agent_candidate_providers(
            &db,
            "agent:demo",
            GatewayCliKey::Claude,
            Some(&settings),
            true,
            None,
        )
        .await
        .unwrap();
        let by_id = |id: &str| {
            candidates
                .iter()
                .find(|candidate| candidate.id == id)
                .unwrap_or_else(|| panic!("missing candidate {id}"))
        };

        assert!(by_id(&remote.id).plugin_provider.is_none());
        assert!(by_id(&linked.id).plugin_provider.as_ref().is_some_and(|reference| {
            reference.provider_id == "model-router"
        }));
        assert_eq!(
            by_id(&meta_linked.id)
                .plugin_provider
                .as_ref()
                .map(|reference| (reference.plugin_spec.as_str(), reference.provider_id.as_str())),
            Some(("demo-plugin", "demo"))
        );
        assert_eq!(
            by_id(&local.id)
                .plugin_provider
                .as_ref()
                .map(|reference| reference.provider_id.as_str()),
            Some("model-router")
        );
        let local_full_marker_candidate = by_id(&local_full_marker.id);
        assert!(!local_full_marker_candidate.is_full_url);
        assert_eq!(
            local_full_marker_candidate.base_url,
            "http://127.0.0.1:37123/plugin/model-router/v1"
        );
        assert!(local_full_marker_candidate.plugin_provider.is_some());
    }

    #[test]
    fn plugin_provider_records_extract_the_cli_stored_api_key() {
        let cases: Vec<(GatewayCliKey, serde_json::Value, &str)> = vec![
            (
                GatewayCliKey::Claude,
                serde_json::json!({"env": {"ANTHROPIC_AUTH_TOKEN": "sk-atb-claude"}}),
                "sk-atb-claude",
            ),
            (
                GatewayCliKey::ClaudeDesktop,
                serde_json::json!({"env": {"ANTHROPIC_API_KEY": "sk-atb-desktop"}}),
                "sk-atb-desktop",
            ),
            (
                GatewayCliKey::Codex,
                serde_json::json!({"auth": {"OPENAI_API_KEY": "sk-atb-codex"}}),
                "sk-atb-codex",
            ),
            (
                GatewayCliKey::Grok,
                serde_json::json!({"auth": {"API_KEY": "sk-atb-grok"}}),
                "sk-atb-grok",
            ),
            (
                GatewayCliKey::Kimi,
                serde_json::json!({"auth": {"API_KEY": "sk-atb-kimi"}}),
                "sk-atb-kimi",
            ),
            (
                GatewayCliKey::Kimi,
                serde_json::json!({
                    "providerConfigs": {
                        "first": {"api_key": "  "},
                        "second": {"api_key": "sk-atb-kimi-config"}
                    }
                }),
                "sk-atb-kimi-config",
            ),
            (
                GatewayCliKey::Gemini,
                serde_json::json!({"env": {"GEMINI_API_KEY": "sk-atb-gemini"}}),
                "sk-atb-gemini",
            ),
            (
                GatewayCliKey::Workbuddy,
                serde_json::json!({
                    "baseUrl": "http://127.0.0.1:37123/plugin/demo/v1",
                    "apiKey": "sk-atb-workbuddy"
                }),
                "sk-atb-workbuddy",
            ),
            (
                GatewayCliKey::Codebuddy,
                serde_json::json!({
                    "baseUrl": "http://127.0.0.1:37123/plugin/demo/v1",
                    "apiKey": "sk-atb-codebuddy"
                }),
                "sk-atb-codebuddy",
            ),
        ];
        for (cli_key, settings, expected) in cases {
            let record = serde_json::json!({
                "id": "plugin-demo",
                "name": "Plugin",
                "settings_config": serde_json::to_string(&settings).unwrap(),
                "meta": {
                    "pluginProvider": {
                        "pluginSpec": "demo-plugin",
                        "providerId": "demo",
                        "accountStrategy": "auto_rotate"
                    }
                }
            });
            let provider = provider_from_record_for_test(cli_key, record)
                .expect("parse")
                .expect("enabled");
            assert_eq!(provider.api_key, expected, "{cli_key:?}");
        }
    }

    #[test]
    fn plugin_provider_record_without_key_falls_back_to_placeholder() {
        let record = serde_json::json!({
            "id": "plugin-demo",
            "name": "Plugin",
            "settings_config": "{}",
            "meta": {
                "pluginProvider": {
                    "pluginSpec": "demo-plugin",
                    "providerId": "demo",
                    "accountStrategy": "auto_rotate"
                }
            }
        });
        let provider = provider_from_record_for_test(GatewayCliKey::Claude, record)
            .expect("parse")
            .expect("enabled");
        assert_eq!(provider.api_key, "plugin-managed");
    }

    #[test]
    fn manual_custom_provider_pointing_at_local_plugin_keeps_its_api_key() {
        let settings = ProxyGatewaySettings {
            listen_host: "127.0.0.1".to_string(),
            listen_port: 37123,
            ..ProxyGatewaySettings::default()
        };
        let record = serde_json::json!({
            "id": "custom-provider",
            "name": "Manual router",
            "category": "custom",
            "is_disabled": false,
            "settings_config": serde_json::to_string(&serde_json::json!({
                "env": {
                    "ANTHROPIC_AUTH_TOKEN": "sk-atb-manual",
                    "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/plugin/model-router/v1"
                }
            }))
            .unwrap(),
            "meta": {"apiFormat": "anthropic_messages"}
        });
        let provider = provider_from_record_with_listen_addr(
            GatewayCliKey::Claude,
            record,
            Some(&settings),
            Some("127.0.0.1:37123".parse().unwrap()),
        )
        .expect("parse")
        .expect("enabled");
        assert_eq!(provider.api_key, "sk-atb-manual");
        assert_eq!(
            provider
                .plugin_provider
                .as_ref()
                .map(|reference| reference.provider_id.as_str()),
            Some("model-router")
        );
    }

    #[test]
    fn root_compat_maps_local_root_urls_to_the_model_router_provider() {
        let settings = gateway_settings_on(37123);

        for url in [
            "http://127.0.0.1:37123",
            "http://127.0.0.1:37123/",
            "http://127.0.0.1:37123/v1",
            "http://127.0.0.1:37123/v1beta",
            "http://localhost:37123/v1beta##",
        ] {
            let disabled = provider_from_record_with_root_compat(
                GatewayCliKey::Claude,
                claude_plugin_route_record(url),
                Some(&settings),
                false,
            )
            .unwrap()
            .unwrap();
            assert!(
                disabled.plugin_provider.is_none(),
                "{url}: disabled switch must keep rejecting root paths"
            );

            let enabled = provider_from_record_with_root_compat(
                GatewayCliKey::Claude,
                claude_plugin_route_record(url),
                Some(&settings),
                true,
            )
            .unwrap()
            .unwrap();
            assert_eq!(
                enabled
                    .plugin_provider
                    .as_ref()
                    .map(|reference| reference.provider_id.as_str()),
                Some("model-router"),
                "{url}"
            );
            assert!(!enabled.is_full_url, "{url}");
        }

        for rejected in [
            "http://127.0.0.1:37123/openai/v1",
            "http://127.0.0.1:37123/anthropic",
            "http://127.0.0.1:37123/v1/chat/completions",
            "http://192.0.2.10:37123/v1",
            "http://127.0.0.1:47123/v1",
        ] {
            let provider = provider_from_record_with_root_compat(
                GatewayCliKey::Claude,
                claude_plugin_route_record(rejected),
                Some(&settings),
                true,
            )
            .unwrap()
            .unwrap();
            assert!(provider.plugin_provider.is_none(), "{rejected}");
        }
    }
}
