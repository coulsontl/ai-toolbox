pub mod agent;
pub mod family_sync;
pub mod manifest;

use self::manifest::{
    validate_backup_rel_path, CliProxyManifest, CliProxyManifestFile, PreAggregateCodexCatalog,
};
use super::paths::ProxyGatewayPaths;
use super::provider_protocol::client_alias_for_upstream;
use super::runtime::{
    load_candidate_providers, load_candidate_providers_with_settings_and_selection,
    provider_priority_entries, GatewayProviderSelection, UpstreamProvider,
};
use super::settings;
use super::types::{
    GatewayAggregateConfig, GatewayCliKey, GatewayCliStatusDot, GatewayCliTakeoverState,
    GatewayCliTakeoverStatus, GatewayManagedTarget, GatewayProxyMode, ProviderPriorityEntry,
    ProxyGatewaySettings, ProxyGatewayStatus, ProxyGatewayStopPreflight,
};
use crate::coding::claude_desktop::config_writer as claude_desktop_config_writer;
use crate::coding::codex::commands::{
    extract_codex_model_discovery_enabled, get_codex_provider_from_sqlite,
    is_codex_ai_toolbox_model_catalog_pointer,
};
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::runtime_location::{self, RuntimeLocationMode};
use crate::db::helpers::{db_get, db_list};
use crate::db::schema::{Cli, DbTable};
use crate::db::SqliteDbState;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::{value, DocumentMut, Item};

const GATEWAY_PROVIDER_ID: &str = "ai-toolbox-gateway";
pub(super) const GATEWAY_API_KEY: &str = "ai-toolbox-gateway";
const CLAUDE_STANDARD_MODEL: &str = "claude-sonnet-5";
const CLAUDE_STANDARD_HAIKU_MODEL: &str = "claude-haiku-4-5";
const CLAUDE_STANDARD_SONNET_MODEL: &str = "claude-sonnet-5";
const CLAUDE_STANDARD_OPUS_MODEL: &str = "claude-opus-5";
const CLAUDE_STANDARD_FABLE_MODEL: &str = "claude-fable-5";
const CLAUDE_SETTINGS_KIND: &str = "claude_settings_json";
/// Claude Code reads this env switch in Auto mode: `"0"` forces the local
/// client-side classifier instead of asking the server for `safeguard_results`.
const CLAUDE_AUTO_MODE_SERVER_ENV_KEY: &str = "CLAUDE_CODE_AUTO_MODE_SERVER";
const CLAUDE_AUTO_MODE_SERVER_POINTER: &str = "/env/CLAUDE_CODE_AUTO_MODE_SERVER";
const CLAUDE_AUTO_MODE_SERVER_MANAGED_FIELD: &str = "env.CLAUDE_CODE_AUTO_MODE_SERVER";
const CODEX_CONFIG_KIND: &str = "codex_config_toml";
const CODEX_AUTH_KIND: &str = "codex_auth_json";
const GROK_CONFIG_KIND: &str = "grok_config_toml";
const KIMI_CONFIG_KIND: &str = "kimi_config_toml";
/// WorkBuddy desktop custom-model file. Takeover rewrites each entry's
/// `url` / `apiKey`; the file also holds product-owned keys, so the whole file
/// is backed up and restored rather than field-patched back.
const WORKBUDDY_MODELS_KIND: &str = "workbuddy_models_json";
const CODEBUDDY_MODELS_KIND: &str = "codebuddy_models_json";
const GEMINI_ENV_KIND: &str = "gemini_env";
const GEMINI_SETTINGS_KIND: &str = "gemini_settings_json";
const ANTIGRAVITY_ENV_KIND: &str = "antigravity_env";
const ANTIGRAVITY_SETTINGS_KIND: &str = "antigravity_settings_json";
const DESKTOP_NORMAL_CONFIG_KIND: &str = "claude_desktop_normal_config_json";
const DESKTOP_THREEP_CONFIG_KIND: &str = "claude_desktop_threep_config_json";
const DESKTOP_PROFILE_KIND: &str = "claude_desktop_profile_json";
const DESKTOP_META_KIND: &str = "claude_desktop_meta_json";

// Claude Desktop's gateway-managed fields, expressed as JSON paths so the
// manifest tracks what the gateway owns per file.
const DESKTOP_NORMAL_MANAGED_FIELDS: [&str; 1] = ["deploymentMode"];

const DESKTOP_THREEP_MANAGED_FIELDS: [&str; 6] = [
    "deploymentMode",
    "enterpriseConfig.disableDeploymentModeChooser",
    "enterpriseConfig.inferenceGatewayApiKey",
    "enterpriseConfig.inferenceGatewayAuthScheme",
    "enterpriseConfig.inferenceGatewayBaseUrl",
    "enterpriseConfig.inferenceProvider",
];

// The on-disk 3P profile file is wholly owned by the gateway.
const DESKTOP_PROFILE_MANAGED_FIELDS: [&str; 5] = [
    "inferenceGatewayApiKey",
    "inferenceGatewayBaseUrl",
    "inferenceProvider",
    "inferenceModels",
    "coworkEgressAllowedHosts",
];

const DESKTOP_META_MANAGED_FIELDS: [&str; 2] = ["appliedId", "entries"];

/// Sentinel token written into Claude Desktop's 3P profile auth so the gateway
/// profile remains syntactically complete; the local gateway does not require it.
const DESKTOP_GATEWAY_API_KEY: &str = GATEWAY_API_KEY;

const CLAUDE_MANAGED_FIELDS: [&str; 16] = [
    "env.ANTHROPIC_BASE_URL",
    "env.ANTHROPIC_AUTH_TOKEN",
    "env.ANTHROPIC_API_KEY",
    "env.ANTHROPIC_MODEL",
    "env.ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "env.ANTHROPIC_DEFAULT_SONNET_MODEL",
    "env.ANTHROPIC_DEFAULT_OPUS_MODEL",
    "env.ANTHROPIC_DEFAULT_FABLE_MODEL",
    "env.ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME",
    "env.ANTHROPIC_DEFAULT_SONNET_MODEL_NAME",
    "env.ANTHROPIC_DEFAULT_OPUS_MODEL_NAME",
    "env.ANTHROPIC_DEFAULT_FABLE_MODEL_NAME",
    "env.CLAUDE_CODE_SUBAGENT_MODEL",
    "env.ANTHROPIC_CUSTOM_MODEL_OPTION",
    "env.ANTHROPIC_CUSTOM_MODEL_OPTION_NAME",
    CLAUDE_AUTO_MODE_SERVER_MANAGED_FIELD,
];

const CLAUDE_MODEL_FIELD_POINTERS: [&str; 12] = [
    "/env/ANTHROPIC_MODEL",
    "/env/ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "/env/ANTHROPIC_DEFAULT_SONNET_MODEL",
    "/env/ANTHROPIC_DEFAULT_OPUS_MODEL",
    "/env/ANTHROPIC_DEFAULT_FABLE_MODEL",
    "/env/ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME",
    "/env/ANTHROPIC_DEFAULT_SONNET_MODEL_NAME",
    "/env/ANTHROPIC_DEFAULT_OPUS_MODEL_NAME",
    "/env/ANTHROPIC_DEFAULT_FABLE_MODEL_NAME",
    "/env/CLAUDE_CODE_SUBAGENT_MODEL",
    "/env/ANTHROPIC_CUSTOM_MODEL_OPTION",
    "/env/ANTHROPIC_CUSTOM_MODEL_OPTION_NAME",
];

const CLAUDE_LEGACY_REASONING_MODEL_POINTER: &str = "/env/ANTHROPIC_REASONING_MODEL";

/// Default Codex model_provider id used by AI Toolbox / unified history.
const DEFAULT_CODEX_PROVIDER_ID: &str = "custom";

const CODEX_AUTH_MANAGED_FIELDS: [&str; 2] = ["OPENAI_API_KEY", "auth_mode"];
/// "No `[agents]` keys are managed": the value every non-aggregate manifest
/// resolves to, so single/failover restores never touch that section.
static DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS:
    crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults =
    crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults {
        model: None,
        reasoning_effort: None,
    };
const GROK_CONFIG_MANAGED_FIELDS: [&str; 2] = ["models.default", "model.ai-toolbox-gateway"];

/// Default Kimi provider table key (official managed provider). Custom applied
/// providers project their own key, so the takeover target is resolved from
/// `default_model -> models.<key>.provider` at patch/status/WSL time.
const DEFAULT_KIMI_PROVIDER_KEY: &str = "managed:kimi-code";

const GEMINI_MANAGED_ENV_KEYS: [&str; 14] = [
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
    "GOOGLE_VERTEX_BASE_URL",
    "GOOGLE_GENAI_USE_GCA",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GEMINI_CLI_USE_COMPUTE_ADC",
    "GEMINI_CLI_CUSTOM_HEADERS",
    "GEMINI_MODEL",
    "GEMINI_API_KEY_AUTH_MECHANISM",
    "GOOGLE_GENAI_API_VERSION",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_PROJECT_ID",
    "GOOGLE_CLOUD_LOCATION",
];

const GEMINI_SETTINGS_MANAGED_FIELDS: [&str; 1] = ["security.auth.selectedType"];
const ANTIGRAVITY_MANAGED_ENV_KEYS: [&str; 14] = GEMINI_MANAGED_ENV_KEYS;
const ANTIGRAVITY_SETTINGS_MANAGED_FIELDS: [&str; 1] = GEMINI_SETTINGS_MANAGED_FIELDS;
const NO_PROXYABLE_PROVIDER_MESSAGE: &str = "No proxyable providers are configured. Official subscription providers use CLI-native OAuth and cannot be routed through the gateway.";

#[derive(Debug, Clone)]
struct CliProxyTarget {
    kind: &'static str,
    path: PathBuf,
    managed_fields: Vec<String>,
}

fn static_managed_fields(fields: &[&str]) -> Vec<String> {
    fields.iter().map(|field| (*field).to_string()).collect()
}

fn codex_config_managed_fields_for_provider(provider_id: &str) -> Vec<String> {
    vec![
        format!("model_providers.{provider_id}.base_url"),
        format!("model_providers.{provider_id}.wire_api"),
        format!("model_providers.{provider_id}.supports_websockets"),
        format!("model_providers.{provider_id}.experimental_bearer_token"),
        format!("model_providers.{provider_id}.model_catalog_url"),
        "features.api_key_model_discovery".to_string(),
    ]
}

/// Write the `[agents]` defaults an aggregate takeover manages.
///
/// Only the two allowlisted keys are touched; every other `[agents]` entry
/// (`enabled`, `max_concurrent_threads_per_session`, …) is preserved verbatim,
/// because the user's own settings live in the same table. An empty
/// `defaults` is a no-op, so single and failover takeovers never see this
/// section change at all.
fn patch_codex_agent_defaults(
    path: &Path,
    defaults: &crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults,
) -> Result<(), String> {
    use crate::coding::proxy_gateway::cli_proxy::manifest::{
        CODEX_AGENT_EFFORT_KEY, CODEX_AGENT_MODEL_KEY,
    };
    if defaults.is_empty() {
        return Ok(());
    }
    let mut document = read_or_new_toml_document(path)?;
    let agents = document
        .as_table_mut()
        .entry("agents")
        .or_insert(Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| "Codex [agents] must be a table".to_string())?;
    if let Some(model) = &defaults.model {
        agents.insert(CODEX_AGENT_MODEL_KEY, value(model.as_str()));
    }
    if let Some(effort) = &defaults.reasoning_effort {
        agents.insert(CODEX_AGENT_EFFORT_KEY, value(effort.as_str()));
    }
    write_toml_file(path, &document)
}

/// Reconcile the `[agents]` keys a takeover managed against the pre-takeover
/// backup.
///
/// Per-key, not section-wide: a key the takeover never wrote is left alone, and
/// a key that existed before the takeover gets its original value back. A key
/// the takeover introduced is removed rather than blanked, so restoring direct
/// mode leaves `config.toml` byte-identical to the pre-takeover state for the
/// fields this feature owns.
fn restore_codex_agent_defaults(
    document: &mut DocumentMut,
    backup: Option<&DocumentMut>,
    managed: &crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults,
) {
    use crate::coding::proxy_gateway::cli_proxy::manifest::{
        CODEX_AGENT_EFFORT_KEY, CODEX_AGENT_MODEL_KEY,
    };
    if managed.is_empty() {
        return;
    }
    let backup_agents = backup
        .and_then(|backup_document| backup_document.as_table().get("agents"))
        .and_then(Item::as_table);

    let Some(agents) = document
        .as_table_mut()
        .get_mut("agents")
        .and_then(Item::as_table_mut)
    else {
        return;
    };
    for key in [CODEX_AGENT_MODEL_KEY, CODEX_AGENT_EFFORT_KEY] {
        if !managed.manages(key) {
            continue;
        }
        match backup_agents
            .and_then(|table| table.get(key))
            .and_then(Item::as_str)
        {
            Some(previous) => {
                agents.insert(key, value(previous));
            }
            None => {
                agents.remove(key);
            }
        }
    }
}

/// Reconcile the `[agents]` keys an aggregate takeover manages without going
/// through a full direct restore.
///
/// Used by the aggregate → single disengage path, which keeps the gateway
/// takeover but must stop owning `[agents]` — leaving the keys behind would
/// point the subagent default at an aggregate slug that nothing routes once the
/// aggregate catalog is retired.
fn reconcile_codex_agent_defaults_on_leave(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    targets: &CliProxyTargets,
    manifest: &CliProxyManifest,
) -> Result<(), String> {
    let Some(managed) = manifest
        .aggregate
        .as_ref()
        .map(|aggregate| &aggregate.subagent)
    else {
        return Ok(());
    };
    if managed.is_empty() || cli_key != GatewayCliKey::Codex {
        return Ok(());
    }
    let path = required_target_path(targets, CODEX_CONFIG_KIND)?;
    if !path.exists() {
        return Ok(());
    }
    let backup_content = backup_content(paths, cli_key, manifest, CODEX_CONFIG_KIND)?;
    let backup = backup_content
        .as_deref()
        .map(|content| parse_toml_document(content, "Codex gateway backup"))
        .transpose()?;
    let mut document = read_or_new_toml_document(path)?;
    restore_codex_agent_defaults(&mut document, backup.as_ref(), managed);
    remove_empty_toml_table(&mut document, "agents");
    write_toml_file(path, &document)
}

fn is_codex_gateway_managed_fields(managed_fields: &[String]) -> bool {
    managed_fields.iter().any(|field| {
        field == "model_providers.ai-toolbox-gateway"
            || (field.starts_with("model_providers.") && field.ends_with(".base_url"))
    })
}

fn kimi_config_managed_fields_for_provider(provider_key: &str) -> Vec<String> {
    vec![
        format!("providers.{provider_key}.type"),
        format!("providers.{provider_key}.base_url"),
        format!("providers.{provider_key}.api_key"),
    ]
}

fn is_kimi_gateway_managed_fields(managed_fields: &[String]) -> bool {
    managed_fields
        .iter()
        .any(|field| field.starts_with("providers.") && field.ends_with(".base_url"))
}

#[derive(Debug, Clone)]
struct CliProxyTargets {
    runtime_root: PathBuf,
    is_wsl_direct: bool,
    files: Vec<CliProxyTarget>,
}

#[derive(Debug, Clone, Default)]
struct GatewayStatusProxyDetails {
    mode: Option<GatewayProxyMode>,
    primary_provider_id: Option<String>,
    aggregate: Option<GatewayAggregateConfig>,
    provider_priorities: Vec<ProviderPriorityEntry>,
}

impl GatewayStatusProxyDetails {
    fn from_manifest(manifest: &CliProxyManifest) -> Self {
        Self {
            mode: Some(manifest.mode),
            primary_provider_id: Some(manifest.primary_provider_id.clone()),
            aggregate: manifest
                .aggregate
                .as_ref()
                .map(|aggregate| GatewayAggregateConfig {
                    provider_ids: aggregate.provider_ids.clone(),
                    separator: aggregate.separator.clone(),
                    aliases: aggregate.aliases.clone(),
                    naming: aggregate.naming,
                    cross_site_failover: aggregate.cross_site_failover,
                    subagent_exposed_models: aggregate.subagent_exposed_models.clone(),
                    subagent: (!aggregate.subagent.is_empty()).then(|| {
                        super::types::GatewayAggregateSubagentDefaults::from(&aggregate.subagent)
                    }),
                }),
            provider_priorities: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ManifestReadError {
    Io(String),
    ManifestNeedsReengage(String),
    Parse(String),
}

impl std::fmt::Display for ManifestReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) | Self::ManifestNeedsReengage(message) | Self::Parse(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl ManifestReadError {
    fn needs_reengage(&self) -> bool {
        matches!(self, Self::ManifestNeedsReengage(_))
    }
}

pub async fn cli_takeover_statuses(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    gateway_status: &ProxyGatewayStatus,
) -> Vec<GatewayCliTakeoverStatus> {
    let mut statuses = Vec::new();
    for cli_key in GatewayCliKey::supported_mvp() {
        statuses.push(cli_takeover_status(db, paths, cli_key, gateway_status).await);
    }
    statuses
}

pub async fn cli_takeover_status(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    gateway_status: &ProxyGatewayStatus,
) -> GatewayCliTakeoverStatus {
    if !is_supported_cli(cli_key) {
        return build_status(
            cli_key,
            GatewayCliTakeoverState::Unsupported,
            GatewayCliStatusDot::Gray,
            false,
            false,
            gateway_status.base_url.clone(),
            None,
            Vec::new(),
            Some("This CLI is not supported by the gateway MVP".to_string()),
        );
    }

    let targets = match resolve_targets(db, cli_key).await {
        Ok(targets) => targets,
        Err(error) => {
            return build_status(
                cli_key,
                GatewayCliTakeoverState::Error,
                GatewayCliStatusDot::Red,
                false,
                false,
                gateway_status.base_url.clone(),
                None,
                Vec::new(),
                Some(error),
            )
        }
    };
    let managed_targets = managed_targets_from_current(&targets);

    let manifest = match read_manifest(paths, cli_key) {
        Ok(manifest) => manifest,
        Err(error) => {
            let can_takeover = error.needs_reengage() && gateway_status.running;
            let can_restore_direct = error.needs_reengage();
            return build_status(
                cli_key,
                GatewayCliTakeoverState::Error,
                GatewayCliStatusDot::Red,
                can_takeover,
                can_restore_direct,
                gateway_status.base_url.clone(),
                Some(path_to_string(&targets.runtime_root)),
                managed_targets,
                Some(error.to_string()),
            );
        }
    };

    let Some(manifest) = manifest.filter(|manifest| manifest.enabled) else {
        let has_proxyable_provider = match has_proxyable_provider(db, cli_key).await {
            Ok(has_provider) => has_provider,
            Err(error) => {
                return build_status(
                    cli_key,
                    GatewayCliTakeoverState::Error,
                    GatewayCliStatusDot::Red,
                    false,
                    false,
                    gateway_status.base_url.clone(),
                    Some(path_to_string(&targets.runtime_root)),
                    managed_targets,
                    Some(error),
                )
            }
        };
        if !has_proxyable_provider {
            return build_status(
                cli_key,
                GatewayCliTakeoverState::NoProxyProvider,
                GatewayCliStatusDot::Orange,
                false,
                false,
                gateway_status.base_url.clone(),
                Some(path_to_string(&targets.runtime_root)),
                managed_targets,
                Some(NO_PROXYABLE_PROVIDER_MESSAGE.to_string()),
            );
        }
        return build_status(
            cli_key,
            GatewayCliTakeoverState::Direct,
            GatewayCliStatusDot::Gray,
            gateway_status.running,
            false,
            gateway_status.base_url.clone(),
            Some(path_to_string(&targets.runtime_root)),
            managed_targets,
            Some(if gateway_status.running {
                "CLI is using its direct provider configuration".to_string()
            } else {
                "Start the gateway before taking over this CLI".to_string()
            }),
        );
    };

    let manifest_targets = managed_targets_from_manifest(&manifest, &targets);
    let proxy_details = proxy_details_for_manifest(db, cli_key, &manifest).await;
    let restore_available = manifest_restore_available(paths, cli_key, &manifest);
    if !restore_available {
        return build_status_with_proxy_details(
            cli_key,
            GatewayCliTakeoverState::RestoreUnavailable,
            GatewayCliStatusDot::Red,
            false,
            false,
            Some(manifest.base_origin.clone()),
            Some(path_to_string(&targets.runtime_root)),
            manifest_targets,
            proxy_details,
            Some(
                "Gateway takeover manifest exists, but one or more backups are missing".to_string(),
            ),
        );
    }

    if !gateway_status.running {
        return build_status_with_proxy_details(
            cli_key,
            GatewayCliTakeoverState::GatewayStopped,
            GatewayCliStatusDot::Orange,
            false,
            true,
            Some(manifest.base_origin.clone()),
            Some(path_to_string(&targets.runtime_root)),
            manifest_targets,
            proxy_details,
            Some("Gateway is stopped while this CLI is still routed through it".to_string()),
        );
    }

    let has_proxyable_provider = match has_proxyable_provider(db, cli_key).await {
        Ok(has_provider) => has_provider,
        Err(error) => {
            return build_status_with_proxy_details(
                cli_key,
                GatewayCliTakeoverState::Error,
                GatewayCliStatusDot::Red,
                false,
                true,
                gateway_status
                    .base_url
                    .clone()
                    .or(Some(manifest.base_origin.clone())),
                Some(path_to_string(&targets.runtime_root)),
                manifest_targets,
                proxy_details,
                Some(error),
            )
        }
    };

    let current_origin = current_cli_gateway_endpoint(cli_key, &targets)
        .ok()
        .flatten();
    let expected_current = gateway_status.base_url.as_deref().map(|base_origin| {
        let effective_origin = settings::load_settings_from_sqlite_state(db)
            .map(|settings| {
                resolve_effective_base_origin(
                    base_origin,
                    targets.is_wsl_direct,
                    &settings.wsl_host,
                )
            })
            .unwrap_or_else(|error| {
                log::warn!("Failed to resolve gateway settings for CLI status: {error}");
                base_origin.to_string()
            });
        cli_gateway_endpoint(cli_key, &effective_origin)
    });
    let expected_manifest = cli_gateway_endpoint(cli_key, &manifest.base_origin);

    let (state, dot, message) = if current_origin.as_deref() == expected_current.as_deref() {
        (
            GatewayCliTakeoverState::TakeoverApplied,
            GatewayCliStatusDot::Green,
            Some("CLI is currently routed through the running gateway".to_string()),
        )
    } else if current_origin.as_deref() == Some(expected_manifest.as_str()) {
        (
            GatewayCliTakeoverState::OutdatedOrigin,
            GatewayCliStatusDot::Orange,
            Some(
                "Gateway listen address changed; take over again to refresh CLI config".to_string(),
            ),
        )
    } else {
        (
            GatewayCliTakeoverState::Drifted,
            GatewayCliStatusDot::Orange,
            Some("CLI config no longer matches the gateway manifest; take over again or restore direct mode".to_string()),
        )
    };

    let (state, dot, message) = if !has_proxyable_provider {
        (
            GatewayCliTakeoverState::NoProxyProvider,
            GatewayCliStatusDot::Orange,
            Some(NO_PROXYABLE_PROVIDER_MESSAGE.to_string()),
        )
    } else {
        (state, dot, message)
    };

    build_status_with_proxy_details(
        cli_key,
        state,
        dot,
        gateway_status.running && has_proxyable_provider,
        true,
        gateway_status
            .base_url
            .clone()
            .or(Some(manifest.base_origin)),
        Some(path_to_string(&targets.runtime_root)),
        manifest_targets,
        proxy_details,
        message,
    )
}

pub async fn engage_single_cli(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    gateway_status: &ProxyGatewayStatus,
    primary_provider_id: String,
) -> Result<GatewayCliTakeoverStatus, String> {
    if !is_supported_cli(cli_key) {
        return Err("This CLI is not supported by the gateway MVP".to_string());
    }
    // The family products derive their channel list from `models.json`, so the
    // provider rows the candidate loader reads must be refreshed from that file
    // first — otherwise a channel added in the product is invisible to takeover.
    sync_family_store_before_engage(db, cli_key).await?;
    ensure_aggregate_takeover_can_engage_single(paths, cli_key)?;
    let Some(base_origin) = gateway_status.base_url.as_deref() else {
        return Err("Start the proxy gateway before enabling Gateway proxy".to_string());
    };
    if !gateway_status.running {
        return Err("Start the proxy gateway before enabling Gateway proxy".to_string());
    }
    let primary_provider = load_proxyable_provider(db, cli_key, &primary_provider_id).await?;
    let settings = settings::load_settings_from_sqlite_state(db)?;
    let root_compat_enabled = crate::plugins::store::get_model_router_root_compat(db);
    crate::coding::proxy_gateway::self_loop::ensure_takeover_provider_not_gateway_self_loop_with_root_compat(
        &primary_provider.base_url,
        primary_provider.plugin_provider.is_some(),
        gateway_status,
        &settings,
        root_compat_enabled,
    )?;

    let mut targets = resolve_targets(db, cli_key).await?;
    let effective_origin =
        resolve_effective_base_origin(base_origin, targets.is_wsl_direct, &settings.wsl_host);
    let mut manifest = prepare_manifest(
        paths,
        cli_key,
        &effective_origin,
        &targets,
        GatewayProxyMode::Single,
        &primary_provider_id,
    )?;
    // Persist enabled manifest + backup metadata before rewriting runtime files.
    // If apply_gateway_config fails mid-way, retry must still reuse the original .bak.
    sync_manifest_managed_fields(&mut manifest, &targets);
    write_manifest(paths, cli_key, &manifest)?;
    let codex_auth_backup_content = codex_auth_backup_content_for_cli(paths, cli_key, &manifest)?;
    if let Err(error) = apply_gateway_config(
        db,
        cli_key,
        &mut targets,
        &effective_origin,
        Some(&primary_provider),
        GatewayProxyMode::Single,
        None,
        codex_auth_backup_content.as_deref(),
        codex_auth_preservation_enabled_for_cli(db, cli_key)?,
        &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
    )
    .await
    {
        // Early enabled manifest protects the original .bak, but a failed apply must not leave
        // the CLI looking "taken over" with a half-patched runtime config.
        let _ = restore_gateway_config(cli_key, paths, &targets, &manifest);
        manifest.enabled = false;
        manifest.updated_at = chrono::Utc::now().to_rfc3339();
        let _ = write_manifest(paths, cli_key, &manifest);
        return Err(error);
    }
    sync_manifest_managed_fields(&mut manifest, &targets);
    write_manifest(paths, cli_key, &manifest)?;
    Ok(cli_takeover_status(db, paths, cli_key, gateway_status).await)
}

/// Engage aggregate mode: the Codex model list is the union of the selected
/// sites' models, each named `<site_id><sep><model>`, and the gateway routes
/// each request to the site named by that prefix.
///
/// Only Codex is supported today: aggregate mode needs a generated model
/// catalog, which is a Codex-only concept in this app.
pub async fn engage_aggregate_cli(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    gateway_status: &ProxyGatewayStatus,
    provider_ids: Vec<String>,
    separator: String,
    aliases: BTreeMap<String, String>,
    naming: crate::coding::proxy_gateway::aggregate_naming::AggregateNamingMode,
    cross_site_failover: bool,
    subagent_exposed_models: Vec<String>,
    subagent_defaults: crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults,
) -> Result<GatewayCliTakeoverStatus, String> {
    if cli_key != GatewayCliKey::Codex {
        return Err("Aggregate mode is currently supported for Codex only".to_string());
    }
    if !is_supported_cli(cli_key) {
        return Err("This CLI is not supported by the gateway MVP".to_string());
    }
    crate::coding::proxy_gateway::cli_proxy::manifest::validate_aggregate_separator(&separator)?;
    let Some(base_origin) = gateway_status.base_url.as_deref() else {
        return Err("Start the proxy gateway before enabling Gateway proxy".to_string());
    };
    if !gateway_status.running {
        return Err("Start the proxy gateway before enabling Gateway proxy".to_string());
    }

    // Every selected site must be a proxyable provider right now, otherwise the
    // manifest would name candidates that the runtime rejects on every request.
    let gateway_settings = settings::load_settings_from_sqlite_state(db)?;
    let root_compat_enabled = crate::plugins::store::get_model_router_root_compat(db);
    let available = load_candidate_providers(db, cli_key).await?;
    let mut ordered_ids = Vec::with_capacity(provider_ids.len());
    let mut ordered_providers = Vec::with_capacity(provider_ids.len());
    let available_ids = available
        .iter()
        .map(|provider| provider.id.clone())
        .collect::<Vec<_>>();
    for id in &provider_ids {
        if ordered_ids.iter().any(|existing| existing == id) {
            return Err(format!("Aggregate site '{id}' is selected more than once"));
        }
        let Some(provider) = available.iter().find(|provider| &provider.id == id) else {
            return Err(format!(
                "Site '{id}' is not available for Gateway proxy. {NO_PROXYABLE_PROVIDER_MESSAGE}"
            ));
        };
        crate::coding::proxy_gateway::self_loop::ensure_takeover_provider_not_gateway_self_loop_with_root_compat(
            &provider.base_url,
            provider.plugin_provider.is_some(),
            gateway_status,
            &gateway_settings,
            root_compat_enabled,
        )?;
        ordered_ids.push(provider.id.clone());
        ordered_providers.push(provider.clone());
    }
    if ordered_ids.is_empty() {
        return Err("Select at least one site for aggregate mode".to_string());
    }
    let aliases = aliases
        .into_iter()
        .map(|(provider_id, alias)| (provider_id, alias.trim().to_string()))
        .filter(|(_, alias)| !alias.is_empty())
        .collect::<BTreeMap<_, _>>();
    if let Some(unknown_provider_id) = aliases
        .keys()
        .find(|provider_id| !ordered_ids.iter().any(|id| id == *provider_id))
    {
        return Err(format!(
            "Aggregate alias references unselected site '{unknown_provider_id}'"
        ));
    }
    // Explicit aliases are user input and must fail loudly (the negative path in
    // the acceptance criteria). Derived display-name prefixes below never fail:
    // they silently fall back to the provider id instead.
    crate::coding::proxy_gateway::aggregate_naming::validate_aggregate_aliases(
        &aliases, &separator,
    )?;
    // Default the prefix to the user's own site name instead of the opaque
    // provider id whenever the user has not typed an explicit alias. Derived
    // names never fail the engage: an unusable or colliding name silently keeps
    // the provider id. Only explicit aliases are validated above.
    let selected_names = ordered_providers
        .iter()
        .map(|provider| (provider.id.clone(), provider.name.clone()))
        .collect::<Vec<_>>();
    let aliases = crate::coding::proxy_gateway::aggregate_naming::resolve_effective_site_aliases(
        &selected_names,
        &aliases,
        &available_ids,
        &separator,
    );
    // Runtime aggregate routing also keeps every enabled, unselected provider
    // addressable by its provider id as a fallback. Validate aliases against
    // that complete addressable set, not only the selected sites, so an alias
    // cannot shadow an unselected provider id.
    crate::coding::proxy_gateway::aggregate_naming::validate_aggregate_site_prefixes(
        &available_ids,
        &aliases,
    )?;

    // The primary provider keeps the legacy field populated so older code paths
    // and the session-history bucketing keep working unchanged.
    let primary_provider_id = ordered_ids[0].clone();
    let primary_provider = ordered_providers[0].clone();

    let targets = resolve_targets(db, cli_key).await?;
    let settings = settings::load_settings_from_sqlite_state(db)?;
    let effective_origin =
        resolve_effective_base_origin(base_origin, targets.is_wsl_direct, &settings.wsl_host);
    let mut naming_config = crate::coding::proxy_gateway::aggregate_naming::AggregateNamingConfig {
        separator: separator.clone(),
        aliases: aliases.clone(),
        naming,
        subagent_exposed_models:
            crate::coding::proxy_gateway::aggregate_naming::normalize_bare_model_names(
                subagent_exposed_models.iter().cloned(),
            ),
    };
    // The list is ordered: the catalog promotes its first entries into Codex's
    // five `spawn_agent` model hints. An empty list is still the legacy
    // "publish every bare name as a hidden alias, promote none" behavior the
    // provider-save re-engage replays, so it must not be refused here. The
    // settings panel is what refuses to engage with nothing selected.
    //
    // A request that selected names but normalized to nothing (only blanks) is
    // still refused: publishing every bare model instead of the requested set
    // would silently widen the catalog.
    if !subagent_exposed_models.is_empty() && naming_config.subagent_exposed_models.is_empty() {
        return Err("Select at least one bare model to expose, or clear the selection".to_string());
    }
    // Allocate the slug table before the manifest is written: the manifest is
    // the router's source of truth, so it must carry the same table the catalog
    // below is generated from.
    let site_specs = load_aggregate_site_specs(db, &ordered_providers).await?;
    let declared_bare_models =
        crate::coding::codex::commands::codex_aggregate_declared_bare_models(&site_specs);
    naming_config.subagent_exposed_models =
        crate::coding::proxy_gateway::aggregate_naming::validate_bare_model_names_declared(
            &naming_config.subagent_exposed_models,
            &declared_bare_models,
        )?;
    let slug_table =
        crate::coding::codex::commands::codex_aggregate_slug_table(&site_specs, &naming_config)?;
    // The catalog and the manifest table come from the same allocation pass,
    // so an empty table means the selected sites declare no models at all.
    if slug_table.is_empty() {
        return Err(
            "Selected sites declare no models, so no aggregate catalog was generated".to_string(),
        );
    }

    // Aggregate mode overwrites the user's `model_catalog_json` pointer and the
    // shared AI Toolbox catalog file, so snapshot that pre-engage state for the
    // manifest. A re-engage while already aggregate must keep the first
    // snapshot: capturing now would freeze the aggregate catalog as "original".
    let previous_manifest = read_manifest(paths, cli_key).ok().flatten();
    let was_aggregate_takeover = previous_manifest
        .as_ref()
        .map(|manifest| manifest.enabled && manifest.mode == GatewayProxyMode::Aggregate)
        .unwrap_or(false);
    let pre_aggregate_catalog = match reused_pre_aggregate_catalog(previous_manifest.as_ref()) {
        Some(snapshot) => Some(snapshot),
        // A legacy aggregate manifest predates the snapshot: keep the old
        // pointer-only cleanup instead of freezing the aggregate catalog.
        None if was_aggregate_takeover => None,
        None => Some(capture_codex_pre_aggregate_catalog(db).await?),
    };

    let mut manifest = prepare_manifest(
        paths,
        cli_key,
        &effective_origin,
        &targets,
        GatewayProxyMode::Aggregate,
        &primary_provider_id,
    )?;
    manifest = manifest
        .with_aggregate(
            ordered_ids.clone(),
            separator.clone(),
            aliases.clone(),
            naming,
            cross_site_failover,
            slug_table,
        )
        .with_aggregate_subagent_exposed_models(naming_config.subagent_exposed_models.clone())
        .with_aggregate_subagent_defaults(subagent_defaults.clone())
        .with_pre_aggregate_catalog(pre_aggregate_catalog);
    sync_manifest_managed_fields(&mut manifest, &targets);
    write_manifest(paths, cli_key, &manifest)?;

    let codex_auth_backup_content = codex_auth_backup_content_for_cli(paths, cli_key, &manifest)?;
    let mut targets_for_apply = resolve_targets(db, cli_key).await?;
    if let Err(error) = apply_gateway_config(
        db,
        cli_key,
        &mut targets_for_apply,
        &effective_origin,
        Some(&primary_provider),
        GatewayProxyMode::Aggregate,
        None,
        codex_auth_backup_content.as_deref(),
        codex_auth_preservation_enabled_for_cli(db, cli_key)?,
        &subagent_defaults,
    )
    .await
    {
        let _ = restore_gateway_config(cli_key, paths, &targets_for_apply, &manifest);
        manifest.enabled = false;
        manifest.updated_at = chrono::Utc::now().to_rfc3339();
        let _ = write_manifest(paths, cli_key, &manifest);
        return Err(error);
    }

    // Generate the aggregated catalog so Codex's model picker lists every
    // selected (site, model) pair. Failing here would leave Codex pointing at a
    // catalog that does not match the routing manifest, so surface the error.
    if let Err(error) =
        write_codex_aggregate_catalog_file(db, &site_specs, &naming_config, cross_site_failover)
            .await
    {
        // A manifest/config pair without its aggregate catalog is not a usable
        // takeover: Codex would have no model slugs that the router can
        // resolve. Roll back the runtime files and leave a disabled, direct
        // manifest instead of trapping the CLI in a half-engaged state. The
        // failed write may have truncated the shared catalog file, so replay
        // the pre-engage snapshot instead of leaving a half-written catalog.
        let _ = restore_gateway_config(cli_key, paths, &targets_for_apply, &manifest);
        let pre_aggregate_catalog = manifest
            .aggregate
            .as_ref()
            .and_then(|aggregate| aggregate.pre_aggregate_catalog.clone());
        retire_codex_aggregate_catalog(db, cli_key, pre_aggregate_catalog.as_ref()).await;
        manifest.enabled = false;
        manifest.mode = GatewayProxyMode::Single;
        manifest.aggregate = None;
        manifest.updated_at = chrono::Utc::now().to_rfc3339();
        let _ = write_manifest(paths, cli_key, &manifest);
        return Err(error);
    }

    sync_manifest_managed_fields(&mut manifest, &targets_for_apply);
    write_manifest(paths, cli_key, &manifest)?;
    persist_aggregate_draft(
        paths,
        cli_key,
        &GatewayAggregateConfig {
            provider_ids: ordered_ids.clone(),
            separator: separator.clone(),
            aliases: aliases.clone(),
            naming,
            cross_site_failover,
            subagent_exposed_models: naming_config.subagent_exposed_models.clone(),
            // The draft remembers the selection only; the `[agents]` defaults
            // are engage-time state the manifest owns.
            subagent: None,
        },
    );
    Ok(cli_takeover_status(db, paths, cli_key, gateway_status).await)
}

/// Save the aggregate *draft*: the site selection the settings page shows while
/// aggregate mode is not engaged.
///
/// Unlike `engage_aggregate_cli` this only writes the draft file: it needs no
/// running gateway and must not touch the CLI runtime config or the model
/// catalog, because nothing is being routed yet. The selection is validated
/// against the currently proxyable providers for the same reason engage is, so
/// the draft can never name a site the gateway would refuse.
pub async fn save_aggregate_draft(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    config: GatewayAggregateConfig,
) -> Result<GatewayAggregateConfig, String> {
    if cli_key != GatewayCliKey::Codex {
        return Err("Aggregate mode is currently supported for Codex only".to_string());
    }
    if !is_supported_cli(cli_key) {
        return Err("This CLI is not supported by the gateway MVP".to_string());
    }
    let config = normalize_aggregate_draft_config(db, cli_key, config).await?;
    super::aggregate_draft::write_aggregate_draft(paths, cli_key, &config)?;
    Ok(config)
}

/// Best-effort draft write for paths that already know the selection is valid.
///
/// Failing to remember the draft must not fail an engage that succeeded.
fn persist_aggregate_draft(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    config: &GatewayAggregateConfig,
) {
    if let Err(error) = super::aggregate_draft::write_aggregate_draft(paths, cli_key, config) {
        log::warn!("Failed to persist gateway aggregate draft: {error}");
    }
}

/// Validate and normalize a draft selection: trim ids/separator/aliases, require
/// at least one site, and reuse the engage-time alias and prefix rules.
async fn normalize_aggregate_draft_config(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    config: GatewayAggregateConfig,
) -> Result<GatewayAggregateConfig, String> {
    let separator = config.separator.trim();
    let separator = if separator.is_empty() {
        manifest::AGGREGATE_DEFAULT_SEPARATOR.to_string()
    } else {
        separator.to_string()
    };
    manifest::validate_aggregate_separator(&separator)?;

    // Aggregate mode cannot represent an empty site list, so an empty draft is
    // rejected instead of being stored as "nothing selected".
    let mut provider_ids: Vec<String> = Vec::with_capacity(config.provider_ids.len());
    for provider_id in &config.provider_ids {
        let provider_id = provider_id.trim().to_string();
        if provider_id.is_empty() || provider_ids.iter().any(|id| id == &provider_id) {
            continue;
        }
        provider_ids.push(provider_id);
    }
    if provider_ids.is_empty() {
        return Err("Select at least one site for aggregate mode".to_string());
    }

    let available = load_candidate_providers(db, cli_key).await?;
    let available_ids = available
        .iter()
        .map(|provider| provider.id.clone())
        .collect::<Vec<_>>();
    for provider_id in &provider_ids {
        if !available_ids.iter().any(|id| id == provider_id) {
            return Err(format!(
                "Site '{provider_id}' is not available for Gateway proxy. {NO_PROXYABLE_PROVIDER_MESSAGE}"
            ));
        }
    }

    // Site ids are trimmed above, so alias keys must be trimmed too: a padded key
    // would otherwise look like it addresses an unselected site.
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    for (provider_id, alias) in config.aliases {
        let provider_id = provider_id.trim().to_string();
        let alias = alias.trim().to_string();
        if provider_id.is_empty() || alias.is_empty() {
            continue;
        }
        aliases.insert(provider_id, alias);
    }
    if let Some(unknown_provider_id) = aliases
        .keys()
        .find(|provider_id| !provider_ids.iter().any(|id| id == *provider_id))
    {
        return Err(format!(
            "Aggregate alias references unselected site '{unknown_provider_id}'"
        ));
    }
    super::aggregate_naming::validate_aggregate_aliases(&aliases, &separator)?;
    super::aggregate_naming::validate_aggregate_site_prefixes(&available_ids, &aliases)?;

    let selected_providers = provider_ids
        .iter()
        .filter_map(|provider_id| {
            available
                .iter()
                .find(|provider| &provider.id == provider_id)
        })
        .cloned()
        .collect::<Vec<_>>();
    let site_specs = load_aggregate_site_specs(db, &selected_providers).await?;
    let declared_bare_models =
        crate::coding::codex::commands::codex_aggregate_declared_bare_models(&site_specs);
    let subagent_exposed_models = super::aggregate_naming::validate_bare_model_names_declared(
        &config.subagent_exposed_models,
        &declared_bare_models,
    )?;

    Ok(GatewayAggregateConfig {
        provider_ids,
        separator,
        aliases,
        naming: config.naming,
        cross_site_failover: config.cross_site_failover,
        subagent_exposed_models,
        // A draft never carries the engage-time `[agents]` defaults, so the
        // settings form shows them as unmanaged while the mode is off.
        subagent: None,
    })
}

/// Build and write the aggregate model catalog for the Codex runtime root.
async fn write_codex_aggregate_catalog_file(
    db: &SqliteDbState,
    site_specs: &[(String, String, Value)],
    naming: &crate::coding::proxy_gateway::aggregate_naming::AggregateNamingConfig,
    cross_site_failover: bool,
) -> Result<(), String> {
    use crate::coding::codex::commands as codex_commands;

    let config_dir = codex_commands::get_codex_config_dir_from_db_async(db).await?;
    if !config_dir.exists() {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create .codex directory: {e}"))?;
    }

    let written = codex_commands::write_codex_aggregate_catalog(
        &config_dir,
        site_specs,
        naming,
        cross_site_failover,
    )?;
    if !written {
        return Err(
            "Selected sites declare no models, so no aggregate catalog was generated".to_string(),
        );
    }
    // The catalog is only visible once Codex's `model_catalog_json` names it.
    // The takeover patches config.toml without touching that key, so assert it
    // here — otherwise a re-engage after a provider save (which restores direct
    // first, replaying or dropping the pointer) would leave Codex with no
    // aggregate catalog.
    codex_commands::ensure_codex_model_catalog_pointer(&config_dir)?;
    Ok(())
}

/// Reuse the first pre-aggregate catalog snapshot when the takeover is already
/// aggregate, so a re-engage cannot freeze the aggregate catalog as the
/// "original". A `None` from a legacy aggregate manifest stays snapshot-less
/// (the caller keeps the old pointer-only cleanup); a `None` from single or
/// failover means the caller captures a fresh snapshot.
fn reused_pre_aggregate_catalog(
    previous_manifest: Option<&CliProxyManifest>,
) -> Option<PreAggregateCodexCatalog> {
    previous_manifest
        .filter(|manifest| manifest.enabled && manifest.mode == GatewayProxyMode::Aggregate)
        .and_then(|manifest| manifest.aggregate.as_ref())
        .and_then(|aggregate| aggregate.pre_aggregate_catalog.clone())
}

/// Snapshot the Codex catalog state aggregate mode is about to overwrite.
async fn capture_codex_pre_aggregate_catalog(
    db: &SqliteDbState,
) -> Result<PreAggregateCodexCatalog, String> {
    use crate::coding::codex::commands as codex_commands;

    let config_dir = codex_commands::get_codex_config_dir_from_db_async(db).await?;
    codex_commands::capture_codex_pre_aggregate_catalog(&config_dir)
}

/// Read `(site_id, label, settings_config)` for each provider so the catalog
/// generator can mirror the per-site model mappings.
async fn load_aggregate_site_specs(
    db: &SqliteDbState,
    providers: &[UpstreamProvider],
) -> Result<Vec<(String, String, Value)>, String> {
    let records = db
        .with_conn(|conn| db_list(conn, DbTable::CliProvider(Cli::Codex), None))
        .map_err(|error| format!("Failed to list Codex providers: {error}"))?;

    let mut specs = Vec::with_capacity(providers.len());
    for provider in providers {
        let Some(record) = records
            .iter()
            .find(|record| record.get("id").and_then(Value::as_str) == Some(provider.id.as_str()))
        else {
            continue;
        };
        let settings_config = record
            .get("settings_config")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let settings_config = match settings_config {
            Value::String(text) => serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
            other => other,
        };
        specs.push((provider.id.clone(), provider.name.clone(), settings_config));
    }
    Ok(specs)
}

pub async fn engage_failover_cli(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    gateway_status: &ProxyGatewayStatus,
) -> Result<GatewayCliTakeoverStatus, String> {
    if !is_supported_cli(cli_key) {
        return Err("This CLI is not supported by the gateway MVP".to_string());
    }
    let Some(mut manifest) = read_manifest(paths, cli_key).map_err(|error| error.to_string())?
    else {
        return Err(
            "Enable Gateway proxy on the applied provider before enabling failover".to_string(),
        );
    };
    if !manifest.enabled {
        return Err(
            "Enable Gateway proxy on the applied provider before enabling failover".to_string(),
        );
    }
    if manifest.mode == GatewayProxyMode::Single {
        let primary_provider =
            load_proxyable_provider(db, cli_key, &manifest.primary_provider_id).await?;
        let gateway_settings = settings::load_settings_from_sqlite_state(db)?;
        let root_compat_enabled = crate::plugins::store::get_model_router_root_compat(db);
        crate::coding::proxy_gateway::self_loop::ensure_takeover_provider_not_gateway_self_loop_with_root_compat(
            &primary_provider.base_url,
            primary_provider.plugin_provider.is_some(),
            gateway_status,
            &gateway_settings,
            root_compat_enabled,
        )?;
        let mut targets = resolve_targets(db, cli_key).await?;
        let codex_auth_backup_content =
            codex_auth_backup_content_for_cli(paths, cli_key, &manifest)?;
        if let Err(error) = apply_gateway_config(
            db,
            cli_key,
            &mut targets,
            &manifest.base_origin,
            Some(&primary_provider),
            GatewayProxyMode::Failover,
            None,
            codex_auth_backup_content.as_deref(),
            codex_auth_preservation_enabled_for_cli(db, cli_key)?,
            &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
        )
        .await
        {
            // Roll back half-applied failover fields to the single-mode gateway config.
            let _ = apply_gateway_config(
                db,
                cli_key,
                &mut targets,
                &manifest.base_origin,
                Some(&primary_provider),
                GatewayProxyMode::Single,
                None,
                codex_auth_backup_content.as_deref(),
                codex_auth_preservation_enabled_for_cli(db, cli_key)?,
                &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
            )
            .await;
            return Err(error);
        }
        sync_manifest_managed_fields(&mut manifest, &targets);
        manifest.mode = GatewayProxyMode::Failover;
        manifest.updated_at = chrono::Utc::now().to_rfc3339();
        write_manifest(paths, cli_key, &manifest)?;
    }
    Ok(cli_takeover_status(db, paths, cli_key, gateway_status).await)
}

pub async fn disengage_failover_cli(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    gateway_status: &ProxyGatewayStatus,
) -> Result<GatewayCliTakeoverStatus, String> {
    if !is_supported_cli(cli_key) {
        return Err("This CLI is not supported by the gateway MVP".to_string());
    }
    let Some(mut manifest) =
        read_manifest_for_reengage(paths, cli_key, GatewayProxyMode::Single, "legacy-provider")?
    else {
        return Ok(cli_takeover_status(db, paths, cli_key, gateway_status).await);
    };
    // Both failover and aggregate fall back to single mode here: aggregate is a
    // superset of "gateway proxy on", so leaving it must restore the P0-only
    // single-mode runtime config and drop the aggregate manifest block.
    if manifest.enabled && manifest.mode != GatewayProxyMode::Single {
        // Only an aggregate takeover rewrote the shared Codex catalog file; a
        // failover takeover leaves the single-provider catalog and its pointer
        // alone, so it must not be retired here.
        let left_aggregate = manifest.mode == GatewayProxyMode::Aggregate;
        let pre_aggregate_catalog = manifest
            .aggregate
            .as_ref()
            .and_then(|aggregate| aggregate.pre_aggregate_catalog.clone());
        let primary_provider =
            load_proxyable_provider(db, cli_key, &manifest.primary_provider_id).await?;
        let mut targets = resolve_targets(db, cli_key).await?;
        let claude_backup_content = if cli_key == GatewayCliKey::Claude {
            backup_content(paths, cli_key, &manifest, CLAUDE_SETTINGS_KIND)?
                .or_else(|| Some("{}".to_string()))
        } else {
            None
        };
        let codex_auth_backup_content =
            codex_auth_backup_content_for_cli(paths, cli_key, &manifest)?;
        apply_gateway_config(
            db,
            cli_key,
            &mut targets,
            &manifest.base_origin,
            Some(&primary_provider),
            GatewayProxyMode::Single,
            claude_backup_content.as_deref(),
            codex_auth_backup_content.as_deref(),
            codex_auth_preservation_enabled_for_cli(db, cli_key)?,
            &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
        )
        .await?;
        // Stop owning the `[agents]` keys this takeover wrote. Runs before
        // `manifest.aggregate` is cleared below, because that block is what
        // records which keys we manage. Leaving them behind would point the
        // subagent default at a slug the retired catalog no longer publishes.
        reconcile_codex_agent_defaults_on_leave(paths, cli_key, &targets, &manifest)?;
        sync_manifest_managed_fields(&mut manifest, &targets);
        manifest.mode = GatewayProxyMode::Single;
        manifest.aggregate = None;
        manifest.updated_at = chrono::Utc::now().to_rfc3339();
        write_manifest(paths, cli_key, &manifest)?;

        // Falling back to single mode also leaves aggregate behind, so retire
        // the aggregated catalog here too.
        if left_aggregate {
            retire_codex_aggregate_catalog(db, cli_key, pre_aggregate_catalog.as_ref()).await;
        }
    }
    Ok(cli_takeover_status(db, paths, cli_key, gateway_status).await)
}

/// Apply the catalog state an aggregate takeover must leave behind.
///
/// Split from `retire_codex_aggregate_catalog` so the branch choice is testable
/// without a database/config-dir lookup.
fn apply_codex_aggregate_catalog_leave(
    config_dir: &Path,
    pre_aggregate_catalog: Option<&PreAggregateCodexCatalog>,
) -> Result<(), String> {
    use crate::coding::codex::commands as codex_commands;

    match pre_aggregate_catalog {
        Some(snapshot) => codex_commands::restore_codex_pre_aggregate_catalog(config_dir, snapshot),
        None => codex_commands::remove_codex_aggregate_catalog(config_dir),
    }
}

/// Leave the Codex aggregate catalog behind when aggregate mode ends.
///
/// `write_codex_aggregate_catalog` overwrites the AI Toolbox-managed Codex model
/// catalog — the same file the single-provider `apply` path writes and points
/// `model_catalog_json` at — so a takeover that stops being aggregate must stop
/// advertising those `<site>.<model>` slugs. With the snapshot captured at
/// engage time the exact pre-takeover pointer and file are restored; manifests
/// written before that snapshot existed fall back to dropping only our own
/// pointer and leaving the file for the next single-provider `apply`.
///
/// Call this from *every* path that abandons an aggregate takeover: restore
/// direct and disengage both reach it, and so does the engage rollback.
async fn retire_codex_aggregate_catalog(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    pre_aggregate_catalog: Option<&PreAggregateCodexCatalog>,
) {
    if cli_key != GatewayCliKey::Codex {
        return;
    }
    use crate::coding::codex::commands as codex_commands;

    // Best effort: this runs on the way out of aggregate mode, and a failure
    // here must not block the mode change. Both failure paths are still worth a
    // warning — a stale pointer keeps Codex advertising slugs that no longer
    // route, which is otherwise invisible until a request 404s.
    let config_dir = match codex_commands::get_codex_config_dir_from_db_async(db).await {
        Ok(config_dir) => config_dir,
        Err(error) => {
            log::warn!("Failed to resolve Codex config dir to retire aggregate catalog: {error}");
            return;
        }
    };
    let result = apply_codex_aggregate_catalog_leave(&config_dir, pre_aggregate_catalog);
    if let Err(error) = result {
        log::warn!("Failed to retire Codex aggregate model catalog: {error}");
    }
}

pub async fn restore_cli_direct(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    gateway_status: &ProxyGatewayStatus,
) -> Result<GatewayCliTakeoverStatus, String> {
    if !is_supported_cli(cli_key) {
        return Err("This CLI is not supported by the gateway MVP".to_string());
    }

    let targets = resolve_targets(db, cli_key).await?;
    let Some(mut manifest) =
        read_manifest_for_reengage(paths, cli_key, GatewayProxyMode::Single, "legacy-provider")?
    else {
        return Ok(cli_takeover_status(db, paths, cli_key, gateway_status).await);
    };
    if !manifest.enabled {
        return Ok(cli_takeover_status(db, paths, cli_key, gateway_status).await);
    }
    if !manifest_restore_available(paths, cli_key, &manifest) {
        return Err(
            "Cannot restore direct mode because one or more gateway backups are missing"
                .to_string(),
        );
    }

    restore_gateway_config(cli_key, paths, &targets, &manifest)?;
    // Leaving aggregate must also undo the catalog rewrite: the restored
    // config.toml still names the shared catalog file this takeover filled with
    // aggregate slugs. Replay the engage-time snapshot of the pointer and file,
    // otherwise Codex keeps listing slugs nothing routes (or loses the user's
    // pre-takeover pointer entirely).
    if manifest.mode == GatewayProxyMode::Aggregate {
        let pre_aggregate_catalog = manifest
            .aggregate
            .as_ref()
            .and_then(|aggregate| aggregate.pre_aggregate_catalog.clone());
        retire_codex_aggregate_catalog(db, cli_key, pre_aggregate_catalog.as_ref()).await;
    }
    // Drop original snapshots after a successful restore so the next engage re-backs up
    // the post-direct runtime files instead of reusing a stale first-engage .bak.
    clear_gateway_backups(paths, cli_key, &manifest);
    manifest.enabled = false;
    manifest.updated_at = chrono::Utc::now().to_rfc3339();
    write_manifest(paths, cli_key, &manifest)?;
    Ok(cli_takeover_status(db, paths, cli_key, gateway_status).await)
}

/// Keep a taken-over Claude Code `settings.json` in sync with the Auto mode
/// settings after the user toggles them.
///
/// The gateway owns `env.CLAUDE_CODE_AUTO_MODE_SERVER` only when the original
/// file (the backup) did not set it. When the file is rewritten, the manifest
/// is refreshed through the same writer the takeover uses so its managed
/// fields and backup hash/size stay consistent and status does not report
/// drift.
/// Returns whether `settings.json` was actually rewritten; the caller uses
/// that to decide if the change needs propagating to a WSL-direct install.
pub async fn sync_claude_auto_mode_env_if_engaged(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    settings: &ProxyGatewaySettings,
) -> Result<bool, String> {
    let cli_key = GatewayCliKey::Claude;
    let Some(mut manifest) = read_manifest(paths, cli_key).map_err(|error| error.to_string())?
    else {
        return Ok(false);
    };
    if !manifest.enabled {
        return Ok(false);
    }
    let Some(file_index) = manifest
        .files
        .iter()
        .position(|file| file.kind == CLAUDE_SETTINGS_KIND)
    else {
        return Ok(false);
    };
    let settings_path = PathBuf::from(&manifest.files[file_index].path);
    if !settings_path.exists() {
        // A missing runtime file is a drifted takeover; never recreate it here.
        return Ok(false);
    }
    let backup_json = if manifest.files[file_index].existed {
        backup_content(paths, cli_key, &manifest, CLAUDE_SETTINGS_KIND)?
            .map(|content| {
                serde_json::from_str::<Value>(&content)
                    .map_err(|error| format!("Failed to parse Claude gateway backup: {error}"))
            })
            .transpose()?
    } else {
        None
    };
    // The user's own explicit value in the original file is never touched.
    let user_owns_auto_mode_env = backup_json
        .as_ref()
        .is_some_and(|backup| backup.pointer(CLAUDE_AUTO_MODE_SERVER_POINTER).is_some());
    let mut env_changed = false;
    if !user_owns_auto_mode_env {
        let answered_natively = claude_manifest_answered_natively(db, &manifest).await;
        let force_local_auto_mode_classifier = settings.claude_auto_mode_force_local_classifier
            && !settings.claude_safeguards_enabled
            && !answered_natively;
        let desired_value =
            force_local_auto_mode_classifier.then(|| Value::String("0".to_string()));
        let mut value = read_json_file(&settings_path)?;
        let root = ensure_json_object(&mut value);
        let env = ensure_json_object(
            root.entry("env".to_string())
                .or_insert_with(|| Value::Object(Map::new())),
        );
        if env.get(CLAUDE_AUTO_MODE_SERVER_ENV_KEY) != desired_value.as_ref() {
            match desired_value {
                Some(next_value) => {
                    env.insert(CLAUDE_AUTO_MODE_SERVER_ENV_KEY.to_string(), next_value);
                }
                None => {
                    env.remove(CLAUDE_AUTO_MODE_SERVER_ENV_KEY);
                }
            }
            write_json_file(&settings_path, &value)?;
            env_changed = true;
        }
    }
    let mut manifest_changed = false;
    {
        let file = &mut manifest.files[file_index];
        if !file
            .managed_fields
            .iter()
            .any(|field| field == CLAUDE_AUTO_MODE_SERVER_MANAGED_FIELD)
        {
            file.managed_fields
                .push(CLAUDE_AUTO_MODE_SERVER_MANAGED_FIELD.to_string());
            manifest_changed = true;
        }
        if file.existed && !file.backup_rel_path.is_empty() {
            let backup_path = paths.backup_dir(cli_key).join(&file.backup_rel_path);
            if let Ok(bytes) = fs::read(&backup_path) {
                let size = bytes.len() as u64;
                let sha256 = sha256_hex(&bytes);
                if file.backup_size != Some(size)
                    || file.backup_sha256.as_deref() != Some(sha256.as_str())
                {
                    file.backup_size = Some(size);
                    file.backup_sha256 = Some(sha256);
                    manifest_changed = true;
                }
            }
        }
    }
    if manifest_changed {
        manifest.updated_at = chrono::Utc::now().to_rfc3339();
        write_manifest(paths, cli_key, &manifest)?;
    }
    Ok(env_changed)
}

/// Re-project the Codex WebSocket capability after the gateway setting changed.
///
/// The setting gates the gateway's own upgrade handling (issue #426), so the
/// taken-over `config.toml` must follow it: leaving `supports_websockets = true`
/// on disk while the runtime answers `426` makes Codex open a WebSocket it can
/// never use and retry HTTP on every session. Only Codex owns this capability;
/// other CLIs have no equivalent field, and a CLI that was never taken over is
/// left alone because the setting only describes the gateway transport.
///
/// This rewrites one managed field instead of re-engaging, so the takeover
/// manifest, backups, and every other managed field stay untouched. Codex reads
/// `config.toml` at startup, hence the caller's restart hint.
///
/// Returns whether a file was rewritten; the caller uses that to decide if the
/// change needs propagating to a WSL-direct install.
pub fn reproject_codex_websocket_capability(
    paths: &ProxyGatewayPaths,
    codex_websocket_enabled: bool,
) -> Result<bool, String> {
    let cli_key = GatewayCliKey::Codex;
    let Some(manifest) = read_manifest(paths, cli_key).map_err(|error| error.to_string())? else {
        return Ok(false);
    };
    if !manifest.enabled {
        return Ok(false);
    }
    // Aggregate mode keeps its own projection (`false` regardless of the gate);
    // this function only follows the setting for single/failover takeovers.
    if manifest.mode == GatewayProxyMode::Aggregate {
        return Ok(false);
    }
    let config_file = manifest
        .files
        .iter()
        .find(|file| file.kind == CODEX_CONFIG_KIND)
        .ok_or_else(|| "Gateway manifest has no Codex config.toml target".to_string())?;
    let config_path = PathBuf::from(&config_file.path);
    if !config_path.exists() {
        // A missing runtime file is a drifted takeover; recreating it here would
        // produce a provider table without `base_url` that looks taken over.
        return Ok(false);
    }

    let mut document = read_or_new_toml_document(&config_path)?;
    // Prefer the provider table this takeover actually wrote. Re-resolving the
    // active provider from the document would follow a post-takeover edit and
    // could stamp the capability onto a real upstream provider instead.
    let provider_id = managed_codex_provider_id(&config_file.managed_fields)
        .unwrap_or_else(|| resolve_codex_takeover_provider_id(&document));
    let provider_table = document["model_providers"]
        .as_table_mut()
        .and_then(|providers| providers.get_mut(provider_id.as_str()))
        .and_then(Item::as_table_mut)
        .ok_or_else(|| format!("Codex [model_providers.{provider_id}] must be a table"))?;
    provider_table["supports_websockets"] = value(codex_websocket_enabled);
    write_toml_file(&config_path, &document)?;
    Ok(true)
}

/// Provider table key recorded in a takeover's managed fields.
///
/// Manifests written before the WebSocket feature carry the other managed keys
/// but not `supports_websockets`; those fall back to the document's active id.
fn managed_codex_provider_id(managed_fields: &[String]) -> Option<String> {
    managed_fields.iter().find_map(|field| {
        field
            .strip_prefix("model_providers.")?
            .strip_suffix(".supports_websockets")
            .map(str::to_string)
    })
}

pub async fn stop_preflight(
    db: &SqliteDbState,
    paths: &ProxyGatewayPaths,
    gateway_status: &ProxyGatewayStatus,
) -> ProxyGatewayStopPreflight {
    let statuses = cli_takeover_statuses(db, paths, gateway_status).await;
    let blocking_cli_takeovers: Vec<GatewayCliTakeoverStatus> =
        statuses.into_iter().filter(blocks_gateway_stop).collect();
    let blocking_agent_clis = agent::blocking_agent_takeovers(paths);
    let allowed = blocking_cli_takeovers.is_empty() && blocking_agent_clis.is_empty();

    ProxyGatewayStopPreflight {
        allowed,
        message: if allowed {
            None
        } else {
            Some(
                "Restore gateway-taken-over CLIs and agent plugins to direct mode before stopping the gateway"
                    .to_string(),
            )
        },
        blocking_cli_takeovers,
        blocking_agent_clis,
    }
}

fn blocks_gateway_stop(status: &GatewayCliTakeoverStatus) -> bool {
    if status.can_restore_direct {
        return true;
    }
    matches!(
        status.state,
        GatewayCliTakeoverState::TakeoverApplied
            | GatewayCliTakeoverState::GatewayStopped
            | GatewayCliTakeoverState::OutdatedOrigin
            | GatewayCliTakeoverState::Drifted
            | GatewayCliTakeoverState::RestoreUnavailable
    )
}

pub fn provider_switch_locked_by_manifest(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
) -> bool {
    match read_manifest(paths, cli_key) {
        Ok(Some(manifest)) => manifest.enabled,
        Ok(None) => false,
        Err(error) => error.needs_reengage(),
    }
}

/// A new data root cannot recover runtime files using manifests left in the old root.
pub(crate) fn ensure_data_dir_can_change(paths: &ProxyGatewayPaths) -> Result<(), String> {
    for cli_key in GatewayCliKey::supported_mvp() {
        let manifest = read_manifest(paths, cli_key).map_err(|error| error.to_string())?;
        if manifest.is_some_and(|manifest| manifest.enabled) {
            return Err(format!(
                "请先将 {} 恢复为直连，再备份并更改应用数据目录；网关接管记录不会自动迁移",
                cli_key.as_str(),
            ));
        }
    }
    Ok(())
}

pub fn wsl_synced_gateway_target_for_mapping(
    mapping_id: &str,
) -> Option<(GatewayCliKey, &'static str)> {
    match mapping_id {
        "claude-settings" => Some((GatewayCliKey::Claude, CLAUDE_SETTINGS_KIND)),
        "codex-config" => Some((GatewayCliKey::Codex, CODEX_CONFIG_KIND)),
        "grok-config" => Some((GatewayCliKey::Grok, GROK_CONFIG_KIND)),
        "kimi-config" => Some((GatewayCliKey::Kimi, KIMI_CONFIG_KIND)),
        "geminicli-env" => Some((GatewayCliKey::Gemini, GEMINI_ENV_KIND)),
        "antigravity-env" => Some((GatewayCliKey::Antigravity, ANTIGRAVITY_ENV_KIND)),
        _ => None,
    }
}

pub fn rewrite_wsl_synced_gateway_target_content(
    paths: &ProxyGatewayPaths,
    settings: &ProxyGatewaySettings,
    cli_key: GatewayCliKey,
    target_kind: &str,
    content: &str,
) -> Result<Option<String>, String> {
    let trimmed_wsl_host = settings.wsl_host.trim();
    if trimmed_wsl_host.is_empty() {
        return Ok(None);
    }

    let Some(manifest) = read_manifest(paths, cli_key)
        .map_err(|error| error.to_string())?
        .filter(|manifest| manifest.enabled)
    else {
        return Ok(None);
    };

    let Some(managed_file) = manifest.files.iter().find(|file| file.kind == target_kind) else {
        return Ok(None);
    };

    let wsl_origin = resolve_effective_base_origin(&manifest.base_origin, true, trimmed_wsl_host);
    if wsl_origin == manifest.base_origin {
        return Ok(None);
    }

    let windows_gateway_endpoint = cli_gateway_endpoint(cli_key, &manifest.base_origin);
    let wsl_gateway_endpoint = cli_gateway_endpoint(cli_key, &wsl_origin);

    match (cli_key, target_kind) {
        (GatewayCliKey::Claude, CLAUDE_SETTINGS_KIND)
            if managed_file
                .managed_fields
                .iter()
                .any(|field| field == "env.ANTHROPIC_BASE_URL") =>
        {
            rewrite_claude_wsl_gateway_content(
                content,
                &windows_gateway_endpoint,
                &wsl_gateway_endpoint,
            )
        }
        (GatewayCliKey::Codex, CODEX_CONFIG_KIND)
            if is_codex_gateway_managed_fields(&managed_file.managed_fields) =>
        {
            rewrite_codex_wsl_gateway_content(
                content,
                &windows_gateway_endpoint,
                &wsl_gateway_endpoint,
            )
        }
        (GatewayCliKey::Grok, GROK_CONFIG_KIND)
            if managed_file
                .managed_fields
                .iter()
                .any(|field| field == "model.ai-toolbox-gateway") =>
        {
            rewrite_grok_wsl_gateway_content(
                content,
                &windows_gateway_endpoint,
                &wsl_gateway_endpoint,
            )
        }
        (GatewayCliKey::Kimi, KIMI_CONFIG_KIND)
            if is_kimi_gateway_managed_fields(&managed_file.managed_fields) =>
        {
            rewrite_kimi_wsl_gateway_content(
                content,
                &windows_gateway_endpoint,
                &wsl_gateway_endpoint,
            )
        }
        (GatewayCliKey::Gemini, GEMINI_ENV_KIND)
        | (GatewayCliKey::Antigravity, ANTIGRAVITY_ENV_KIND)
            if managed_file
                .managed_fields
                .iter()
                .any(|field| field == "GOOGLE_GEMINI_BASE_URL") =>
        {
            rewrite_gemini_wsl_gateway_content(
                content,
                &windows_gateway_endpoint,
                &wsl_gateway_endpoint,
            )
        }
        _ => Ok(None),
    }
}

async fn has_proxyable_provider(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
) -> Result<bool, String> {
    Ok(!load_candidate_providers(db, cli_key).await?.is_empty())
}

async fn load_proxyable_provider(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    provider_id: &str,
) -> Result<UpstreamProvider, String> {
    load_candidate_providers(db, cli_key)
        .await?
        .into_iter()
        .find(|provider| provider.id == provider_id)
        .ok_or_else(|| {
            format!(
                "Selected provider is not available for Gateway proxy. {NO_PROXYABLE_PROVIDER_MESSAGE}"
            )
        })
}

pub async fn ensure_proxyable_provider(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    provider_id: &str,
) -> Result<(), String> {
    load_proxyable_provider(db, cli_key, provider_id)
        .await
        .map(|_| ())
}

/// Whether the gateway can actually take this CLI over.
///
/// This is the gate every engage/reapply entry point checks. It is deliberately
/// narrower than [`GatewayCliKey::supported_mvp`], which additionally lists
/// CLIs whose config the gateway knows about but cannot yet rewrite.
pub fn is_supported_cli(cli_key: GatewayCliKey) -> bool {
    matches!(
        cli_key,
        GatewayCliKey::Claude
            | GatewayCliKey::ClaudeDesktop
            | GatewayCliKey::Codex
            | GatewayCliKey::Grok
            | GatewayCliKey::Kimi
            | GatewayCliKey::Gemini
            | GatewayCliKey::Workbuddy
            | GatewayCliKey::Codebuddy
    )
}

/// Whether any enabled CLI or plugin-agent takeover manifest exists.
///
/// A takeover rewrites a client's config to point at this gateway, so the
/// gateway must come back with the app even when the standalone
/// `enabled_on_startup` option is off. Unreadable manifests are ignored here:
/// they are reported by the per-CLI status, and refusing to start would leave
/// every healthy takeover pointing at a dead port.
pub fn has_active_takeover(paths: &ProxyGatewayPaths) -> bool {
    GatewayCliKey::supported_mvp()
        .into_iter()
        .filter(|cli_key| is_supported_cli(*cli_key))
        .any(|cli_key| {
            matches!(
                read_manifest(paths, cli_key),
                Ok(Some(manifest)) if manifest.enabled
            )
        })
        || agent::has_active_takeover(paths)
}

async fn resolve_targets(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
) -> Result<CliProxyTargets, String> {
    // Claude Desktop is a config-file-path module (not a CLI root dir): it owns
    // four on-disk files (normal + 3p config, profile, meta). There is no WSL
    // Direct variant, so is_wsl_direct stays false.
    if cli_key == GatewayCliKey::ClaudeDesktop {
        let desktop = claude_desktop_config_writer::current_platform_paths()
            .map_err(|error| format!("Claude Desktop: {error}"))?;
        let files = vec![
            CliProxyTarget {
                kind: DESKTOP_NORMAL_CONFIG_KIND,
                path: desktop.normal_config_path,
                managed_fields: static_managed_fields(&DESKTOP_NORMAL_MANAGED_FIELDS),
            },
            CliProxyTarget {
                kind: DESKTOP_THREEP_CONFIG_KIND,
                path: desktop.threep_config_path,
                managed_fields: static_managed_fields(&DESKTOP_THREEP_MANAGED_FIELDS),
            },
            CliProxyTarget {
                kind: DESKTOP_PROFILE_KIND,
                path: desktop.profile_path,
                managed_fields: static_managed_fields(&DESKTOP_PROFILE_MANAGED_FIELDS),
            },
            CliProxyTarget {
                kind: DESKTOP_META_KIND,
                path: desktop.meta_path,
                managed_fields: static_managed_fields(&DESKTOP_META_MANAGED_FIELDS),
            },
        ];
        return Ok(CliProxyTargets {
            runtime_root: desktop.config_library_path,
            is_wsl_direct: false,
            files,
        });
    }

    let location = match cli_key {
        GatewayCliKey::Claude => runtime_location::get_claude_runtime_location_async(db).await?,
        GatewayCliKey::Codex => runtime_location::get_codex_runtime_location_async(db).await?,
        GatewayCliKey::Grok => runtime_location::get_grok_runtime_location_async(db).await?,
        GatewayCliKey::Kimi => runtime_location::get_kimi_runtime_location_async(db).await?,
        GatewayCliKey::Gemini => {
            runtime_location::get_gemini_cli_runtime_location_async(db).await?
        }
        GatewayCliKey::Antigravity => {
            runtime_location::get_antigravity_runtime_location_async(db).await?
        }
        GatewayCliKey::Workbuddy => {
            runtime_location::get_workbuddy_runtime_location_async(db).await?
        }
        GatewayCliKey::Codebuddy => {
            runtime_location::get_codebuddy_runtime_location_async(db).await?
        }
        GatewayCliKey::OpenCode => {
            return Err(
                "OpenCode adapter is intentionally out of scope for the gateway MVP".to_string(),
            )
        }
        GatewayCliKey::ClaudeDesktop => {
            unreachable!("ClaudeDesktop is handled by the early return in resolve_targets")
        }
    };
    let is_wsl_direct = location.mode == RuntimeLocationMode::WslDirect;
    let runtime_root = location.host_path;

    let files = match cli_key {
        GatewayCliKey::Claude => vec![CliProxyTarget {
            kind: CLAUDE_SETTINGS_KIND,
            path: runtime_root.join("settings.json"),
            managed_fields: static_managed_fields(&CLAUDE_MANAGED_FIELDS),
        }],
        GatewayCliKey::Codex => vec![
            CliProxyTarget {
                kind: CODEX_CONFIG_KIND,
                path: runtime_root.join("config.toml"),
                // Placeholder until patch refreshes to the live active provider id.
                managed_fields: codex_config_managed_fields_for_provider(DEFAULT_CODEX_PROVIDER_ID),
            },
            CliProxyTarget {
                kind: CODEX_AUTH_KIND,
                path: runtime_root.join("auth.json"),
                managed_fields: static_managed_fields(&CODEX_AUTH_MANAGED_FIELDS),
            },
        ],
        GatewayCliKey::Grok => vec![CliProxyTarget {
            kind: GROK_CONFIG_KIND,
            path: runtime_root.join("config.toml"),
            managed_fields: static_managed_fields(&GROK_CONFIG_MANAGED_FIELDS),
        }],
        GatewayCliKey::Kimi => vec![CliProxyTarget {
            kind: KIMI_CONFIG_KIND,
            path: runtime_root.join("config.toml"),
            managed_fields: kimi_config_managed_fields_for_provider(DEFAULT_KIMI_PROVIDER_KEY),
        }],
        GatewayCliKey::Gemini => vec![
            CliProxyTarget {
                kind: GEMINI_ENV_KIND,
                path: runtime_root.join(".env"),
                managed_fields: static_managed_fields(&GEMINI_MANAGED_ENV_KEYS),
            },
            CliProxyTarget {
                kind: GEMINI_SETTINGS_KIND,
                path: runtime_root.join("settings.json"),
                managed_fields: static_managed_fields(&GEMINI_SETTINGS_MANAGED_FIELDS),
            },
        ],
        GatewayCliKey::Antigravity => vec![
            CliProxyTarget {
                kind: ANTIGRAVITY_ENV_KIND,
                path: runtime_root.join(".env"),
                managed_fields: static_managed_fields(&ANTIGRAVITY_MANAGED_ENV_KEYS),
            },
            CliProxyTarget {
                kind: ANTIGRAVITY_SETTINGS_KIND,
                path: runtime_root.join("settings.json"),
                managed_fields: static_managed_fields(&ANTIGRAVITY_SETTINGS_MANAGED_FIELDS),
            },
        ],
        GatewayCliKey::Workbuddy => vec![CliProxyTarget {
            kind: WORKBUDDY_MODELS_KIND,
            path: runtime_root.join(crate::coding::workbuddy_family::models_json::MODELS_FILE_NAME),
            managed_fields: Vec::new(),
        }],
        GatewayCliKey::Codebuddy => vec![CliProxyTarget {
            kind: CODEBUDDY_MODELS_KIND,
            path: runtime_root.join(crate::coding::workbuddy_family::models_json::MODELS_FILE_NAME),
            managed_fields: Vec::new(),
        }],
        GatewayCliKey::OpenCode => Vec::new(),
        GatewayCliKey::ClaudeDesktop => {
            unreachable!("ClaudeDesktop is handled by the early return in resolve_targets")
        }
    };

    Ok(CliProxyTargets {
        runtime_root,
        is_wsl_direct,
        files,
    })
}

fn resolve_effective_base_origin(base_origin: &str, is_wsl_direct: bool, wsl_host: &str) -> String {
    let trimmed_wsl_host = wsl_host.trim();
    if !is_wsl_direct || trimmed_wsl_host.is_empty() {
        return base_origin.to_string();
    }
    replace_origin_host(base_origin, trimmed_wsl_host)
}

fn replace_origin_host(base_origin: &str, new_host: &str) -> String {
    let Some(scheme_separator) = base_origin.find("://") else {
        return base_origin.to_string();
    };
    let host_start = scheme_separator + 3;
    let Some(port_separator) = base_origin[host_start..].rfind(':') else {
        return base_origin.to_string();
    };
    let port_separator = host_start + port_separator;
    let port = &base_origin[port_separator..];
    if port.len() <= 1 {
        return base_origin.to_string();
    }
    format!("{}{}{}", &base_origin[..host_start], new_host, port)
}

fn build_status(
    cli_key: GatewayCliKey,
    state: GatewayCliTakeoverState,
    dot: GatewayCliStatusDot,
    can_takeover: bool,
    can_restore_direct: bool,
    gateway_origin: Option<String>,
    runtime_root: Option<String>,
    managed_targets: Vec<GatewayManagedTarget>,
    message: Option<String>,
) -> GatewayCliTakeoverStatus {
    build_status_with_proxy_details(
        cli_key,
        state,
        dot,
        can_takeover,
        can_restore_direct,
        gateway_origin,
        runtime_root,
        managed_targets,
        GatewayStatusProxyDetails::default(),
        message,
    )
}

fn build_status_with_proxy_details(
    cli_key: GatewayCliKey,
    state: GatewayCliTakeoverState,
    dot: GatewayCliStatusDot,
    can_takeover: bool,
    can_restore_direct: bool,
    gateway_origin: Option<String>,
    runtime_root: Option<String>,
    managed_targets: Vec<GatewayManagedTarget>,
    proxy_details: GatewayStatusProxyDetails,
    message: Option<String>,
) -> GatewayCliTakeoverStatus {
    GatewayCliTakeoverStatus {
        cli_key,
        state,
        dot,
        can_takeover,
        can_restore_direct,
        gateway_origin,
        runtime_root,
        managed_targets,
        mode: proxy_details.mode,
        primary_provider_id: proxy_details.primary_provider_id,
        aggregate: proxy_details.aggregate,
        provider_priorities: proxy_details.provider_priorities,
        message,
    }
}

async fn proxy_details_for_manifest(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    manifest: &CliProxyManifest,
) -> GatewayStatusProxyDetails {
    let mut details = GatewayStatusProxyDetails::from_manifest(manifest);
    let aggregate = manifest.aggregate.clone().unwrap_or_default();
    let selection = GatewayProviderSelection {
        mode: manifest.mode,
        primary_provider_id: manifest.primary_provider_id.clone(),
        aggregate_provider_ids: aggregate.provider_ids,
        aggregate_separator: aggregate.separator,
        aggregate_aliases: aggregate.aliases,
        aggregate_naming: aggregate.naming,
        aggregate_subagent_exposed_models: aggregate.subagent_exposed_models,
        aggregate_slug_table: aggregate.slug_table,
        cross_site_failover: aggregate.cross_site_failover,
    };
    match load_candidate_providers_with_settings_and_selection(db, cli_key, None, Some(&selection), None)
        .await
    {
        Ok(providers) => {
            details.provider_priorities =
                priority_entries_for_manifest_providers(&providers, manifest);
        }
        Err(error) => {
            log::warn!("Failed to resolve gateway provider priorities: {error}");
        }
    }
    details
}

fn priority_entries_for_manifest_providers(
    providers: &[UpstreamProvider],
    manifest: &CliProxyManifest,
) -> Vec<ProviderPriorityEntry> {
    if providers.first().map(|provider| provider.id.as_str())
        == Some(manifest.primary_provider_id.as_str())
    {
        return provider_priority_entries(providers);
    }

    let first_index = match manifest.mode {
        GatewayProxyMode::Single => 0,
        GatewayProxyMode::Failover => 1,
        // Aggregate mode has no single primary: every selected site is
        // addressed by its model prefix, so the list is a plain ordered set.
        GatewayProxyMode::Aggregate => 0,
    };
    providers
        .iter()
        .enumerate()
        .map(|(index, provider)| ProviderPriorityEntry {
            provider_id: provider.id.clone(),
            label: format!("P{}", index + first_index),
        })
        .collect()
}

fn managed_targets_from_current(targets: &CliProxyTargets) -> Vec<GatewayManagedTarget> {
    targets
        .files
        .iter()
        .map(|target| GatewayManagedTarget {
            kind: target.kind.to_string(),
            path: path_to_string(&target.path),
            existed: target.path.exists(),
        })
        .collect()
}

fn managed_targets_from_manifest(
    manifest: &CliProxyManifest,
    targets: &CliProxyTargets,
) -> Vec<GatewayManagedTarget> {
    if !manifest.files.is_empty() {
        return manifest
            .files
            .iter()
            .map(|file| GatewayManagedTarget {
                kind: file.kind.clone(),
                path: file.path.clone(),
                existed: file.existed,
            })
            .collect();
    }
    managed_targets_from_current(targets)
}

fn read_manifest(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
) -> Result<Option<CliProxyManifest>, ManifestReadError> {
    let manifest_path = paths.manifest_path(cli_key);
    if !manifest_path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&manifest_path).map_err(|error| {
        ManifestReadError::Io(format!(
            "Failed to read gateway manifest {}: {}",
            manifest_path.display(),
            error
        ))
    })?;
    let manifest = serde_json::from_str::<CliProxyManifest>(&content).map_err(|error| {
        let error_text = error.to_string();
        let message = if error_text.contains("missing field `mode`")
            || error_text.contains("missing field `primary_provider_id`")
        {
            format!(
                "Gateway proxy manifest {} was created by an older AI Toolbox version. Click Gateway proxy on the applied provider again to re-engage this CLI.",
                manifest_path.display()
            )
        } else {
            format!(
                "Failed to parse gateway manifest {}: {}",
                manifest_path.display(),
                error
            )
        };
        if error_text.contains("missing field `mode`")
            || error_text.contains("missing field `primary_provider_id`")
        {
            ManifestReadError::ManifestNeedsReengage(message)
        } else {
            ManifestReadError::Parse(message)
        }
    })?;
    Ok(Some(manifest))
}

/// Read the manifest for read-only inspection (the subagent-catalog drawer).
///
/// Unlike `read_manifest_for_reengage` this never repairs or writes anything:
/// browsing the catalog is a pure read, so a legacy manifest must surface as an
/// error instead of being silently rewritten.
pub(crate) fn read_manifest_for_catalog(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
) -> Result<Option<CliProxyManifest>, String> {
    read_manifest(paths, cli_key).map_err(|error| error.to_string())
}

fn read_manifest_for_reengage(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    mode: GatewayProxyMode,
    primary_provider_id: &str,
) -> Result<Option<CliProxyManifest>, String> {
    match read_manifest(paths, cli_key) {
        Ok(manifest) => Ok(manifest),
        Err(error) if error.needs_reengage() => {
            read_legacy_manifest_for_reengage(paths, cli_key, mode, primary_provider_id)
        }
        Err(error) => Err(error.to_string()),
    }
}

fn read_legacy_manifest_for_reengage(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    mode: GatewayProxyMode,
    primary_provider_id: &str,
) -> Result<Option<CliProxyManifest>, String> {
    let manifest_path = paths.manifest_path(cli_key);
    if !manifest_path.exists() {
        return Ok(None);
    }
    let mut value = read_json_file(&manifest_path)?;
    let root = ensure_json_object(&mut value);
    root.insert("mode".to_string(), Value::String(mode.as_str().to_string()));
    root.insert(
        "primary_provider_id".to_string(),
        Value::String(primary_provider_id.to_string()),
    );
    serde_json::from_value::<CliProxyManifest>(value)
        .map(Some)
        .map_err(|error| {
            format!(
                "Failed to parse legacy gateway manifest {}: {}",
                manifest_path.display(),
                error
            )
        })
}

fn write_manifest(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    manifest: &CliProxyManifest,
) -> Result<(), String> {
    let manifest_path = paths.manifest_path(cli_key);
    if let Some(parent) = manifest_path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "Failed to create gateway manifest directory {}: {}",
                parent.display(),
                error
            )
        })?;
    }
    let content = serde_json::to_string_pretty(manifest)
        .map_err(|error| format!("Failed to serialize gateway manifest: {error}"))?;
    fs::write(&manifest_path, format!("{content}\n")).map_err(|error| {
        format!(
            "Failed to write gateway manifest {}: {}",
            manifest_path.display(),
            error
        )
    })?;
    crate::coding::proxy_gateway::runtime::clear_gateway_provider_selection_cache();
    Ok(())
}

/// Refuse to flip an enabled aggregate takeover straight to single mode.
///
/// Aggregate rewrites the shared Codex catalog state, and only the
/// restore/disengage paths know how to replay the pre-aggregate snapshot.
/// Rewriting the manifest mode from `engage_single_cli` would strand the
/// aggregate slugs and drop the user's original `model_catalog_json` pointer.
/// Provider switches already restore direct first; this guards direct command
/// or tray misuse.
fn ensure_aggregate_takeover_can_engage_single(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
) -> Result<(), String> {
    let Some(manifest) = read_manifest(paths, cli_key).ok().flatten() else {
        return Ok(());
    };
    if manifest.enabled && manifest.mode == GatewayProxyMode::Aggregate {
        return Err("Restore direct mode before leaving aggregate mode".to_string());
    }
    Ok(())
}

fn prepare_manifest(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    base_origin: &str,
    targets: &CliProxyTargets,
    mode: GatewayProxyMode,
    primary_provider_id: &str,
) -> Result<CliProxyManifest, String> {
    let timestamp = chrono::Utc::now().to_rfc3339();
    let previous_manifest = read_manifest_for_reengage(paths, cli_key, mode, primary_provider_id)?;
    if let Some(previous_manifest) = previous_manifest
        .as_ref()
        .filter(|manifest| manifest.enabled)
    {
        if previous_manifest.primary_provider_id != primary_provider_id {
            return Err(
                "Restore direct mode before switching the primary Gateway proxy provider"
                    .to_string(),
            );
        }
    }
    let mut manifest = previous_manifest
        .filter(|manifest| manifest.enabled)
        .unwrap_or_else(|| {
            CliProxyManifest::new(
                cli_key,
                base_origin.to_string(),
                timestamp.clone(),
                mode,
                primary_provider_id.to_string(),
            )
        });
    manifest.enabled = true;
    manifest.mode = mode;
    manifest.primary_provider_id = primary_provider_id.to_string();
    manifest.base_origin = base_origin.to_string();
    manifest.updated_at = timestamp;

    let backup_dir = paths.backup_dir(cli_key);
    let mut files = Vec::new();
    for target in &targets.files {
        let target_path = path_to_string(&target.path);
        let existing_file = manifest
            .files
            .iter()
            .find(|file| file.kind == target.kind && file.path == target_path)
            .cloned();
        let file = match existing_file {
            Some(mut file) => {
                file.managed_fields = target.managed_fields.clone();
                file
            }
            None => backup_target_file(target, &backup_dir)?,
        };
        files.push(file);
    }
    manifest.files = files;
    Ok(manifest)
}

fn clear_gateway_backups(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    manifest: &CliProxyManifest,
) {
    let backup_dir = paths.backup_dir(cli_key);
    for file in &manifest.files {
        if validate_backup_rel_path(&file.backup_rel_path).is_err() {
            continue;
        }
        let backup_path = backup_dir.join(&file.backup_rel_path);
        if backup_path.exists() {
            if let Err(error) = fs::remove_file(&backup_path) {
                log::warn!(
                    "Failed to remove gateway backup {} after restore: {}",
                    backup_path.display(),
                    error
                );
            }
        }
    }
}

fn backup_target_file(
    target: &CliProxyTarget,
    backup_dir: &Path,
) -> Result<CliProxyManifestFile, String> {
    let backup_rel_path = format!("{}.bak", target.kind);
    validate_backup_rel_path(&backup_rel_path)?;
    let backup_path = backup_dir.join(&backup_rel_path);
    let existed = target.path.exists();
    let mut backup_sha256 = None;
    let mut backup_size = None;

    // Never re-backup over an existing original snapshot. A failed first engage can leave a
    // patched runtime file without an enabled manifest; retry must keep the first .bak.
    if backup_path.exists() {
        if let Ok(content) = fs::read(&backup_path) {
            backup_size = Some(content.len() as u64);
            backup_sha256 = Some(sha256_hex(&content));
        }
        return Ok(CliProxyManifestFile {
            kind: target.kind.to_string(),
            path: path_to_string(&target.path),
            // Backup presence means the original file existed when first engaged.
            existed: true,
            backup_rel_path,
            backup_sha256,
            backup_size,
            managed_fields: target.managed_fields.clone(),
        });
    }

    if existed {
        if let Some(parent) = backup_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "Failed to create gateway backup directory {}: {}",
                    parent.display(),
                    error
                )
            })?;
        }
        let content = fs::read(&target.path).map_err(|error| {
            format!(
                "Failed to read CLI config before gateway takeover {}: {}",
                target.path.display(),
                error
            )
        })?;
        fs::write(&backup_path, &content).map_err(|error| {
            format!(
                "Failed to write gateway backup {}: {}",
                backup_path.display(),
                error
            )
        })?;
        backup_size = Some(content.len() as u64);
        backup_sha256 = Some(sha256_hex(&content));
    }

    Ok(CliProxyManifestFile {
        kind: target.kind.to_string(),
        path: path_to_string(&target.path),
        existed,
        backup_rel_path,
        backup_sha256,
        backup_size,
        managed_fields: target.managed_fields.clone(),
    })
}

fn manifest_restore_available(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    manifest: &CliProxyManifest,
) -> bool {
    manifest.files.iter().all(|file| {
        validate_backup_rel_path(&file.backup_rel_path).is_ok()
            && (!file.existed
                || paths
                    .backup_dir(cli_key)
                    .join(&file.backup_rel_path)
                    .exists())
    })
}

fn backup_content(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    manifest: &CliProxyManifest,
    kind: &str,
) -> Result<Option<String>, String> {
    let Some(file) = manifest.files.iter().find(|file| file.kind == kind) else {
        return Ok(None);
    };
    if !file.existed {
        return Ok(None);
    }
    validate_backup_rel_path(&file.backup_rel_path)?;
    let backup_path = paths.backup_dir(cli_key).join(&file.backup_rel_path);
    fs::read_to_string(&backup_path).map(Some).map_err(|error| {
        format!(
            "Failed to read gateway backup {}: {}",
            backup_path.display(),
            error
        )
    })
}

fn codex_auth_preservation_enabled_for_cli(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
) -> Result<bool, String> {
    if cli_key != GatewayCliKey::Codex {
        return Ok(false);
    }
    Ok(crate::settings::store::load_settings_from_sqlite_state(db)?
        .codex_preserve_official_auth_on_switch)
}

fn codex_auth_backup_content_for_cli(
    paths: &ProxyGatewayPaths,
    cli_key: GatewayCliKey,
    manifest: &CliProxyManifest,
) -> Result<Option<String>, String> {
    if cli_key != GatewayCliKey::Codex {
        return Ok(None);
    }
    backup_content(paths, cli_key, manifest, CODEX_AUTH_KIND)
}

fn sync_manifest_managed_fields(manifest: &mut CliProxyManifest, targets: &CliProxyTargets) {
    for target in &targets.files {
        if let Some(file) = manifest
            .files
            .iter_mut()
            .find(|file| file.kind == target.kind)
        {
            file.managed_fields = target.managed_fields.clone();
        }
    }
}

/// Whether a candidate always answers Auto mode `safeguard_results` itself:
/// a direct, non-plugin Anthropic Messages channel whose host is exactly
/// `api.anthropic.com` (case-insensitive).
fn provider_answered_natively_by_anthropic(provider: &UpstreamProvider) -> bool {
    provider.target_protocol == AiProtocol::AnthropicMessages
        && provider.plugin_provider.is_none()
        && reqwest::Url::parse(provider.base_url.trim())
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .is_some_and(|host| host.eq_ignore_ascii_case("api.anthropic.com"))
}

/// Whether every Claude candidate reachable in the taken-over mode is a
/// native official Anthropic endpoint. Empty or unreadable candidate sets
/// fail closed (`false`) so the local classifier stays forced.
async fn claude_takeover_answered_natively(
    db: &SqliteDbState,
    mode: GatewayProxyMode,
    primary_provider: &UpstreamProvider,
) -> bool {
    match mode {
        GatewayProxyMode::Single => provider_answered_natively_by_anthropic(primary_provider),
        GatewayProxyMode::Failover => {
            if !provider_answered_natively_by_anthropic(primary_provider) {
                return false;
            }
            match load_candidate_providers(db, GatewayCliKey::Claude).await {
                Ok(candidates) if !candidates.is_empty() => candidates
                    .iter()
                    .all(provider_answered_natively_by_anthropic),
                _ => false,
            }
        }
        GatewayProxyMode::Aggregate => false,
    }
}

async fn claude_manifest_answered_natively(
    db: &SqliteDbState,
    manifest: &CliProxyManifest,
) -> bool {
    match manifest.mode {
        GatewayProxyMode::Single => {
            match load_proxyable_provider(db, GatewayCliKey::Claude, &manifest.primary_provider_id)
                .await
            {
                Ok(provider) => provider_answered_natively_by_anthropic(&provider),
                Err(_) => false,
            }
        }
        GatewayProxyMode::Failover => {
            match load_candidate_providers(db, GatewayCliKey::Claude).await {
                Ok(candidates) if !candidates.is_empty() => candidates
                    .iter()
                    .all(provider_answered_natively_by_anthropic),
                _ => false,
            }
        }
        GatewayProxyMode::Aggregate => false,
    }
}

async fn apply_gateway_config(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
    targets: &mut CliProxyTargets,
    base_origin: &str,
    primary_provider: Option<&UpstreamProvider>,
    mode: GatewayProxyMode,
    claude_backup_content: Option<&str>,
    codex_auth_backup_content: Option<&str>,
    preserve_codex_official_auth: bool,
    codex_agent_defaults: &crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults,
) -> Result<(), String> {
    match cli_key {
        GatewayCliKey::Claude => {
            let Some(primary_provider) = primary_provider else {
                return Err("Claude Gateway proxy requires a primary provider".to_string());
            };
            let gateway_settings = settings::load_settings_from_sqlite_state(db)?;
            let candidates_answered_natively =
                claude_takeover_answered_natively(db, mode, primary_provider).await;
            let force_local_auto_mode_classifier = gateway_settings
                .claude_auto_mode_force_local_classifier
                && !gateway_settings.claude_safeguards_enabled
                && !candidates_answered_natively;
            patch_claude_settings(
                required_target_path(targets, CLAUDE_SETTINGS_KIND)?,
                &cli_gateway_endpoint(cli_key, base_origin),
                primary_provider,
                mode == GatewayProxyMode::Failover,
                claude_backup_content,
                force_local_auto_mode_classifier,
            )
        }
        GatewayCliKey::ClaudeDesktop => {
            let Some(primary_provider) = primary_provider else {
                return Err("Claude Desktop Gateway proxy requires a primary provider".to_string());
            };
            log::debug!("[desktop-gateway] apply_gateway_config entry");
            let model_specs = desktop_gateway_model_specs(db, &primary_provider.id)?;
            log::debug!(
                "[desktop-gateway] model_specs count = {}",
                model_specs.len()
            );
            let result = apply_desktop_gateway_config(
                targets,
                &cli_gateway_endpoint(cli_key, base_origin),
                model_specs,
            );
            log::debug!(
                "[desktop-gateway] apply_desktop_gateway_config result = {:?}",
                result.is_ok()
            );
            result
        }
        GatewayCliKey::Codex => {
            let config_path = required_target_path(targets, CODEX_CONFIG_KIND)?;
            let codex_websocket_enabled =
                settings::load_settings_from_sqlite_state(db)?.codex_websocket_enabled;
            let model_discovery_enabled =
                codex_gateway_model_discovery_enabled(db, mode, primary_provider);
            let provider_id = patch_codex_config(
                config_path,
                &cli_gateway_endpoint(cli_key, base_origin),
                preserve_codex_official_auth,
                mode,
                codex_websocket_enabled,
                model_discovery_enabled,
            )?;
            // `[agents]` defaults only exist for aggregate mode; the empty value
            // every other mode passes makes this a no-op.
            if !codex_agent_defaults.is_empty() {
                patch_codex_agent_defaults(config_path, codex_agent_defaults)?;
            }
            if let Some(target) = targets
                .files
                .iter_mut()
                .find(|file| file.kind == CODEX_CONFIG_KIND)
            {
                target.managed_fields = codex_config_managed_fields_for_provider(&provider_id);
            }
            patch_codex_auth(
                required_target_path(targets, CODEX_AUTH_KIND)?,
                preserve_codex_official_auth,
                codex_auth_backup_content,
            )
        }
        GatewayCliKey::Grok => patch_grok_config(
            required_target_path(targets, GROK_CONFIG_KIND)?,
            &cli_gateway_endpoint(cli_key, base_origin),
        ),
        GatewayCliKey::Kimi => {
            let provider_key = patch_kimi_config(
                required_target_path(targets, KIMI_CONFIG_KIND)?,
                &cli_gateway_endpoint(cli_key, base_origin),
            )?;
            if let Some(target) = targets
                .files
                .iter_mut()
                .find(|file| file.kind == KIMI_CONFIG_KIND)
            {
                target.managed_fields = kimi_config_managed_fields_for_provider(&provider_key);
            }
            Ok(())
        }
        GatewayCliKey::Gemini => {
            patch_gemini_env(
                required_target_path(targets, GEMINI_ENV_KIND)?,
                &cli_gateway_endpoint(cli_key, base_origin),
            )?;
            patch_gemini_settings(required_target_path(targets, GEMINI_SETTINGS_KIND)?)
        }
        GatewayCliKey::Antigravity => {
            patch_gemini_env(
                required_target_path(targets, ANTIGRAVITY_ENV_KIND)?,
                &cli_gateway_endpoint(cli_key, base_origin),
            )?;
            patch_gemini_settings(required_target_path(targets, ANTIGRAVITY_SETTINGS_KIND)?)
        }
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            let kind = models_kind_for(cli_key);
            patch_workbuddy_family_models(
                required_target_path(targets, kind)?,
                &cli_gateway_endpoint(cli_key, base_origin),
            )
        }
        GatewayCliKey::OpenCode => {
            Err("OpenCode adapter is intentionally out of scope".to_string())
        }
    }
}

/// The `models.json` target kind for each family product.
/// Refreshes the family provider store from `models.json` right before a
/// takeover reads candidates. No-op for every other CLI.
async fn sync_family_store_before_engage(
    db: &SqliteDbState,
    cli_key: GatewayCliKey,
) -> Result<(), String> {
    let store = match cli_key {
        GatewayCliKey::Workbuddy => family_sync::FamilyStore::Workbuddy,
        GatewayCliKey::Codebuddy => family_sync::FamilyStore::Codebuddy,
        _ => return Ok(()),
    };
    let location = match cli_key {
        GatewayCliKey::Workbuddy => {
            runtime_location::get_workbuddy_runtime_location_async(db).await?
        }
        _ => runtime_location::get_codebuddy_runtime_location_async(db).await?,
    };
    let outcome = family_sync::sync_family_providers(db, store, &location.host_path)?;
    log::info!(
        "[proxy-gateway] {} provider sync before engage: +{} kept {} orphaned {}",
        store.label(),
        outcome.inserted,
        outcome.kept,
        outcome.orphaned
    );
    Ok(())
}

fn models_kind_for(cli_key: GatewayCliKey) -> &'static str {
    match cli_key {
        GatewayCliKey::Codebuddy => CODEBUDDY_MODELS_KIND,
        _ => WORKBUDDY_MODELS_KIND,
    }
}

fn restore_gateway_config(
    cli_key: GatewayCliKey,
    paths: &ProxyGatewayPaths,
    targets: &CliProxyTargets,
    manifest: &CliProxyManifest,
) -> Result<(), String> {
    match cli_key {
        GatewayCliKey::Claude => {
            let path = required_target_path(targets, CLAUDE_SETTINGS_KIND)?;
            if should_delete_gateway_created_file(manifest, CLAUDE_SETTINGS_KIND) {
                return delete_if_exists(path);
            }
            restore_claude_settings(
                path,
                backup_content(paths, cli_key, manifest, CLAUDE_SETTINGS_KIND)?.as_deref(),
            )
        }
        GatewayCliKey::ClaudeDesktop => {
            let desktop = claude_desktop_config_writer::current_platform_paths()
                .map_err(|error| format!("Claude Desktop: {error}"))?;
            claude_desktop_config_writer::restore_official(&desktop)
        }
        GatewayCliKey::Codex => {
            let config_path = required_target_path(targets, CODEX_CONFIG_KIND)?;
            if should_delete_gateway_created_file(manifest, CODEX_CONFIG_KIND) {
                delete_if_exists(config_path)?;
            } else {
                restore_codex_config(
                    config_path,
                    backup_content(paths, cli_key, manifest, CODEX_CONFIG_KIND)?.as_deref(),
                    manifest
                        .aggregate
                        .as_ref()
                        .map(|aggregate| &aggregate.subagent)
                        .unwrap_or(&DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS),
                )?;
            }
            let auth_path = required_target_path(targets, CODEX_AUTH_KIND)?;
            if should_delete_gateway_created_file(manifest, CODEX_AUTH_KIND) {
                delete_if_exists(auth_path)
            } else {
                restore_codex_auth(
                    auth_path,
                    backup_content(paths, cli_key, manifest, CODEX_AUTH_KIND)?.as_deref(),
                )
            }
        }
        GatewayCliKey::Grok => {
            let path = required_target_path(targets, GROK_CONFIG_KIND)?;
            if should_delete_gateway_created_file(manifest, GROK_CONFIG_KIND) {
                return delete_if_exists(path);
            }
            restore_grok_config(
                path,
                backup_content(paths, cli_key, manifest, GROK_CONFIG_KIND)?.as_deref(),
            )
        }
        GatewayCliKey::Kimi => {
            let path = required_target_path(targets, KIMI_CONFIG_KIND)?;
            if should_delete_gateway_created_file(manifest, KIMI_CONFIG_KIND) {
                return delete_if_exists(path);
            }
            restore_kimi_config(
                path,
                backup_content(paths, cli_key, manifest, KIMI_CONFIG_KIND)?.as_deref(),
                manifest
                    .files
                    .iter()
                    .find(|file| file.kind == KIMI_CONFIG_KIND)
                    .map(|file| file.managed_fields.as_slice())
                    .unwrap_or_default(),
            )
        }
        GatewayCliKey::Gemini => {
            let env_path = required_target_path(targets, GEMINI_ENV_KIND)?;
            if should_delete_gateway_created_file(manifest, GEMINI_ENV_KIND) {
                delete_if_exists(env_path)?;
            } else {
                restore_gemini_env(
                    env_path,
                    backup_content(paths, cli_key, manifest, GEMINI_ENV_KIND)?.as_deref(),
                )?;
            }
            let settings_path = required_target_path(targets, GEMINI_SETTINGS_KIND)?;
            if should_delete_gateway_created_file(manifest, GEMINI_SETTINGS_KIND) {
                delete_if_exists(settings_path)
            } else {
                restore_gemini_settings(
                    settings_path,
                    backup_content(paths, cli_key, manifest, GEMINI_SETTINGS_KIND)?.as_deref(),
                )
            }
        }
        GatewayCliKey::Antigravity => {
            let env_path = required_target_path(targets, ANTIGRAVITY_ENV_KIND)?;
            if should_delete_gateway_created_file(manifest, ANTIGRAVITY_ENV_KIND) {
                delete_if_exists(env_path)?;
            } else {
                restore_gemini_env(
                    env_path,
                    backup_content(paths, cli_key, manifest, ANTIGRAVITY_ENV_KIND)?.as_deref(),
                )?;
            }
            let settings_path = required_target_path(targets, ANTIGRAVITY_SETTINGS_KIND)?;
            if should_delete_gateway_created_file(manifest, ANTIGRAVITY_SETTINGS_KIND) {
                delete_if_exists(settings_path)
            } else {
                restore_gemini_settings(
                    settings_path,
                    backup_content(paths, cli_key, manifest, ANTIGRAVITY_SETTINGS_KIND)?.as_deref(),
                )
            }
        }
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            let kind = models_kind_for(cli_key);
            let path = required_target_path(targets, kind)?;
            if should_delete_gateway_created_file(manifest, kind) {
                return delete_if_exists(path);
            }
            restore_workbuddy_family_models(
                path,
                backup_content(paths, cli_key, manifest, kind)?.as_deref(),
            )
        }
        GatewayCliKey::OpenCode => {
            Err("OpenCode adapter is intentionally out of scope".to_string())
        }
    }
}

fn should_delete_gateway_created_file(manifest: &CliProxyManifest, kind: &str) -> bool {
    manifest
        .files
        .iter()
        .find(|file| file.kind == kind)
        .is_some_and(|file| !file.existed)
}

fn delete_if_exists(path: &Path) -> Result<(), String> {
    if path.exists() {
        fs::remove_file(path).map_err(|error| {
            format!(
                "Failed to delete gateway-created config {}: {}",
                path.display(),
                error
            )
        })?;
    }
    Ok(())
}

fn required_target_path<'a>(targets: &'a CliProxyTargets, kind: &str) -> Result<&'a Path, String> {
    targets
        .files
        .iter()
        .find(|target| target.kind == kind)
        .map(|target| target.path.as_path())
        .ok_or_else(|| format!("Missing gateway CLI target: {kind}"))
}

fn current_cli_gateway_endpoint(
    cli_key: GatewayCliKey,
    targets: &CliProxyTargets,
) -> Result<Option<String>, String> {
    match cli_key {
        GatewayCliKey::Claude => {
            current_claude_gateway_endpoint(required_target_path(targets, CLAUDE_SETTINGS_KIND)?)
        }
        GatewayCliKey::ClaudeDesktop => current_claude_desktop_gateway_endpoint(
            required_target_path(targets, DESKTOP_PROFILE_KIND)?,
        ),
        GatewayCliKey::Codex => {
            current_codex_gateway_endpoint(required_target_path(targets, CODEX_CONFIG_KIND)?)
        }
        GatewayCliKey::Grok => {
            current_grok_gateway_endpoint(required_target_path(targets, GROK_CONFIG_KIND)?)
        }
        GatewayCliKey::Kimi => {
            current_kimi_gateway_endpoint(required_target_path(targets, KIMI_CONFIG_KIND)?)
        }
        GatewayCliKey::Gemini => {
            current_gemini_gateway_endpoint(required_target_path(targets, GEMINI_ENV_KIND)?)
        }
        GatewayCliKey::Antigravity => {
            current_gemini_gateway_endpoint(required_target_path(targets, ANTIGRAVITY_ENV_KIND)?)
        }
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => current_workbuddy_family_endpoint(
            cli_key,
            required_target_path(targets, models_kind_for(cli_key))?,
        ),
        GatewayCliKey::OpenCode => Ok(None),
    }
}

fn cli_gateway_endpoint(cli_key: GatewayCliKey, base_origin: &str) -> String {
    let base_origin = base_origin.trim_end_matches('/');
    match cli_key {
        GatewayCliKey::Claude => format!("{base_origin}/anthropic"),
        GatewayCliKey::ClaudeDesktop => format!("{base_origin}/claude-desktop"),
        GatewayCliKey::Codex => format!("{base_origin}/openai/v1"),
        GatewayCliKey::Grok => format!("{base_origin}/grok/v1"),
        GatewayCliKey::Kimi => format!("{base_origin}/kimi/v1"),
        GatewayCliKey::Gemini => format!("{base_origin}/gemini/v1beta"),
        GatewayCliKey::Antigravity => format!("{base_origin}/antigravity/v1beta"),
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            format!("{base_origin}/{}/v1", family_route_segment(cli_key))
        }
        GatewayCliKey::OpenCode => base_origin.to_string(),
    }
}

fn current_claude_gateway_endpoint(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let value = read_json_file(path)?;
    Ok(value
        .pointer("/env/ANTHROPIC_BASE_URL")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string))
}

/// Read the Claude Desktop 3P profile's `inferenceGatewayBaseUrl` (the gateway
/// endpoint Claude Desktop is currently routed through).
fn current_claude_desktop_gateway_endpoint(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let value = read_json_file(path)?;
    Ok(value
        .get("inferenceGatewayBaseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string))
}

/// Read the primary Claude Desktop provider's model routes and turn them into
/// gateway-profile `inferenceModels` specs so the app menu shows the mapped models.
fn desktop_gateway_model_specs(
    db: &SqliteDbState,
    provider_id: &str,
) -> Result<Vec<claude_desktop_config_writer::GatewayModelSpec>, String> {
    let raw =
        db.with_conn(|conn| db_get(conn, DbTable::CliProvider(Cli::ClaudeDesktop), provider_id))?;
    let Some(raw) = raw else {
        log::debug!("[desktop-gateway] no provider row found for id {provider_id}");
        return Ok(Vec::new());
    };
    let provider = crate::coding::claude_desktop::adapter::from_db_value_provider(raw);
    log::debug!(
        "[desktop-gateway] reading model specs for provider '{}' (category={}, applied={})",
        provider.name,
        provider.category,
        provider.is_applied
    );
    let settings_config = serde_json::from_str::<Value>(&provider.settings_config).ok();
    Ok(claude_desktop_config_writer::desktop_proxy_model_specs(
        provider.meta.as_ref(),
        settings_config.as_ref(),
    ))
}

/// Rewrite the Claude Desktop 3P files so the app is routed through the local
/// gateway. Writes deploymentMode 3p, a gateway profile pointing at
/// `gateway_endpoint` with a sentinel api key, applies the profile id, and
/// surfaces the provider's mapped models in `inferenceModels`.
fn apply_desktop_gateway_config(
    _targets: &CliProxyTargets,
    gateway_endpoint: &str,
    model_specs: Vec<claude_desktop_config_writer::GatewayModelSpec>,
) -> Result<(), String> {
    log::debug!(
        "[desktop-gateway] writing gateway profile with {} model specs",
        model_specs.len()
    );
    let desktop = claude_desktop_config_writer::current_platform_paths()
        .map_err(|error| format!("Claude Desktop: {error}"))?;
    let model_specs = (!model_specs.is_empty()).then_some(model_specs.as_slice());
    claude_desktop_config_writer::apply_gateway_proxy_profile(
        &desktop,
        gateway_endpoint,
        DESKTOP_GATEWAY_API_KEY,
        model_specs,
    )
}

fn active_codex_model_provider_id(document: &DocumentMut) -> Option<String> {
    document
        .as_table()
        .get("model_provider")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Active model_provider for takeover. Defaults to `custom` when unset.
/// Legacy `ai-toolbox-gateway` is not treated as the session bucket — callers
/// migrate off it during patch.
fn resolve_codex_takeover_provider_id(document: &DocumentMut) -> String {
    match active_codex_model_provider_id(document) {
        Some(id) if id == GATEWAY_PROVIDER_ID => DEFAULT_CODEX_PROVIDER_ID.to_string(),
        Some(id) => id,
        None => DEFAULT_CODEX_PROVIDER_ID.to_string(),
    }
}

/// Active Kimi provider table key for takeover, resolved through the CLI's own
/// lookup chain: `default_model` -> `[models.<key>].provider`. Custom applied
/// providers project their own key (e.g. `axonhub`), so patching only
/// `managed:kimi-code` would leave CLI traffic bypassing the gateway. Falls
/// back to the official managed provider when the chain is incomplete.
fn resolve_kimi_takeover_provider_key(document: &DocumentMut) -> String {
    document
        .as_table()
        .get("default_model")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|model_key| {
            document
                .as_table()
                .get("models")
                .and_then(Item::as_table_like)
                .and_then(|models| models.get(model_key))
                .and_then(Item::as_table_like)
                .and_then(|model| model.get("provider"))
                .and_then(Item::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| DEFAULT_KIMI_PROVIDER_KEY.to_string())
}

fn codex_provider_base_url(document: &DocumentMut, provider_id: &str) -> Option<String> {
    document
        .as_table()
        .get("model_providers")
        .and_then(Item::as_table)
        .and_then(|providers| providers.get(provider_id))
        .and_then(Item::as_table)
        .and_then(|provider| provider.get("base_url"))
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn codex_provider_exists(document: &DocumentMut, provider_id: &str) -> bool {
    document
        .as_table()
        .get("model_providers")
        .and_then(Item::as_table)
        .and_then(|providers| providers.get(provider_id))
        .is_some()
}

fn restorable_codex_model_provider_id(backup_document: &DocumentMut) -> Option<String> {
    let provider_id = active_codex_model_provider_id(backup_document)?;
    if provider_id != GATEWAY_PROVIDER_ID {
        return Some(provider_id);
    }

    if codex_provider_exists(backup_document, DEFAULT_CODEX_PROVIDER_ID) {
        Some(DEFAULT_CODEX_PROVIDER_ID.to_string())
    } else {
        None
    }
}

fn current_codex_gateway_endpoint(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let document = parse_toml_file(path)?;
    // Prefer active provider table (new strategy). Fall back to legacy sentinel.
    if let Some(active_id) = active_codex_model_provider_id(&document) {
        if let Some(base_url) = codex_provider_base_url(&document, &active_id) {
            return Ok(Some(base_url));
        }
    }
    Ok(codex_provider_base_url(&document, GATEWAY_PROVIDER_ID))
}

fn current_grok_gateway_endpoint(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let document = parse_toml_file(path)?;
    let selected_model = document
        .as_table()
        .get("models")
        .and_then(Item::as_table)
        .and_then(|models| models.get("default"))
        .and_then(Item::as_str);
    if selected_model != Some(GATEWAY_PROVIDER_ID) {
        return Ok(None);
    }
    Ok(document
        .as_table()
        .get("model")
        .and_then(Item::as_table)
        .and_then(|models| models.get(GATEWAY_PROVIDER_ID))
        .and_then(Item::as_table_like)
        .and_then(|model| model.get("base_url"))
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string))
}

fn current_kimi_gateway_endpoint(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let document = parse_toml_file(path)?;
    let provider_key = resolve_kimi_takeover_provider_key(&document);
    let provider_table = document
        .as_table()
        .get("providers")
        .and_then(Item::as_table)
        .and_then(|providers| providers.get(&provider_key))
        .and_then(Item::as_table_like);
    if provider_table
        .and_then(|provider| provider.get("api_key"))
        .and_then(Item::as_str)
        .map(str::trim)
        != Some(GATEWAY_API_KEY)
    {
        return Ok(None);
    }
    Ok(provider_table
        .and_then(|provider| provider.get("base_url"))
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string))
}

fn current_gemini_gateway_endpoint(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(path).map_err(|error| {
        format!(
            "Failed to read Gemini CLI .env {}: {}",
            path.display(),
            error
        )
    })?;
    Ok(parse_env_content(&content)
        .remove("GOOGLE_GEMINI_BASE_URL")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty()))
}

fn rewrite_claude_wsl_gateway_content(
    content: &str,
    windows_gateway_endpoint: &str,
    wsl_gateway_endpoint: &str,
) -> Result<Option<String>, String> {
    let mut value = serde_json::from_str::<Value>(content)
        .map_err(|error| format!("Failed to parse WSL Claude settings JSON: {error}"))?;
    let Some(env) = value.get_mut("env").and_then(Value::as_object_mut) else {
        return Ok(None);
    };

    let base_url_matches = env
        .get("ANTHROPIC_BASE_URL")
        .and_then(Value::as_str)
        .map(str::trim)
        == Some(windows_gateway_endpoint);
    let gateway_token_matches = env
        .get("ANTHROPIC_AUTH_TOKEN")
        .or_else(|| env.get("ANTHROPIC_API_KEY"))
        .and_then(Value::as_str)
        .map(str::trim)
        == Some(GATEWAY_API_KEY);

    if !base_url_matches || !gateway_token_matches {
        return Ok(None);
    }

    env.insert(
        "ANTHROPIC_BASE_URL".to_string(),
        Value::String(wsl_gateway_endpoint.to_string()),
    );
    let content = write_json_value_to_string(&value)?;
    Ok(Some(format!("{content}\n")))
}

fn rewrite_codex_wsl_gateway_content(
    content: &str,
    windows_gateway_endpoint: &str,
    wsl_gateway_endpoint: &str,
) -> Result<Option<String>, String> {
    let mut document = parse_toml_document(content, "WSL Codex config")?;
    let mut changed = false;

    // New strategy: rewrite active provider base_url when it matches Windows gateway.
    let active_ids: Vec<String> = match active_codex_model_provider_id(&document) {
        Some(id) => vec![id],
        None => Vec::new(),
    };
    // Also rewrite legacy sentinel table if present.
    let mut candidate_ids = active_ids;
    if !candidate_ids.iter().any(|id| id == GATEWAY_PROVIDER_ID) {
        candidate_ids.push(GATEWAY_PROVIDER_ID.to_string());
    }

    for provider_id in candidate_ids {
        let Some(provider_table) = document
            .as_table_mut()
            .get_mut("model_providers")
            .and_then(Item::as_table_mut)
            .and_then(|providers| providers.get_mut(provider_id.as_str()))
            .and_then(Item::as_table_mut)
        else {
            continue;
        };
        if provider_table
            .get("base_url")
            .and_then(Item::as_str)
            .map(str::trim)
            != Some(windows_gateway_endpoint)
        {
            continue;
        }
        provider_table["base_url"] = value(wsl_gateway_endpoint);
        let windows_catalog_url = format!(
            "{}/models",
            windows_gateway_endpoint.trim_end_matches('/')
        );
        let wsl_catalog_url = format!("{}/models", wsl_gateway_endpoint.trim_end_matches('/'));
        if provider_table
            .get("model_catalog_url")
            .and_then(Item::as_str)
            .map(str::trim)
            == Some(windows_catalog_url.as_str())
        {
            provider_table["model_catalog_url"] = value(wsl_catalog_url.as_str());
        }
        changed = true;
    }

    if changed {
        Ok(Some(document.to_string()))
    } else {
        Ok(None)
    }
}

fn rewrite_grok_wsl_gateway_content(
    content: &str,
    windows_gateway_endpoint: &str,
    wsl_gateway_endpoint: &str,
) -> Result<Option<String>, String> {
    let mut document = parse_toml_document(content, "WSL Grok config")?;
    let selected_model = document
        .as_table()
        .get("models")
        .and_then(Item::as_table)
        .and_then(|models| models.get("default"))
        .and_then(Item::as_str);
    if selected_model != Some(GATEWAY_PROVIDER_ID) {
        return Ok(None);
    }
    let Some(model_table) = document
        .as_table_mut()
        .get_mut("model")
        .and_then(Item::as_table_mut)
        .and_then(|models| models.get_mut(GATEWAY_PROVIDER_ID))
        .and_then(Item::as_table_like_mut)
    else {
        return Ok(None);
    };
    if model_table
        .get("base_url")
        .and_then(Item::as_str)
        .map(str::trim)
        != Some(windows_gateway_endpoint)
    {
        return Ok(None);
    }
    model_table.insert("base_url", value(wsl_gateway_endpoint));
    Ok(Some(document.to_string()))
}

fn rewrite_kimi_wsl_gateway_content(
    content: &str,
    windows_gateway_endpoint: &str,
    wsl_gateway_endpoint: &str,
) -> Result<Option<String>, String> {
    let mut document = parse_toml_document(content, "WSL Kimi config")?;
    let provider_key = resolve_kimi_takeover_provider_key(&document);
    let Some(provider_table) = document
        .as_table_mut()
        .get_mut("providers")
        .and_then(Item::as_table_mut)
        .and_then(|providers| providers.get_mut(&provider_key))
        .and_then(Item::as_table_like_mut)
    else {
        return Ok(None);
    };
    if provider_table
        .get("api_key")
        .and_then(Item::as_str)
        .map(str::trim)
        != Some(GATEWAY_API_KEY)
    {
        return Ok(None);
    }
    if provider_table
        .get("base_url")
        .and_then(Item::as_str)
        .map(str::trim)
        != Some(windows_gateway_endpoint)
    {
        return Ok(None);
    }
    provider_table.insert("base_url", value(wsl_gateway_endpoint));
    Ok(Some(document.to_string()))
}

fn rewrite_gemini_wsl_gateway_content(
    content: &str,
    windows_gateway_endpoint: &str,
    wsl_gateway_endpoint: &str,
) -> Result<Option<String>, String> {
    let env = parse_env_content(content);
    let base_url_matches = env.get("GOOGLE_GEMINI_BASE_URL").map(|value| value.trim())
        == Some(windows_gateway_endpoint);
    let gateway_key_matches =
        env.get("GEMINI_API_KEY").map(|value| value.trim()) == Some(GATEWAY_API_KEY);

    if !base_url_matches || !gateway_key_matches {
        return Ok(None);
    }

    let rewritten = merge_env_content(
        content,
        &BTreeMap::from([(
            "GOOGLE_GEMINI_BASE_URL".to_string(),
            wsl_gateway_endpoint.to_string(),
        )]),
    );
    Ok(Some(rewritten))
}

fn patch_claude_settings(
    path: &Path,
    gateway_endpoint: &str,
    primary_provider: &UpstreamProvider,
    write_model_fields: bool,
    backup_content: Option<&str>,
    force_local_auto_mode_classifier: bool,
) -> Result<(), String> {
    let mut value = if path.exists() {
        read_json_file(path)?
    } else {
        Value::Object(Map::new())
    };
    let backup = backup_content
        .map(|content| serde_json::from_str::<Value>(content))
        .transpose()
        .map_err(|error| format!("Failed to parse Claude gateway backup: {error}"))?;
    // A value the user wrote in the original settings.json always wins: the
    // backup is authoritative when present, and the on-disk value is the
    // pre-takeover original when no backup content is supplied.
    let user_auto_mode_value = match backup.as_ref() {
        Some(backup) => backup.pointer(CLAUDE_AUTO_MODE_SERVER_POINTER).cloned(),
        None => value.pointer(CLAUDE_AUTO_MODE_SERVER_POINTER).cloned(),
    };
    let root = ensure_json_object(&mut value);
    let env = root
        .entry("env")
        .or_insert_with(|| Value::Object(Map::new()));
    let env = ensure_json_object(env);
    env.remove("ANTHROPIC_API_KEY");
    env.insert(
        "ANTHROPIC_BASE_URL".to_string(),
        Value::String(gateway_endpoint.to_string()),
    );
    env.insert(
        "ANTHROPIC_AUTH_TOKEN".to_string(),
        Value::String(GATEWAY_API_KEY.to_string()),
    );
    if let Some(user_value) = user_auto_mode_value {
        env.insert(CLAUDE_AUTO_MODE_SERVER_ENV_KEY.to_string(), user_value);
    } else if force_local_auto_mode_classifier {
        env.insert(
            CLAUDE_AUTO_MODE_SERVER_ENV_KEY.to_string(),
            Value::String("0".to_string()),
        );
    } else {
        env.remove(CLAUDE_AUTO_MODE_SERVER_ENV_KEY);
    }

    if write_model_fields {
        let model_mapping = &primary_provider.model_mapping;
        let default_model = model_mapping.default_model.as_deref();
        let sonnet_upstream = model_mapping.sonnet_model.as_deref().or(default_model);
        let opus_upstream = model_mapping.opus_model.as_deref().or(default_model);
        let haiku_upstream = model_mapping.haiku_model.as_deref().or(default_model);
        let fable_upstream = model_mapping
            .fable_model
            .as_deref()
            .or(model_mapping.opus_model.as_deref())
            .or(default_model);
        env.insert(
            "ANTHROPIC_MODEL".to_string(),
            Value::String(claude_client_model_alias(
                CLAUDE_STANDARD_MODEL,
                sonnet_upstream,
            )),
        );
        env.insert(
            "ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(),
            Value::String(claude_client_model_alias(
                CLAUDE_STANDARD_HAIKU_MODEL,
                haiku_upstream,
            )),
        );
        env.insert(
            "ANTHROPIC_DEFAULT_SONNET_MODEL".to_string(),
            Value::String(claude_client_model_alias(
                CLAUDE_STANDARD_SONNET_MODEL,
                sonnet_upstream,
            )),
        );
        env.insert(
            "ANTHROPIC_DEFAULT_OPUS_MODEL".to_string(),
            Value::String(claude_client_model_alias(
                CLAUDE_STANDARD_OPUS_MODEL,
                opus_upstream,
            )),
        );
        env.insert(
            "ANTHROPIC_DEFAULT_FABLE_MODEL".to_string(),
            Value::String(claude_client_model_alias(
                CLAUDE_STANDARD_FABLE_MODEL,
                fable_upstream,
            )),
        );
        env.remove("ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME");
        env.remove("ANTHROPIC_DEFAULT_SONNET_MODEL_NAME");
        env.remove("ANTHROPIC_DEFAULT_OPUS_MODEL_NAME");
        env.remove("ANTHROPIC_DEFAULT_FABLE_MODEL_NAME");
        // These three describe a *specific* channel's models, so leaving them in
        // place would pin subagents and the picker entry to the old channel while
        // the gateway routes everything else. The backup holds them for restore.
        env.remove("CLAUDE_CODE_SUBAGENT_MODEL");
        env.remove("ANTHROPIC_CUSTOM_MODEL_OPTION");
        env.remove("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME");
        if let Some(model_name) = provider_model_name(
            primary_provider.model_mapping.haiku_model.as_deref(),
            primary_provider.model_mapping.default_model.as_deref(),
        ) {
            env.insert(
                "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME".to_string(),
                Value::String(model_name),
            );
        }
        if let Some(model_name) = provider_model_name(
            primary_provider.model_mapping.sonnet_model.as_deref(),
            primary_provider.model_mapping.default_model.as_deref(),
        ) {
            env.insert(
                "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME".to_string(),
                Value::String(model_name),
            );
        }
        if let Some(model_name) = provider_model_name(
            primary_provider.model_mapping.opus_model.as_deref(),
            primary_provider.model_mapping.default_model.as_deref(),
        ) {
            env.insert(
                "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME".to_string(),
                Value::String(model_name),
            );
        }
        if let Some(model_name) = provider_model_name(
            primary_provider
                .model_mapping
                .fable_model
                .as_deref()
                .or(primary_provider.model_mapping.opus_model.as_deref()),
            primary_provider.model_mapping.default_model.as_deref(),
        ) {
            env.insert(
                "ANTHROPIC_DEFAULT_FABLE_MODEL_NAME".to_string(),
                Value::String(model_name),
            );
        }
    } else if let Some(backup) = backup.as_ref() {
        restore_json_pointer_fields(&mut value, Some(backup), &CLAUDE_MODEL_FIELD_POINTERS);
    }
    write_json_file(path, &value)
}

fn provider_model_name(family_model: Option<&str>, default_model: Option<&str>) -> Option<String> {
    family_model
        .or(default_model)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn claude_client_model_alias(default_alias: &str, upstream_model: Option<&str>) -> String {
    upstream_model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|upstream_model| client_alias_for_upstream(default_alias, upstream_model).to_string())
        .unwrap_or_else(|| default_alias.to_string())
}

fn restore_claude_settings(path: &Path, backup_content: Option<&str>) -> Result<(), String> {
    let mut current = if path.exists() {
        read_json_file(path)?
    } else {
        Value::Object(Map::new())
    };
    let backup = backup_content
        .map(|content| serde_json::from_str::<Value>(content))
        .transpose()
        .map_err(|error| format!("Failed to parse Claude gateway backup: {error}"))?;
    restore_json_pointer_fields(
        &mut current,
        backup.as_ref(),
        &[
            "/env/ANTHROPIC_BASE_URL",
            "/env/ANTHROPIC_AUTH_TOKEN",
            "/env/ANTHROPIC_API_KEY",
            "/env/ANTHROPIC_MODEL",
            "/env/ANTHROPIC_DEFAULT_HAIKU_MODEL",
            "/env/ANTHROPIC_DEFAULT_SONNET_MODEL",
            "/env/ANTHROPIC_DEFAULT_OPUS_MODEL",
            "/env/ANTHROPIC_DEFAULT_FABLE_MODEL",
            "/env/ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME",
            "/env/ANTHROPIC_DEFAULT_SONNET_MODEL_NAME",
            "/env/ANTHROPIC_DEFAULT_OPUS_MODEL_NAME",
            "/env/ANTHROPIC_DEFAULT_FABLE_MODEL_NAME",
            "/env/CLAUDE_CODE_SUBAGENT_MODEL",
            "/env/ANTHROPIC_CUSTOM_MODEL_OPTION",
            "/env/ANTHROPIC_CUSTOM_MODEL_OPTION_NAME",
            CLAUDE_AUTO_MODE_SERVER_POINTER,
        ],
    );
    // Older gateway takeovers wrote reasoning model as a managed field.
    restore_json_pointer_fields(
        &mut current,
        backup.as_ref(),
        &[CLAUDE_LEGACY_REASONING_MODEL_POINTER],
    );
    write_json_file(path, &current)
}

/// Gateway-side Codex model discovery is only projected for a single,
/// non-plugin, native Responses primary provider whose own record opted in.
fn codex_gateway_model_discovery_enabled(
    db: &SqliteDbState,
    mode: GatewayProxyMode,
    primary_provider: Option<&UpstreamProvider>,
) -> bool {
    if mode != GatewayProxyMode::Single {
        return false;
    }
    let Some(primary_provider) = primary_provider else {
        return false;
    };
    if primary_provider.plugin_provider.is_some() {
        return false;
    }
    if primary_provider.target_protocol != AiProtocol::OpenAiResponses {
        return false;
    }
    let Ok(Some(provider)) = get_codex_provider_from_sqlite(db, &primary_provider.id) else {
        return false;
    };
    if provider.category == "official" {
        return false;
    }
    let Ok(settings) = serde_json::from_str::<Value>(&provider.settings_config) else {
        return false;
    };
    extract_codex_model_discovery_enabled(&settings)
}

/// Whether a Codex `model_catalog_url` has the exact shape the gateway writes:
/// plain HTTP, no query/fragment, path `/openai/v1/models`, and a loopback /
/// private-IP (WSL host) or `localhost` authority. Gateway takeovers only ever
/// write this shape, so external/public catalog URLs are not misclassified.
fn is_gateway_owned_codex_model_catalog_url(url: &str) -> bool {
    let Ok(parsed_url) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    if parsed_url.scheme() != "http"
        || parsed_url.query().is_some()
        || parsed_url.fragment().is_some()
        || parsed_url.path().trim_end_matches('/') != "/openai/v1/models"
    {
        return false;
    }
    let Some(host) = parsed_url.host_str() else {
        return false;
    };
    let host = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(address)) => address.is_loopback() || address.is_private(),
        Ok(std::net::IpAddr::V6(address)) => address.is_loopback(),
        Err(_) => false,
    }
}

fn set_codex_model_discovery_feature(document: &mut DocumentMut, enabled: bool) {
    if enabled {
        let features = document
            .as_table_mut()
            .entry("features")
            .or_insert_with(|| Item::Table(toml_edit::Table::new()));
        let Some(features_table) = features.as_table_like_mut() else {
            log::warn!(
                "[Codex Gateway] config.toml [features] is not a table; model discovery feature skipped"
            );
            return;
        };
        features_table.insert("api_key_model_discovery", value(true));
    } else {
        if let Some(features_table) = document
            .as_table_mut()
            .get_mut("features")
            .and_then(Item::as_table_like_mut)
        {
            features_table.remove("api_key_model_discovery");
        }
        remove_empty_toml_table(document, "features");
    }
}

fn remove_ai_toolbox_model_catalog_pointer(document: &mut DocumentMut) {
    let should_remove = document
        .get("model_catalog_json")
        .and_then(Item::as_str)
        .map(is_codex_ai_toolbox_model_catalog_pointer)
        .unwrap_or(false);
    if should_remove {
        document.as_table_mut().remove("model_catalog_json");
    }
}

fn restore_codex_model_catalog_pointer(
    document: &mut DocumentMut,
    backup: Option<&DocumentMut>,
) {
    match backup.and_then(|backup_document| backup_document.get("model_catalog_json")) {
        Some(backup_item) => {
            document["model_catalog_json"] = backup_item.clone();
        }
        None => remove_ai_toolbox_model_catalog_pointer(document),
    }
}

fn restore_codex_model_discovery_feature(
    document: &mut DocumentMut,
    backup: Option<&DocumentMut>,
    removed_gateway_catalog_url: bool,
) {
    let backup_value = backup
        .and_then(|backup_document| backup_document.get("features"))
        .and_then(Item::as_table_like)
        .and_then(|features| features.get("api_key_model_discovery"))
        .cloned();
    match backup_value {
        Some(backup_item) => {
            let features = document
                .as_table_mut()
                .entry("features")
                .or_insert_with(|| Item::Table(toml_edit::Table::new()));
            if let Some(features_table) = features.as_table_like_mut() {
                features_table.insert("api_key_model_discovery", backup_item);
            }
        }
        // With a backup the pre-takeover state is authoritative; without one
        // only clear the feature when a gateway-owned catalog URL was actually
        // removed, so a user's hand-written feature is never destroyed.
        None if backup.is_some() || removed_gateway_catalog_url => {
            set_codex_model_discovery_feature(document, false);
        }
        None => {}
    }
}

fn patch_codex_config(
    path: &Path,
    gateway_endpoint: &str,
    preserve_official_auth: bool,
    mode: GatewayProxyMode,
    codex_websocket_enabled: bool,
    model_discovery_enabled: bool,
) -> Result<String, String> {
    let mut document = read_or_new_toml_document(path)?;
    let provider_id = resolve_codex_takeover_provider_id(&document);

    // Keep model_provider on the user's active id (default custom) so session
    // history buckets stay continuous. Do not introduce ai-toolbox-gateway.
    document["model_provider"] = value(provider_id.as_str());

    if document.get("model_providers").is_none() {
        let mut parent = toml_edit::Table::new();
        parent.set_implicit(true);
        document["model_providers"] = Item::Table(parent);
    }

    let providers = document["model_providers"]
        .as_table_mut()
        .ok_or_else(|| "Codex [model_providers] must be a table".to_string())?;

    // Drop legacy sentinel so config no longer shows two providers.
    providers.remove(GATEWAY_PROVIDER_ID);

    if !providers.contains_key(provider_id.as_str()) {
        providers.insert(provider_id.as_str(), Item::Table(toml_edit::Table::new()));
    }
    let provider_table = providers
        .get_mut(provider_id.as_str())
        .and_then(Item::as_table_mut)
        .ok_or_else(|| format!("Codex [model_providers.{provider_id}] must be a table"))?;

    provider_table["base_url"] = value(gateway_endpoint);
    provider_table["wire_api"] = value("responses");
    // This describes the local gateway transport, not the upstream protocol.
    // Aggregate mode cannot choose a site during the handshake because the
    // model arrives in the first response.create event, so Codex must use HTTP/SSE.
    //
    // The runtime gate is projected too (issue #426): with the setting off the
    // gateway answers every upgrade with 426, so advertising `true` would make
    // Codex open a WebSocket it cannot use and fall back on every session. Codex
    // defaults a missing `supports_websockets` to false, which is why writing the
    // line only when the gate is open is enough to keep it on HTTP/SSE.
    provider_table["supports_websockets"] =
        value(mode != GatewayProxyMode::Aggregate && codex_websocket_enabled);
    if provider_table.get("requires_openai_auth").is_none() {
        provider_table["requires_openai_auth"] = value(true);
    }
    if preserve_official_auth {
        provider_table["experimental_bearer_token"] = value(GATEWAY_API_KEY);
    } else {
        provider_table.remove("experimental_bearer_token");
    }
    // Codex resolves a provider `env_key` before every credential the takeover
    // writes (`bearer_auth_for_provider` → `provider.api_key()?` in
    // codex-rs/model-provider/src/auth.rs), so a leftover line makes Codex abort
    // with "Missing environment variable: `OPENAI_API_KEY`" instead of ever
    // reaching the gateway — even though `auth.json`/the bearer token holds the
    // gateway key (issue #401). The backup keeps the original table and restore
    // reinstates it wholesale, so dropping the line here is reversible; the
    // no-backup restore path deliberately leaves it alone rather than destroying
    // a value it cannot prove.
    provider_table.remove("env_key");

    let gateway_catalog_url = format!("{}/models", gateway_endpoint.trim_end_matches('/'));
    if model_discovery_enabled {
        provider_table["model_catalog_url"] = value(gateway_catalog_url.as_str());
        set_codex_model_discovery_feature(&mut document, true);
        remove_ai_toolbox_model_catalog_pointer(&mut document);
    } else {
        let points_to_this_gateway = provider_table
            .get("model_catalog_url")
            .and_then(Item::as_str)
            .map(is_gateway_owned_codex_model_catalog_url)
            .unwrap_or(false);
        if points_to_this_gateway {
            provider_table.remove("model_catalog_url");
            set_codex_model_discovery_feature(&mut document, false);
        }
    }

    write_toml_file(path, &document)?;
    Ok(provider_id)
}

fn remove_codex_gateway_managed_provider(
    document: &mut DocumentMut,
    provider_id: &str,
    backup_provider_keys: &BTreeSet<String>,
) -> bool {
    if provider_id == GATEWAY_PROVIDER_ID || backup_provider_keys.contains(provider_id) {
        return false;
    }

    let Some(providers_table) = document
        .as_table_mut()
        .get_mut("model_providers")
        .and_then(Item::as_table_mut)
    else {
        return false;
    };

    let mut removed_gateway_catalog_url = false;
    let should_remove_provider = match providers_table
        .get_mut(provider_id)
        .and_then(Item::as_table_mut)
    {
        Some(provider_table) => {
            provider_table.remove("base_url");
            provider_table.remove("wire_api");
            provider_table.remove("supports_websockets");
            provider_table.remove("experimental_bearer_token");
            provider_table.remove("requires_openai_auth");
            if provider_table
                .get("model_catalog_url")
                .and_then(Item::as_str)
                .map(is_gateway_owned_codex_model_catalog_url)
                .unwrap_or(false)
            {
                provider_table.remove("model_catalog_url");
                removed_gateway_catalog_url = true;
            }
            provider_table.is_empty()
        }
        None => false,
    };
    if should_remove_provider {
        providers_table.remove(provider_id);
    }
    removed_gateway_catalog_url
}

fn patch_grok_config(path: &Path, gateway_endpoint: &str) -> Result<(), String> {
    let mut document = read_or_new_toml_document(path)?;
    document["models"]["default"] = value(GATEWAY_PROVIDER_ID);
    let model_root = document["model"].or_insert(Item::Table(toml_edit::Table::new()));
    let model_root = model_root
        .as_table_mut()
        .ok_or_else(|| "Grok [model] must be a table".to_string())?;
    let mut gateway_model = toml_edit::Table::new();
    gateway_model["model"] = value("grok-build");
    gateway_model["name"] = value("AI Toolbox Gateway");
    gateway_model["base_url"] = value(gateway_endpoint);
    gateway_model["api_key"] = value(GATEWAY_API_KEY);
    gateway_model["api_backend"] = value("responses");
    model_root.insert(GATEWAY_PROVIDER_ID, Item::Table(gateway_model));
    write_toml_file(path, &document)
}

/// Rewrites every custom model in `models.json` to point at the local gateway.
///
/// Only entries carrying both a `url` and an `apiKey` are touched: those are the
/// custom models. The products' built-in Tencent-hosted models live inside the
/// app rather than in this file, so a takeover here cannot redirect them.
///
/// Restoration does not undo these fields one by one. The manifest already
/// holds a whole-file backup written before this runs, and restoring that
/// verbatim also brings back product-owned keys the gateway never understood;
/// a field-level rollback would silently drop them.
fn patch_workbuddy_family_models(path: &Path, gateway_base: &str) -> Result<(), String> {
    let raw = fs::read_to_string(path).unwrap_or_default();
    let mut document =
        crate::coding::workbuddy_family::models_json::ModelsDocument::parse(&raw, path.exists())?;
    let endpoint = format!(
        "{}{}",
        gateway_base.trim_end_matches('/'),
        crate::coding::workbuddy_family::models_json::CHAT_COMPLETIONS_SUFFIX
    );
    for entry in document.models.iter_mut() {
        let Some(object) = entry.as_object_mut() else {
            continue;
        };
        let has_url = object
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty());
        let has_key = object
            .get("apiKey")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty());
        if !has_url || !has_key {
            continue;
        }
        object.insert("url".to_string(), Value::String(endpoint.clone()));
        object.insert(
            "apiKey".to_string(),
            Value::String(GATEWAY_API_KEY.to_string()),
        );
        // The gateway serves the raw OpenAI Chat path, so the product must stop
        // appending its own `/chat/completions` (and must not rewrite the URL).
        object.insert("useCustomProtocol".to_string(), Value::Bool(true));
    }
    let mut body = serde_json::to_string_pretty(&document.to_value())
        .map_err(|error| format!("Failed to serialize models.json: {error}"))?;
    body.push('\n');
    // Atomic: both products watch `models.json` on a 1-second debounce and a
    // half-written file parses as an error, which blanks their model list until
    // the next successful read.
    write_family_models_file(path, &body)
}

/// Temp-file + rename for the family's `models.json`.
///
/// Separate from the generic `write_text_file` because only this file has a
/// watcher: the other CLIs' config files are read on demand, so a plain write
/// there cannot be observed mid-flight.
fn write_family_models_file(path: &Path, content: &str) -> Result<(), String> {
    crate::coding::workbuddy_family::models_json::atomic_write(path, content.as_bytes())
}

/// Puts `models.json` back from the manifest backup.
///
/// A missing backup means the file did not exist before takeover; the caller
/// handles that case by deleting the file the gateway created.
fn restore_workbuddy_family_models(
    path: &Path,
    backup_content: Option<&str>,
) -> Result<(), String> {
    match backup_content {
        Some(content) => write_family_models_file(path, content),
        None => delete_if_exists(path),
    }
}

/// The gateway endpoint currently written into `models.json`, if any.
///
/// Detection keys off the takeover path segment (`/workbuddy/v1` or
/// `/codebuddy/v1`) rather than a port: the port changes with gateway settings,
/// the segment does not.
/// The URL segment the WorkBuddy family's gateway route lives under.
///
/// Shared by the patch (writes `<base>/<segment>/v1/chat/completions`), the
/// probe (reads it back), and `cli_gateway_endpoint` (the expected value the
/// probe is compared against). Three places deriving the same string by hand
/// is how the probe ended up returning a suffixed URL that never matched.
fn family_route_segment(cli_key: GatewayCliKey) -> &'static str {
    match cli_key {
        GatewayCliKey::Codebuddy => "codebuddy",
        _ => "workbuddy",
    }
}

fn current_workbuddy_family_endpoint(
    cli_key: GatewayCliKey,
    path: &Path,
) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("Failed to read {}: {}", path.display(), error))?;
    let Ok(document) =
        crate::coding::workbuddy_family::models_json::ModelsDocument::parse(&raw, true)
    else {
        return Ok(None);
    };
    let marker = format!(
        "/{}/v1{}",
        family_route_segment(cli_key),
        crate::coding::workbuddy_family::models_json::CHAT_COMPLETIONS_SUFFIX
    );
    for entry in &document.models {
        let Some(url) = entry.get("url").and_then(Value::as_str) else {
            continue;
        };
        if let Some(index) = url.find(&marker) {
            // Return the **base**: `cli_gateway_endpoint` (the expected value
            // this is compared against) has no `/chat/completions` suffix, so
            // returning the full URL here made every engaged WorkBuddy /
            // CodeBuddy report `Drifted` forever.
            let prefix = &url[..index];
            return Ok(Some(format!(
                "{prefix}/{}/v1",
                family_route_segment(cli_key)
            )));
        }
    }
    Ok(None)
}

fn patch_kimi_config(path: &Path, gateway_endpoint: &str) -> Result<String, String> {
    let mut document = read_or_new_toml_document(path)?;
    let provider_key = resolve_kimi_takeover_provider_key(&document);
    let providers_root = document["providers"].or_insert(Item::Table(toml_edit::Table::new()));
    let providers_root = providers_root
        .as_table_mut()
        .ok_or_else(|| "Kimi [providers] must be a table".to_string())?;
    let managed_provider = providers_root
        .entry(&provider_key)
        .or_insert(Item::Table(toml_edit::Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| "Kimi active provider entry must be a table".to_string())?;
    managed_provider.insert("type", value("openai"));
    managed_provider.insert("base_url", value(gateway_endpoint));
    managed_provider.insert("api_key", value(GATEWAY_API_KEY));
    write_toml_file(path, &document)?;
    Ok(provider_key)
}

fn restore_grok_config(path: &Path, backup_content: Option<&str>) -> Result<(), String> {
    let mut current = read_or_new_toml_document(path)?;
    let backup = backup_content
        .map(|content| parse_toml_document(content, "Grok gateway backup"))
        .transpose()?;

    if current
        .as_table()
        .get("models")
        .and_then(Item::as_table)
        .and_then(|models| models.get("default"))
        .and_then(Item::as_str)
        == Some(GATEWAY_PROVIDER_ID)
    {
        if let Some(models) = current
            .as_table_mut()
            .get_mut("models")
            .and_then(Item::as_table_mut)
        {
            models.remove("default");
        }
    }
    if let Some(models) = current
        .as_table_mut()
        .get_mut("model")
        .and_then(Item::as_table_mut)
    {
        models.remove(GATEWAY_PROVIDER_ID);
    }

    if let Some(backup_document) = backup.as_ref() {
        if let Some(default_model) = backup_document
            .as_table()
            .get("models")
            .and_then(Item::as_table)
            .and_then(|models| models.get("default"))
            .cloned()
        {
            current["models"]["default"] = default_model;
        }
        if let Some(gateway_model) = backup_document
            .as_table()
            .get("model")
            .and_then(Item::as_table)
            .and_then(|models| models.get(GATEWAY_PROVIDER_ID))
            .cloned()
        {
            current["model"][GATEWAY_PROVIDER_ID] = gateway_model;
        }
    }

    remove_empty_toml_table(&mut current, "models");
    remove_empty_toml_table(&mut current, "model");
    write_toml_file(path, &current)
}

fn restore_codex_config(
    path: &Path,
    backup_content: Option<&str>,
    managed_agent_defaults: &crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults,
) -> Result<(), String> {
    let mut current = read_or_new_toml_document(path)?;
    let backup = backup_content
        .map(|content| parse_toml_document(content, "Codex gateway backup"))
        .transpose()?;
    let managed_provider_id = resolve_codex_takeover_provider_id(&current);
    let restored_model_provider = backup.as_ref().and_then(restorable_codex_model_provider_id);
    let backup_provider_items: Vec<(String, Item)> = backup
        .as_ref()
        .and_then(|backup_document| {
            backup_document
                .as_table()
                .get("model_providers")
                .and_then(Item::as_table)
        })
        .map(|backup_providers| {
            backup_providers
                .iter()
                .filter(|(provider_key, _)| *provider_key != GATEWAY_PROVIDER_ID)
                .map(|(provider_key, provider_item)| {
                    (provider_key.to_string(), provider_item.clone())
                })
                .collect()
        })
        .unwrap_or_default();
    let backup_provider_keys: BTreeSet<String> = backup_provider_items
        .iter()
        .map(|(provider_key, _)| provider_key.clone())
        .collect();

    // Always strip legacy sentinel.
    if let Some(providers_table) = current
        .as_table_mut()
        .get_mut("model_providers")
        .and_then(Item::as_table_mut)
    {
        providers_table.remove(GATEWAY_PROVIDER_ID);
    }
    if current
        .as_table()
        .get("model_provider")
        .and_then(Item::as_str)
        == Some(GATEWAY_PROVIDER_ID)
    {
        current.as_table_mut().remove("model_provider");
    }

    match restored_model_provider {
        Some(model_provider) => {
            current["model_provider"] = value(model_provider);
        }
        None => {
            current.as_table_mut().remove("model_provider");
        }
    }

    let removed_gateway_catalog_url = remove_codex_gateway_managed_provider(
        &mut current,
        &managed_provider_id,
        &backup_provider_keys,
    );
    restore_codex_model_catalog_pointer(&mut current, backup.as_ref());
    restore_codex_model_discovery_feature(
        &mut current,
        backup.as_ref(),
        removed_gateway_catalog_url,
    );

    // Reconcile the `[agents]` keys an aggregate takeover introduced. Reading
    // the pre-takeover value out of the same backup keeps the rollback exact
    // without persisting a second copy of the user's settings.
    restore_codex_agent_defaults(&mut current, backup.as_ref(), managed_agent_defaults);
    remove_empty_toml_table(&mut current, "agents");

    // Restore each backup provider table (includes pre-takeover base_url).
    for (provider_key, provider_item) in backup_provider_items {
        current["model_providers"][&provider_key] = provider_item;
    }

    remove_empty_toml_table(&mut current, "model_providers");
    write_toml_file(path, &current)
}

fn patch_codex_auth(
    path: &Path,
    preserve_official_auth: bool,
    backup_content: Option<&str>,
) -> Result<(), String> {
    if preserve_official_auth {
        return restore_codex_gateway_auth_fields(path, backup_content);
    }

    let mut value = if path.exists() {
        read_json_file(path)?
    } else {
        Value::Object(Map::new())
    };
    let root = ensure_json_object(&mut value);
    root.insert(
        "OPENAI_API_KEY".to_string(),
        Value::String(GATEWAY_API_KEY.to_string()),
    );
    root.insert("auth_mode".to_string(), Value::String("apikey".to_string()));
    write_json_file(path, &value)
}

fn restore_codex_gateway_auth_fields(
    path: &Path,
    backup_content: Option<&str>,
) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let current = read_json_file(path)?;
    if current.get("OPENAI_API_KEY").and_then(Value::as_str) != Some(GATEWAY_API_KEY) {
        return Ok(());
    }

    restore_codex_auth(path, backup_content)
}

fn restore_codex_auth(path: &Path, backup_content: Option<&str>) -> Result<(), String> {
    let mut current = if path.exists() {
        read_json_file(path)?
    } else {
        Value::Object(Map::new())
    };
    let backup = backup_content
        .map(|content| serde_json::from_str::<Value>(content))
        .transpose()
        .map_err(|error| format!("Failed to parse Codex gateway auth backup: {error}"))?;
    restore_json_pointer_fields(
        &mut current,
        backup.as_ref(),
        &["/OPENAI_API_KEY", "/auth_mode"],
    );
    write_json_file(path, &current)
}

/// Managed Kimi provider fields. Takeover only rewrites these three fields on
/// the active provider table, so restore must also be field-level: a whole-file
/// rollback would revert unrelated edits made during the takeover window.
const KIMI_MANAGED_PROVIDER_FIELDS: [&str; 3] = ["type", "base_url", "api_key"];

/// Provider table keys recorded by a manifest's managed fields
/// (`providers.<key>.type` / `.base_url` / `.api_key`).
fn kimi_managed_provider_keys_from_fields(managed_fields: &[String]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for field in managed_fields {
        let Some(rest) = field.strip_prefix("providers.") else {
            continue;
        };
        let Some(stripped) = ["type", "base_url", "api_key"]
            .iter()
            .find_map(|suffix| rest.strip_suffix(suffix))
        else {
            continue;
        };
        // Drop the separator dot left behind by the suffix strip.
        let key = stripped.strip_suffix('.').unwrap_or(stripped);
        if !key.is_empty() && !keys.iter().any(|existing| existing == key) {
            keys.push(key.to_string());
        }
    }
    keys
}

fn restore_kimi_config(
    path: &Path,
    backup_content: Option<&str>,
    managed_fields: &[String],
) -> Result<(), String> {
    let mut current = read_or_new_toml_document(path)?;
    let backup = backup_content
        .map(|content| parse_toml_document(content, "Kimi gateway backup"))
        .transpose()?;

    // Prefer the provider keys recorded at patch time (manifest managed
    // fields); fall back to the CLI's own lookup chain for legacy manifests.
    let mut provider_keys = kimi_managed_provider_keys_from_fields(managed_fields);
    let resolved_key = resolve_kimi_takeover_provider_key(&current);
    // Also always restore the key the live file itself resolves as managed: a
    // crash between apply and the manifest re-sync leaves the manifest pointing
    // at the placeholder key while the real provider table was patched.
    // Placeholder-key restore is a harmless no-op; this one covers the drift.
    if !provider_keys.iter().any(|key| key == &resolved_key) {
        provider_keys.push(resolved_key);
    }

    for provider_key in provider_keys {
        // 1. Clear the managed fields from the active provider table.
        let mut table_left_empty = false;
        if let Some(provider_table) = current
            .as_table_mut()
            .get_mut("providers")
            .and_then(Item::as_table_mut)
            .and_then(|providers| providers.get_mut(&provider_key))
            .and_then(Item::as_table_like_mut)
        {
            for field in KIMI_MANAGED_PROVIDER_FIELDS {
                provider_table.remove(field);
            }
            table_left_empty = provider_table.is_empty();
        }
        // 2. Restore the managed fields from the backup.
        let backup_table = backup
            .as_ref()
            .and_then(|document| document.as_table().get("providers"))
            .and_then(Item::as_table_like)
            .and_then(|providers| providers.get(&provider_key))
            .and_then(Item::as_table_like);
        match backup_table {
            Some(backup_table) => {
                // Defensive mirror of `patch_kimi_config`'s table access: a
                // user-corrupted non-table shape must fail cleanly instead of
                // panicking the restore path — restore is the last-resort net
                // that brings the CLI back to direct connectivity.
                let providers_root =
                    current["providers"].or_insert(Item::Table(toml_edit::Table::new()));
                let providers_root = providers_root
                    .as_table_mut()
                    .ok_or_else(|| "Kimi [providers] must be a table".to_string())?;
                let provider_table = providers_root
                    .entry(provider_key.as_str())
                    .or_insert(Item::Table(toml_edit::Table::new()))
                    .as_table_like_mut()
                    .ok_or_else(|| "Kimi active provider entry must be a table".to_string())?;
                for field in KIMI_MANAGED_PROVIDER_FIELDS {
                    if let Some(backup_value) = backup_table.get(field) {
                        provider_table.insert(field, backup_value.clone());
                    }
                }
            }
            // A missing backup table with no leftover fields means the patch
            // created the provider table itself: drop it instead of leaving a
            // hollow entry behind.
            None if table_left_empty => {
                if let Some(providers) = current
                    .as_table_mut()
                    .get_mut("providers")
                    .and_then(Item::as_table_mut)
                {
                    providers.remove(&provider_key);
                }
            }
            None => {}
        }
    }
    // Drop an empty [providers] root that only existed for the gateway entry.
    if current
        .as_table()
        .get("providers")
        .and_then(Item::as_table_like)
        .is_some_and(|providers| providers.is_empty())
    {
        current.as_table_mut().remove("providers");
    }
    write_toml_file(path, &current)
}

fn patch_gemini_env(path: &Path, gateway_endpoint: &str) -> Result<(), String> {
    let existing_content = if path.exists() {
        fs::read_to_string(path).map_err(|error| {
            format!(
                "Failed to read Gemini CLI .env {}: {}",
                path.display(),
                error
            )
        })?
    } else {
        String::new()
    };
    let provider_env = BTreeMap::from([
        ("GEMINI_API_KEY".to_string(), GATEWAY_API_KEY.to_string()),
        (
            "GOOGLE_GEMINI_BASE_URL".to_string(),
            gateway_endpoint.to_string(),
        ),
    ]);
    write_text_file(path, &merge_env_content(&existing_content, &provider_env))
}

fn restore_gemini_env(path: &Path, backup_content: Option<&str>) -> Result<(), String> {
    let current = if path.exists() {
        fs::read_to_string(path).map_err(|error| {
            format!(
                "Failed to read Gemini CLI .env {}: {}",
                path.display(),
                error
            )
        })?
    } else {
        String::new()
    };
    let backup_env = backup_content.map(parse_env_content).unwrap_or_default();
    write_text_file(path, &restore_env_content(&current, &backup_env))
}

fn patch_gemini_settings(path: &Path) -> Result<(), String> {
    let mut value = if path.exists() {
        read_json_file(path)?
    } else {
        Value::Object(Map::new())
    };
    set_json_path_string(
        &mut value,
        &["security", "auth", "selectedType"],
        "gemini-api-key",
    );
    write_json_file(path, &value)
}

fn restore_gemini_settings(path: &Path, backup_content: Option<&str>) -> Result<(), String> {
    let mut current = if path.exists() {
        read_json_file(path)?
    } else {
        Value::Object(Map::new())
    };
    let backup = backup_content
        .map(|content| serde_json::from_str::<Value>(content))
        .transpose()
        .map_err(|error| format!("Failed to parse Gemini gateway settings backup: {error}"))?;
    restore_json_pointer_fields(
        &mut current,
        backup.as_ref(),
        &["/security/auth/selectedType"],
    );
    write_json_file(path, &current)
}

fn read_json_file(path: &Path) -> Result<Value, String> {
    let content = fs::read_to_string(path)
        .map_err(|error| format!("Failed to read JSON file {}: {}", path.display(), error))?;
    serde_json::from_str(&content)
        .map_err(|error| format!("Failed to parse JSON file {}: {}", path.display(), error))
}

fn write_json_file(path: &Path, value: &Value) -> Result<(), String> {
    let content = write_json_value_to_string(value)?;
    write_text_file(path, &format!("{content}\n"))
}

fn write_json_value_to_string(value: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(value)
        .map_err(|error| format!("Failed to serialize JSON value: {}", error))
}

fn write_text_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!("Failed to create directory {}: {}", parent.display(), error)
        })?;
    }
    fs::write(path, content)
        .map_err(|error| format!("Failed to write {}: {}", path.display(), error))
}

fn ensure_json_object(value: &mut Value) -> &mut Map<String, Value> {
    if !value.is_object() {
        *value = Value::Object(Map::new());
    }
    value
        .as_object_mut()
        .expect("value was normalized to object")
}

fn set_json_path_string(value: &mut Value, path: &[&str], next_value: &str) {
    let mut current = value;
    for key in &path[..path.len().saturating_sub(1)] {
        let object = ensure_json_object(current);
        current = object
            .entry((*key).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if let Some(last_key) = path.last() {
        ensure_json_object(current).insert(
            (*last_key).to_string(),
            Value::String(next_value.to_string()),
        );
    }
}

fn restore_json_pointer_fields(current: &mut Value, backup: Option<&Value>, pointers: &[&str]) {
    for pointer in pointers {
        match backup.and_then(|value| value.pointer(pointer)).cloned() {
            Some(value) => set_json_pointer(current, pointer, value),
            None => remove_json_pointer(current, pointer),
        }
    }
}

fn set_json_pointer(current: &mut Value, pointer: &str, next_value: Value) {
    let parts: Vec<&str> = pointer.trim_start_matches('/').split('/').collect();
    let mut value = current;
    for part in &parts[..parts.len().saturating_sub(1)] {
        let object = ensure_json_object(value);
        value = object
            .entry((*part).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if let Some(last_part) = parts.last() {
        ensure_json_object(value).insert((*last_part).to_string(), next_value);
    }
}

fn remove_json_pointer(current: &mut Value, pointer: &str) {
    let parts: Vec<&str> = pointer.trim_start_matches('/').split('/').collect();
    if parts.is_empty() {
        return;
    }
    let mut value = current;
    for part in &parts[..parts.len().saturating_sub(1)] {
        let Some(next_value) = value
            .as_object_mut()
            .and_then(|object| object.get_mut(*part))
        else {
            return;
        };
        value = next_value;
    }
    if let Some(last_part) = parts.last() {
        if let Some(object) = value.as_object_mut() {
            object.remove(*last_part);
        }
    }
}

fn parse_toml_file(path: &Path) -> Result<DocumentMut, String> {
    let content = fs::read_to_string(path)
        .map_err(|error| format!("Failed to read TOML file {}: {}", path.display(), error))?;
    parse_toml_document(&content, &path.display().to_string())
}

fn read_or_new_toml_document(path: &Path) -> Result<DocumentMut, String> {
    if path.exists() {
        parse_toml_file(path)
    } else {
        Ok(DocumentMut::new())
    }
}

fn parse_toml_document(content: &str, label: &str) -> Result<DocumentMut, String> {
    if content.trim().is_empty() {
        return Ok(DocumentMut::new());
    }
    content
        .parse::<DocumentMut>()
        .map_err(|error| format!("Failed to parse {label}: {error}"))
}

fn write_toml_file(path: &Path, document: &DocumentMut) -> Result<(), String> {
    let content = render_toml_document(document);
    write_text_file(path, &content)
}

fn render_toml_document(document: &DocumentMut) -> String {
    let content = document.to_string();
    let with_schema = if content.trim_start().starts_with("#:schema") {
        content
    } else {
        format!("#:schema none\n{content}")
    };
    if with_schema.ends_with('\n') {
        with_schema
    } else {
        format!("{with_schema}\n")
    }
}

fn remove_empty_toml_table(document: &mut DocumentMut, key: &str) {
    let should_remove = document
        .as_table()
        .get(key)
        .and_then(Item::as_table)
        .map(|table| table.is_empty())
        .unwrap_or(false);
    if should_remove {
        document.as_table_mut().remove(key);
    }
}

fn parse_env_line_key(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let candidate = trimmed.strip_prefix("export ").unwrap_or(trimmed);
    let (key, _) = candidate.split_once('=')?;
    let key = key.trim();
    if key.is_empty() {
        None
    } else {
        Some(key.to_string())
    }
}

fn parse_env_content(content: &str) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let candidate = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((key, raw_value)) = candidate.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = raw_value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        result.insert(key.to_string(), value);
    }
    result
}

fn serialize_env_value(value: &str) -> String {
    if value
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\'' | '#' | '='))
    {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

fn merge_env_content(existing_content: &str, provider_env: &BTreeMap<String, String>) -> String {
    let managed_keys: BTreeSet<&str> = GEMINI_MANAGED_ENV_KEYS.into_iter().collect();
    let mut lines: Vec<String> = existing_content
        .lines()
        .filter(|line| {
            parse_env_line_key(line)
                .map(|key| !managed_keys.contains(key.as_str()))
                .unwrap_or(true)
        })
        .map(str::to_string)
        .collect();

    if !lines.is_empty()
        && !lines
            .last()
            .map(|line| line.trim().is_empty())
            .unwrap_or(false)
    {
        lines.push(String::new());
    }

    for (key, value) in provider_env {
        if managed_keys.contains(key.as_str()) && !value.trim().is_empty() {
            lines.push(format!("{}={}", key, serialize_env_value(value.trim())));
        }
    }

    while lines
        .last()
        .map(|line| line.trim().is_empty())
        .unwrap_or(false)
    {
        lines.pop();
    }

    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

fn restore_env_content(current_content: &str, backup_env: &BTreeMap<String, String>) -> String {
    let backup_managed_env: BTreeMap<String, String> = backup_env
        .iter()
        .filter(|(key, _)| GEMINI_MANAGED_ENV_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    merge_env_content(current_content, &backup_managed_env)
}

fn sha256_hex(content: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content);
    format!("{:x}", hasher.finalize())
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_directory_switch_requires_all_cli_takeovers_to_be_restored() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(temporary.path());
        assert!(ensure_data_dir_can_change(&paths).is_ok());
        for cli_key in GatewayCliKey::supported_mvp() {
            let mut manifest = CliProxyManifest::new(
                cli_key,
                "http://127.0.0.1:8080".into(),
                "test".into(),
                GatewayProxyMode::Single,
                "provider".into(),
            );
            write_manifest(&paths, cli_key, &manifest).unwrap();
            assert!(ensure_data_dir_can_change(&paths)
                .unwrap_err()
                .contains(cli_key.as_str()));
            manifest.enabled = false;
            write_manifest(&paths, cli_key, &manifest).unwrap();
            assert!(ensure_data_dir_can_change(&paths).is_ok());
        }
        fs::write(paths.manifest_path(GatewayCliKey::Codex), "{broken").unwrap();
        assert!(ensure_data_dir_can_change(&paths).is_err());
    }
    use serde_json::json;

    fn claude_test_provider(
        default_model: Option<&str>,
        haiku_model: Option<&str>,
        sonnet_model: Option<&str>,
        opus_model: Option<&str>,
    ) -> UpstreamProvider {
        UpstreamProvider {
            supports_websockets: None,
            cli_key: GatewayCliKey::Claude,
            id: "provider-1".to_string(),
            name: "Provider 1".to_string(),
            base_url: "https://api.example.com".to_string(),
            api_key: "key".to_string(),
            target_protocol:
                crate::coding::proxy_gateway::transformer::AiProtocol::AnthropicMessages,
            auth_strategy:
                crate::coding::proxy_gateway::runtime::ProviderAuthStrategy::AnthropicApiKey,
            is_full_url: false,
            custom_path: None,
            sort_index: Some(0),
            meta: super::super::types::ProviderGatewayMeta::default(),
            model_mapping: super::super::runtime::UpstreamModelMapping {
                default_model: default_model.map(str::to_string),
                auto_review_model: None,
                haiku_model: haiku_model.map(str::to_string),
                sonnet_model: sonnet_model.map(str::to_string),
                opus_model: opus_model.map(str::to_string),
                fable_model: None,
                reasoning_model: None,
                rewrite_rules: Vec::new(),
                auxiliary_models: std::collections::BTreeMap::new(),
                native_memory_models: Vec::new(),
            },

            plugin_provider: None,
        }
    }

    fn test_proxy_gateway_settings(wsl_host: &str) -> ProxyGatewaySettings {
        let mut settings = ProxyGatewaySettings::default();
        settings.wsl_host = wsl_host.to_string();
        settings
    }

    fn test_manifest_with_file(
        cli_key: GatewayCliKey,
        file_kind: &str,
        managed_fields: &[&str],
    ) -> CliProxyManifest {
        let mut manifest = CliProxyManifest::new(
            cli_key,
            "http://127.0.0.1:37123".to_string(),
            "2026-05-17T00:00:00Z".to_string(),
            GatewayProxyMode::Single,
            "provider-1".to_string(),
        );
        manifest.files.push(CliProxyManifestFile {
            kind: file_kind.to_string(),
            path: "C:\\Users\\User\\runtime-config".to_string(),
            existed: true,
            backup_rel_path: "backups/runtime-config".to_string(),
            backup_sha256: None,
            backup_size: None,
            managed_fields: managed_fields
                .iter()
                .map(|field| field.to_string())
                .collect(),
        });
        manifest
    }

    #[test]
    fn claude_takeover_and_restore_only_manage_gateway_env_keys() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        write_json_file(
            &settings_path,
            &json!({
                "env": {
                    "CLAUDE_CODE_ENABLE_TELEMETRY": false,
                    "ANTHROPIC_BASE_URL": "https://old.example.com",
                    "ANTHROPIC_AUTH_TOKEN": "old-token",
                    // These two name models only the pre-takeover channel has.
                    // The gateway must drop them while it is in charge, then put
                    // them back on restore — see the takeover/restore assertions.
                    "CLAUDE_CODE_SUBAGENT_MODEL": "old-subagent",
                    "ANTHROPIC_CUSTOM_MODEL_OPTION": "old-custom",
                    "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME": "Old custom"
                },
                "hooks": {"keep": true}
            }),
        )
        .unwrap();
        let backup = fs::read_to_string(&settings_path).unwrap();
        let mut primary_provider = claude_test_provider(
            Some("provider-default"),
            Some("provider-haiku"),
            Some("provider-sonnet"),
            Some("provider-opus"),
        );
        primary_provider.model_mapping.fable_model = Some("provider-fable".to_string());

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &primary_provider,
            true,
            None,
            false,
        )
        .unwrap();
        let patched = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str),
            Some("http://127.0.0.1:37123/anthropic")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_MODEL")
                .and_then(Value::as_str),
            Some(CLAUDE_STANDARD_MODEL)
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_SONNET_MODEL")
                .and_then(Value::as_str),
            Some(CLAUDE_STANDARD_SONNET_MODEL)
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_FABLE_MODEL")
                .and_then(Value::as_str),
            Some(CLAUDE_STANDARD_FABLE_MODEL)
        );
        assert_eq!(patched.pointer("/env/ANTHROPIC_REASONING_MODEL"), None);
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-haiku")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_SONNET_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-sonnet")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_OPUS_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-opus")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_FABLE_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-fable")
        );
        assert_eq!(
            patched
                .pointer("/env/CLAUDE_CODE_ENABLE_TELEMETRY")
                .and_then(Value::as_bool),
            Some(false)
        );
        // Left in place they would pin subagents and one picker row to the
        // channel the gateway just took over from.
        assert!(patched.pointer("/env/CLAUDE_CODE_SUBAGENT_MODEL").is_none());
        assert!(patched
            .pointer("/env/ANTHROPIC_CUSTOM_MODEL_OPTION")
            .is_none());
        assert!(patched
            .pointer("/env/ANTHROPIC_CUSTOM_MODEL_OPTION_NAME")
            .is_none());
        assert_eq!(
            patched.pointer("/hooks/keep").and_then(Value::as_bool),
            Some(true)
        );

        restore_claude_settings(&settings_path, Some(&backup)).unwrap();
        let restored = read_json_file(&settings_path).unwrap();
        assert_eq!(
            restored
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str),
            Some("https://old.example.com")
        );
        assert!(restored.pointer("/env/ANTHROPIC_MODEL").is_none());
        assert!(restored.pointer("/env/ANTHROPIC_REASONING_MODEL").is_none());
        assert!(restored
            .pointer("/env/ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME")
            .is_none());
        assert!(restored
            .pointer("/env/ANTHROPIC_DEFAULT_SONNET_MODEL_NAME")
            .is_none());
        assert!(restored
            .pointer("/env/ANTHROPIC_DEFAULT_OPUS_MODEL_NAME")
            .is_none());
        assert!(restored
            .pointer("/env/ANTHROPIC_DEFAULT_FABLE_MODEL_NAME")
            .is_none());
        assert_eq!(
            restored
                .pointer("/env/CLAUDE_CODE_ENABLE_TELEMETRY")
                .and_then(Value::as_bool),
            Some(false)
        );
        // Restore is exact: the channel the user returns to gets its own
        // subagent pin and picker entry back.
        assert_eq!(
            restored
                .pointer("/env/CLAUDE_CODE_SUBAGENT_MODEL")
                .and_then(Value::as_str),
            Some("old-subagent")
        );
        assert_eq!(
            restored
                .pointer("/env/ANTHROPIC_CUSTOM_MODEL_OPTION")
                .and_then(Value::as_str),
            Some("old-custom")
        );
        assert_eq!(
            restored
                .pointer("/env/ANTHROPIC_CUSTOM_MODEL_OPTION_NAME")
                .and_then(Value::as_str),
            Some("Old custom")
        );
    }

    #[test]
    fn claude_model_env_fields_publish_point_release_catalog_ids() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        let mut primary_provider = claude_test_provider(
            Some("provider-default"),
            Some("claude-haiku-4-5"),
            Some("claude-sonnet-5.6"),
            Some("anthropic/claude-opus-5-6-20261221"),
        );
        primary_provider.model_mapping.fable_model = Some("claude-fable-5.2".to_string());

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &primary_provider,
            true,
            None,
            false,
        )
        .unwrap();

        let patched = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_MODEL")
                .and_then(Value::as_str),
            Some("claude-sonnet-5-6")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_SONNET_MODEL")
                .and_then(Value::as_str),
            Some("claude-sonnet-5-6")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_OPUS_MODEL")
                .and_then(Value::as_str),
            Some("claude-opus-5-6")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_FABLE_MODEL")
                .and_then(Value::as_str),
            Some("claude-fable-5-2")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_HAIKU_MODEL")
                .and_then(Value::as_str),
            Some("claude-haiku-4-5")
        );
    }

    #[test]
    fn claude_model_env_fields_keep_5_5_compatibility_and_generation_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        let primary_provider = claude_test_provider(
            Some("claude-sonnet-5.5"),
            None,
            Some("claude-sonnet-5.5"),
            Some("claude-opus-5"),
        );

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &primary_provider,
            true,
            None,
            false,
        )
        .unwrap();

        let patched = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_MODEL")
                .and_then(Value::as_str),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_SONNET_MODEL")
                .and_then(Value::as_str),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_OPUS_MODEL")
                .and_then(Value::as_str),
            Some("claude-opus-5")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_HAIKU_MODEL")
                .and_then(Value::as_str),
            Some("claude-haiku-4-5")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_FABLE_MODEL")
                .and_then(Value::as_str),
            Some("claude-fable-5")
        );
    }

    #[test]
    fn claude_model_name_fields_fall_back_to_default_model() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        let primary_provider = claude_test_provider(Some("provider-default"), None, None, None);

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &primary_provider,
            true,
            None,
            false,
        )
        .unwrap();

        let patched = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-default")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_SONNET_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-default")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_OPUS_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-default")
        );
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_FABLE_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-default")
        );
    }

    #[test]
    fn claude_fable_model_name_fields_fall_back_to_opus_model() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        let primary_provider = claude_test_provider(None, None, None, Some("provider-opus"));

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &primary_provider,
            true,
            None,
            false,
        )
        .unwrap();

        let patched = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_DEFAULT_FABLE_MODEL_NAME")
                .and_then(Value::as_str),
            Some("provider-opus")
        );
    }

    #[test]
    fn claude_model_name_fields_are_omitted_without_provider_models() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        write_json_file(
            &settings_path,
            &json!({
                "env": {
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME": "stale-haiku",
                    "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME": "stale-sonnet",
                    "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME": "stale-opus",
                    "ANTHROPIC_DEFAULT_FABLE_MODEL_NAME": "stale-fable"
                }
            }),
        )
        .unwrap();
        let primary_provider = claude_test_provider(None, None, None, None);

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &primary_provider,
            true,
            None,
            false,
        )
        .unwrap();

        let patched = read_json_file(&settings_path).unwrap();
        assert!(patched
            .pointer("/env/ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME")
            .is_none());
        assert!(patched
            .pointer("/env/ANTHROPIC_DEFAULT_SONNET_MODEL_NAME")
            .is_none());
        assert!(patched
            .pointer("/env/ANTHROPIC_DEFAULT_OPUS_MODEL_NAME")
            .is_none());
        assert!(patched
            .pointer("/env/ANTHROPIC_DEFAULT_FABLE_MODEL_NAME")
            .is_none());
    }

    #[test]
    fn claude_single_restore_without_backup_removes_failover_model_fields() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        write_json_file(
            &settings_path,
            &json!({
                "env": {
                    "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic",
                    "ANTHROPIC_AUTH_TOKEN": GATEWAY_API_KEY,
                    "ANTHROPIC_MODEL": CLAUDE_STANDARD_MODEL,
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL": CLAUDE_STANDARD_HAIKU_MODEL,
                    "ANTHROPIC_DEFAULT_SONNET_MODEL": CLAUDE_STANDARD_SONNET_MODEL,
                    "ANTHROPIC_DEFAULT_OPUS_MODEL": CLAUDE_STANDARD_OPUS_MODEL,
                    "ANTHROPIC_DEFAULT_FABLE_MODEL": CLAUDE_STANDARD_FABLE_MODEL,
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME": "provider-haiku",
                    "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME": "provider-sonnet",
                    "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME": "provider-opus",
                    "ANTHROPIC_DEFAULT_FABLE_MODEL_NAME": "provider-fable"
                }
            }),
        )
        .unwrap();
        let primary_provider = claude_test_provider(Some("provider-default"), None, None, None);

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &primary_provider,
            false,
            Some("{}"),
            false,
        )
        .unwrap();

        let patched = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str),
            Some("http://127.0.0.1:37123/anthropic")
        );
        for pointer in CLAUDE_MODEL_FIELD_POINTERS {
            assert!(
                patched.pointer(pointer).is_none(),
                "{pointer} should be removed"
            );
        }
    }

    #[test]
    fn restore_claude_settings_handles_legacy_reasoning_model_field() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        write_json_file(
            &settings_path,
            &json!({
                "env": {
                    "ANTHROPIC_REASONING_MODEL": CLAUDE_STANDARD_MODEL
                }
            }),
        )
        .unwrap();

        restore_claude_settings(
            &settings_path,
            Some(
                r#"{
                    "env": {
                        "ANTHROPIC_REASONING_MODEL": "user-reasoning-model"
                    }
                }"#,
            ),
        )
        .unwrap();
        let restored = read_json_file(&settings_path).unwrap();
        assert_eq!(
            restored
                .pointer("/env/ANTHROPIC_REASONING_MODEL")
                .and_then(Value::as_str),
            Some("user-reasoning-model")
        );

        restore_claude_settings(&settings_path, Some("{}")).unwrap();
        let restored = read_json_file(&settings_path).unwrap();
        assert!(restored.pointer("/env/ANTHROPIC_REASONING_MODEL").is_none());
    }

    #[test]
    fn codex_takeover_writes_mode_specific_websocket_capability_and_restores_original() {
        // The projected value is the AND of two independent gates: aggregate mode
        // can never use WS (the model is unknown at handshake time), and the
        // single/failover runtime answers `426` while the setting is off (#426).
        for mode in [
            GatewayProxyMode::Single,
            GatewayProxyMode::Failover,
            GatewayProxyMode::Aggregate,
        ] {
            for websocket_enabled in [false, true] {
                for original in [None, Some(false), Some(true)] {
                    let directory = tempfile::tempdir().unwrap();
                    let path = directory.path().join("config.toml");
                    let capability = original
                        .map(|value| format!("supports_websockets = {value}\n"))
                        .unwrap_or_default();
                    let backup = format!("model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://upstream.example/v1\"\n{capability}");
                    write_text_file(&path, &backup).unwrap();
                    patch_codex_config(
                        &path,
                        "http://127.0.0.1:37123/openai/v1",
                        false,
                        mode,
                        websocket_enabled,
                        false,
                    )
                    .unwrap();
                    let patched = parse_toml_file(&path).unwrap();
                    assert_eq!(
                        patched["model_providers"]["custom"]["supports_websockets"].as_bool(),
                        Some(mode != GatewayProxyMode::Aggregate && websocket_enabled)
                    );
                    assert!(codex_config_managed_fields_for_provider("custom")
                        .contains(&"model_providers.custom.supports_websockets".to_string()));
                    restore_codex_config(
                        &path,
                        Some(&backup),
                        &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
                    )
                    .unwrap();
                    let restored = parse_toml_file(&path).unwrap();
                    assert_eq!(
                        restored["model_providers"]["custom"]
                            .get("supports_websockets")
                            .and_then(Item::as_bool),
                        original
                    );
                }
            }
        }
    }

    #[test]
    fn codex_model_discovery_takeover_writes_gateway_catalog_url_and_restores() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model_provider = "custom"
model_catalog_json = "ai-toolbox-codex-model-catalog.json"

[features]
plugins = true

[model_providers.custom]
name = "Custom"
base_url = "https://upstream.example/v1"
"#,
        )
        .unwrap();
        let backup = fs::read_to_string(&config_path).unwrap();

        let provider_id = patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            false,
            GatewayProxyMode::Single,
            false,
            true,
        )
        .unwrap();
        assert_eq!(provider_id, "custom");
        let patched = parse_toml_file(&config_path).unwrap();
        assert_eq!(
            patched["model_providers"]["custom"]["model_catalog_url"].as_str(),
            Some("http://127.0.0.1:37123/openai/v1/models")
        );
        assert_eq!(
            patched["features"]["api_key_model_discovery"].as_bool(),
            Some(true)
        );
        assert_eq!(patched["features"]["plugins"].as_bool(), Some(true));
        assert!(patched.get("model_catalog_json").is_none());

        let managed_fields = codex_config_managed_fields_for_provider("custom");
        assert!(managed_fields
            .contains(&"model_providers.custom.model_catalog_url".to_string()));
        assert!(managed_fields.contains(&"features.api_key_model_discovery".to_string()));

        restore_codex_config(
            &config_path,
            Some(&backup),
            &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
        )
        .unwrap();
        let restored = parse_toml_file(&config_path).unwrap();
        assert_eq!(
            restored["model_providers"]["custom"]["base_url"].as_str(),
            Some("https://upstream.example/v1")
        );
        assert!(restored["model_providers"]["custom"]
            .as_table_like()
            .unwrap()
            .get("model_catalog_url")
            .is_none());
        assert!(restored["features"]
            .as_table_like()
            .unwrap()
            .get("api_key_model_discovery")
            .is_none());
        assert_eq!(restored["features"]["plugins"].as_bool(), Some(true));
        assert_eq!(
            restored["model_catalog_json"].as_str(),
            Some("ai-toolbox-codex-model-catalog.json")
        );
    }

    #[test]
    fn codex_model_discovery_takeover_preserves_external_catalog_pointer() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model_provider = "custom"
model_catalog_json = "/custom/catalog.json"

[model_providers.custom]
base_url = "https://upstream.example/v1"
"#,
        )
        .unwrap();
        let backup = fs::read_to_string(&config_path).unwrap();

        patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            false,
            GatewayProxyMode::Single,
            false,
            true,
        )
        .unwrap();
        let patched = parse_toml_file(&config_path).unwrap();
        assert_eq!(
            patched["model_catalog_json"].as_str(),
            Some("/custom/catalog.json")
        );
        assert_eq!(
            patched["model_providers"]["custom"]["model_catalog_url"].as_str(),
            Some("http://127.0.0.1:37123/openai/v1/models")
        );

        restore_codex_config(
            &config_path,
            Some(&backup),
            &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
        )
        .unwrap();
        let restored = parse_toml_file(&config_path).unwrap();
        assert_eq!(
            restored["model_catalog_json"].as_str(),
            Some("/custom/catalog.json")
        );
    }

    #[test]
    fn codex_model_discovery_takeover_disabled_removes_only_stale_gateway_fields() {
        for mode in [
            GatewayProxyMode::Single,
            GatewayProxyMode::Failover,
            GatewayProxyMode::Aggregate,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let config_path = dir.path().join("config.toml");
            write_text_file(
                &config_path,
                r#"
model_provider = "custom"
model_catalog_json = "/custom/catalog.json"

[features]
api_key_model_discovery = true

[model_providers.custom]
base_url = "https://upstream.example/v1"
model_catalog_url = "http://127.0.0.1:9999/openai/v1/models"
"#,
            )
            .unwrap();

            patch_codex_config(
                &config_path,
                "http://127.0.0.1:37123/openai/v1",
                false,
                mode,
                false,
                false,
            )
            .unwrap();
            let patched = parse_toml_file(&config_path).unwrap();
            assert!(patched["model_providers"]["custom"]
                .as_table_like()
                .unwrap()
                .get("model_catalog_url")
                .is_none());
            assert!(patched
                .get("features")
                .and_then(Item::as_table_like)
                .map(|features| features.get("api_key_model_discovery").is_none())
                .unwrap_or(true));
            assert_eq!(
                patched["model_catalog_json"].as_str(),
                Some("/custom/catalog.json"),
                "external pointer is untouched in {mode:?}"
            );
        }
    }

    #[test]
    fn codex_model_discovery_takeover_disabled_keeps_non_gateway_catalog_url() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model_provider = "custom"

[features]
api_key_model_discovery = true

[model_providers.custom]
base_url = "https://upstream.example/v1"
model_catalog_url = "https://keep.example/models"
"#,
        )
        .unwrap();

        patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            false,
            GatewayProxyMode::Single,
            false,
            false,
        )
        .unwrap();
        let patched = parse_toml_file(&config_path).unwrap();
        assert_eq!(
            patched["model_providers"]["custom"]["model_catalog_url"].as_str(),
            Some("https://keep.example/models")
        );
        assert_eq!(
            patched["features"]["api_key_model_discovery"].as_bool(),
            Some(true),
            "user-written discovery feature must stay when no gateway URL is present"
        );
    }

    #[test]
    fn codex_model_discovery_takeover_restore_without_backup_removes_gateway_fields() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model_provider = "custom"
model_catalog_json = "ai-toolbox-codex-model-catalog.json"

[model_providers.custom]
name = "Custom"
base_url = "https://upstream.example/v1"
"#,
        )
        .unwrap();

        patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            false,
            GatewayProxyMode::Single,
            false,
            true,
        )
        .unwrap();

        restore_codex_config(&config_path, None, &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS).unwrap();
        let restored = parse_toml_file(&config_path).unwrap();
        assert!(restored["model_providers"]["custom"]
            .as_table_like()
            .unwrap()
            .get("model_catalog_url")
            .is_none());
        assert!(restored
            .get("features")
            .and_then(Item::as_table_like)
            .map(|features| features.get("api_key_model_discovery").is_none())
            .unwrap_or(true));
        assert!(restored.get("model_catalog_json").is_none());
    }

    #[test]
    fn codex_model_discovery_restore_without_backup_preserves_user_owned_fields() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model_provider = "custom"

[features]
api_key_model_discovery = true

[model_providers.custom]
name = "Custom"
base_url = "https://upstream.example/v1"
model_catalog_url = "https://keep.example/models"
"#,
        )
        .unwrap();

        restore_codex_config(&config_path, None, &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS).unwrap();
        let restored = parse_toml_file(&config_path).unwrap();
        assert_eq!(
            restored["model_providers"]["custom"]["model_catalog_url"].as_str(),
            Some("https://keep.example/models"),
            "no-backup restore must keep a user-owned external model_catalog_url"
        );
        assert_eq!(
            restored["features"]["api_key_model_discovery"].as_bool(),
            Some(true),
            "no-backup restore must keep a user-written discovery feature"
        );
    }

    #[test]
    fn codex_model_discovery_gating_requires_single_native_responses_custom_provider() {
        use crate::coding::proxy_gateway::runtime::ProviderAuthStrategy;
        use crate::coding::proxy_gateway::transformer::AiProtocol;
        use crate::db::helpers::db_put;
        use crate::db::schema::{Cli, DbTable};

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let insert_provider = |id: &str, category: &str, discovery_enabled: bool| {
            let settings = serde_json::json!({
                "auth": { "OPENAI_API_KEY": "sk-test" },
                "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://relay.example/v1\"\n",
                "modelDiscoveryEnabled": discovery_enabled
            })
            .to_string();
            db.with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::CliProvider(Cli::Codex),
                    id,
                    &json!({
                        "name": id,
                        "category": category,
                        "settings_config": settings,
                        "extra_settings_config": "{}",
                        "is_applied": false,
                        "is_disabled": false,
                        "sort_index": 0,
                        "meta": { "apiFormat": "openai_responses" }
                    }),
                )
            })
            .unwrap();
        };
        insert_provider("provider-enabled", "custom", true);
        insert_provider("provider-disabled", "custom", false);
        insert_provider("provider-official", "official", true);

        let mut provider = claude_test_provider(None, None, None, None);
        provider.cli_key = GatewayCliKey::Codex;
        provider.id = "provider-enabled".to_string();
        provider.target_protocol = AiProtocol::OpenAiResponses;
        provider.auth_strategy = ProviderAuthStrategy::Bearer;

        assert!(codex_gateway_model_discovery_enabled(
            &db,
            GatewayProxyMode::Single,
            Some(&provider)
        ));
        assert!(!codex_gateway_model_discovery_enabled(
            &db,
            GatewayProxyMode::Failover,
            Some(&provider)
        ));
        assert!(!codex_gateway_model_discovery_enabled(
            &db,
            GatewayProxyMode::Aggregate,
            Some(&provider)
        ));
        assert!(!codex_gateway_model_discovery_enabled(
            &db,
            GatewayProxyMode::Single,
            None
        ));

        let mut chat_provider = provider.clone();
        chat_provider.target_protocol = AiProtocol::OpenAiChat;
        assert!(!codex_gateway_model_discovery_enabled(
            &db,
            GatewayProxyMode::Single,
            Some(&chat_provider)
        ));

        let mut plugin_provider = provider.clone();
        plugin_provider.plugin_provider =
            Some(crate::plugins::gateway_bridge::PluginProviderRef {
                plugin_spec: "plugin".to_string(),
                provider_id: "plugin-provider".to_string(),
                account_key: None,
                account_strategy: Default::default(),
            });
        assert!(!codex_gateway_model_discovery_enabled(
            &db,
            GatewayProxyMode::Single,
            Some(&plugin_provider)
        ));

        let mut disabled_provider = provider.clone();
        disabled_provider.id = "provider-disabled".to_string();
        assert!(!codex_gateway_model_discovery_enabled(
            &db,
            GatewayProxyMode::Single,
            Some(&disabled_provider)
        ));

        let mut official_provider = provider.clone();
        official_provider.id = "provider-official".to_string();
        assert!(!codex_gateway_model_discovery_enabled(
            &db,
            GatewayProxyMode::Single,
            Some(&official_provider)
        ));
    }

    /// Build a taken-over Codex runtime config plus its manifest, so the
    /// setting-driven re-projection has a real file to edit.
    fn write_taken_over_codex_config(
        paths: &ProxyGatewayPaths,
        mode: GatewayProxyMode,
        capability: Option<bool>,
    ) -> std::path::PathBuf {
        let cli_key = GatewayCliKey::Codex;
        let config_dir = paths.root().join("codex-runtime");
        fs::create_dir_all(&config_dir).unwrap();
        let config_path = config_dir.join("config.toml");
        let capability_line = capability
            .map(|value| format!("supports_websockets = {value}\n"))
            .unwrap_or_default();
        write_text_file(
            &config_path,
            &format!(
                "model_provider = \"custom\"\n\n[model_providers.custom]\nbase_url = \"http://127.0.0.1:37123/openai/v1\"\nwire_api = \"responses\"\n{capability_line}"
            ),
        )
        .unwrap();

        let mut manifest = CliProxyManifest::new(
            cli_key,
            "http://127.0.0.1:37123".to_string(),
            "2026-06-01T00:00:00Z".to_string(),
            mode,
            "provider-1".to_string(),
        );
        manifest.files = vec![CliProxyManifestFile {
            kind: CODEX_CONFIG_KIND.to_string(),
            path: path_to_string(&config_path),
            existed: true,
            backup_rel_path: format!("{CODEX_CONFIG_KIND}.bak"),
            backup_sha256: None,
            backup_size: None,
            managed_fields: codex_config_managed_fields_for_provider("custom"),
        }];
        write_manifest(paths, cli_key, &manifest).unwrap();
        config_path
    }

    fn codex_capability_on_disk(config_path: &Path) -> Option<bool> {
        parse_toml_file(config_path).unwrap()["model_providers"]["custom"]
            .get("supports_websockets")
            .and_then(Item::as_bool)
    }

    #[test]
    fn codex_websocket_setting_reprojection_follows_the_gate_and_skips_aggregate() {
        for mode in [GatewayProxyMode::Single, GatewayProxyMode::Failover] {
            for enabled in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let paths = ProxyGatewayPaths::new(dir.path());
                // Start from the opposite value so the rewrite is observable.
                let config_path = write_taken_over_codex_config(&paths, mode, Some(!enabled));

                assert!(reproject_codex_websocket_capability(&paths, enabled).unwrap());

                assert_eq!(codex_capability_on_disk(&config_path), Some(enabled));
            }
        }

        // Aggregate always projects `false`; the setting must not re-enable WS.
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let config_path = write_taken_over_codex_config(&paths, GatewayProxyMode::Aggregate, None);
        assert!(!reproject_codex_websocket_capability(&paths, true).unwrap());
        assert_eq!(codex_capability_on_disk(&config_path), None);
    }

    #[test]
    fn codex_websocket_reprojection_skips_untaken_over_and_missing_configs() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        // No manifest at all: nothing to project onto.
        assert!(!reproject_codex_websocket_capability(&paths, true).unwrap());

        // Disabled manifest: the CLI is back to direct mode and must be left alone.
        let config_path = write_taken_over_codex_config(&paths, GatewayProxyMode::Single, None);
        let mut manifest = read_manifest(&paths, GatewayCliKey::Codex)
            .unwrap()
            .expect("manifest");
        manifest.enabled = false;
        write_manifest(&paths, GatewayCliKey::Codex, &manifest).unwrap();
        assert!(!reproject_codex_websocket_capability(&paths, true).unwrap());
        assert_eq!(codex_capability_on_disk(&config_path), None);

        // Enabled manifest whose runtime file vanished: do not recreate it.
        manifest.enabled = true;
        write_manifest(&paths, GatewayCliKey::Codex, &manifest).unwrap();
        fs::remove_file(&config_path).unwrap();
        assert!(!reproject_codex_websocket_capability(&paths, true).unwrap());
        assert!(!config_path.exists());
    }

    #[test]
    fn codex_websocket_reprojection_uses_the_managed_provider_not_the_active_one() {
        // A user edit that repoints `model_provider` must not make the gateway
        // stamp the capability onto an unrelated upstream provider.
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let config_path = write_taken_over_codex_config(&paths, GatewayProxyMode::Single, None);
        let mut document = read_or_new_toml_document(&config_path).unwrap();
        document["model_provider"] = value("other");
        document["model_providers"]["other"] = Item::Table(toml_edit::Table::new());
        document["model_providers"]["other"]["base_url"] = value("https://upstream.example/v1");
        write_toml_file(&config_path, &document).unwrap();

        assert!(reproject_codex_websocket_capability(&paths, true).unwrap());

        let patched = parse_toml_file(&config_path).unwrap();
        assert_eq!(
            patched["model_providers"]["custom"]["supports_websockets"].as_bool(),
            Some(true)
        );
        assert!(patched["model_providers"]["other"]
            .get("supports_websockets")
            .is_none());
    }

    #[test]
    fn codex_takeover_rewrites_active_provider_base_url_without_second_provider() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://old.example.com/v1"

[mcp_servers.keep]
command = "node"
"#,
        )
        .unwrap();
        let backup = fs::read_to_string(&config_path).unwrap();

        let provider_id = patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            false,
            GatewayProxyMode::Single,
            true,
            false,
        )
        .unwrap();
        assert_eq!(provider_id, "custom");
        let patched = parse_toml_file(&config_path).unwrap();
        assert_eq!(patched["model_provider"].as_str(), Some("custom"));
        assert_eq!(
            patched["model_providers"]["custom"]["base_url"].as_str(),
            Some("http://127.0.0.1:37123/openai/v1")
        );
        assert_eq!(
            patched["model_providers"]["custom"]["wire_api"].as_str(),
            Some("responses")
        );
        assert_eq!(
            patched["model_providers"]["custom"]["name"].as_str(),
            Some("Custom")
        );
        assert!(patched["model_providers"]
            .get(GATEWAY_PROVIDER_ID)
            .is_none());
        assert!(patched["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table")
            .get("experimental_bearer_token")
            .is_none());
        assert_eq!(
            patched["mcp_servers"]["keep"]["command"].as_str(),
            Some("node")
        );

        restore_codex_config(
            &config_path,
            Some(&backup),
            &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
        )
        .unwrap();
        let restored = parse_toml_file(&config_path).unwrap();
        assert_eq!(restored["model_provider"].as_str(), Some("custom"));
        assert_eq!(
            restored["model_providers"]["custom"]["base_url"].as_str(),
            Some("https://old.example.com/v1")
        );
        assert!(restored["model_providers"]
            .get(GATEWAY_PROVIDER_ID)
            .is_none());
        assert_eq!(
            restored["mcp_servers"]["keep"]["command"].as_str(),
            Some("node")
        );
    }

    #[test]
    fn codex_takeover_removes_provider_env_key_and_restore_brings_it_back() {
        // issue #401: Codex resolves a provider `env_key` before the credential it
        // is handed here (`auth.json` GATEWAY_API_KEY, or the provider bearer token
        // under login preservation), so a takeover that left the line in place made
        // Codex abort with "Missing environment variable: `OPENAI_API_KEY`" and
        // never reach the local gateway. The manifest backup keeps the original
        // table, so restore must put the user's line back — in every mode.
        for mode in [
            GatewayProxyMode::Single,
            GatewayProxyMode::Failover,
            GatewayProxyMode::Aggregate,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let config_path = dir.path().join("config.toml");
            write_text_file(
                &config_path,
                r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://old.example.com/v1"
env_key = "OPENAI_API_KEY"
"#,
            )
            .unwrap();
            let backup = fs::read_to_string(&config_path).unwrap();

            let provider_id = patch_codex_config(
                &config_path,
                "http://127.0.0.1:37123/openai/v1",
                false,
                mode,
                true,
                false,
            )
            .unwrap();
            assert_eq!(provider_id, "custom");
            let patched = parse_toml_file(&config_path).unwrap();
            assert!(patched["model_providers"]["custom"]
                .as_table_like()
                .expect("custom provider table")
                .get("env_key")
                .is_none());

            restore_codex_config(
                &config_path,
                Some(&backup),
                &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
            )
            .unwrap();
            let restored = parse_toml_file(&config_path).unwrap();
            assert_eq!(
                restored["model_providers"]["custom"]["env_key"].as_str(),
                Some("OPENAI_API_KEY")
            );
        }
    }

    #[test]
    fn codex_takeover_with_auth_preservation_removes_provider_env_key() {
        // Same rule on the preservation branch, where the credential is the
        // provider bearer token instead of `auth.json`.
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://old.example.com/v1"
env_key = "OPENAI_API_KEY"
"#,
        )
        .unwrap();

        patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            true,
            GatewayProxyMode::Single,
            true,
            false,
        )
        .unwrap();
        let patched = parse_toml_file(&config_path).unwrap();
        let provider = patched["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table");
        assert!(provider.get("env_key").is_none());
        assert_eq!(
            provider
                .get("experimental_bearer_token")
                .and_then(|item| item.as_str()),
            Some(GATEWAY_API_KEY)
        );
    }

    #[test]
    fn codex_restore_removes_provider_created_when_backup_lacked_provider_table() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
[mcp_servers.keep]
command = "node"
"#,
        )
        .unwrap();
        let backup = fs::read_to_string(&config_path).unwrap();

        let provider_id = patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            false,
            GatewayProxyMode::Single,
            true,
            false,
        )
        .unwrap();
        assert_eq!(provider_id, "custom");
        let patched = parse_toml_file(&config_path).unwrap();
        assert_eq!(patched["model_provider"].as_str(), Some("custom"));
        assert_eq!(
            patched["model_providers"]["custom"]["base_url"].as_str(),
            Some("http://127.0.0.1:37123/openai/v1")
        );

        restore_codex_config(
            &config_path,
            Some(&backup),
            &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
        )
        .unwrap();
        let restored = parse_toml_file(&config_path).unwrap();
        assert!(restored.as_table().get("model_provider").is_none());
        assert!(restored.as_table().get("model_providers").is_none());
        assert_eq!(
            restored["mcp_servers"]["keep"]["command"].as_str(),
            Some("node")
        );
    }

    #[test]
    fn codex_restore_without_backup_removes_created_gateway_provider() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");

        let provider_id = patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            false,
            GatewayProxyMode::Single,
            true,
            false,
        )
        .unwrap();
        assert_eq!(provider_id, "custom");

        restore_codex_config(&config_path, None, &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS).unwrap();
        let restored = parse_toml_file(&config_path).unwrap();
        assert!(restored.as_table().get("model_provider").is_none());
        assert!(restored.as_table().get("model_providers").is_none());
    }

    /// B8: the `[agents]` keys aggregate mode writes are an explicit allowlist.
    /// Everything else in that table (`enabled`, concurrency, …) belongs to the
    /// user and must survive the takeover byte-for-byte.
    #[test]
    fn aggregate_subagent_patch_writes_only_the_managed_agents_keys() {
        use crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults;

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model = "gpt-5.6-luna"

[agents]
enabled = true
max_concurrent_threads_per_session = 20
default_subagent_model = "gpt-5.6-terra"
"#,
        )
        .unwrap();

        patch_codex_agent_defaults(
            &config_path,
            &AggregateSubagentDefaults {
                model: Some("luna".to_string()),
                reasoning_effort: Some("xhigh".to_string()),
            },
        )
        .unwrap();

        let patched = parse_toml_file(&config_path).unwrap();
        let agents = patched["agents"].as_table().unwrap();
        assert_eq!(agents["default_subagent_model"].as_str(), Some("luna"));
        assert_eq!(
            agents["default_subagent_reasoning_effort"].as_str(),
            Some("xhigh")
        );
        // Untouched user settings.
        assert_eq!(agents["enabled"].as_bool(), Some(true));
        assert_eq!(
            agents["max_concurrent_threads_per_session"].as_integer(),
            Some(20)
        );
        // The top-level model is not part of this feature.
        assert_eq!(patched["model"].as_str(), Some("gpt-5.6-luna"));
    }

    /// B8: a key the takeover introduced is *removed* on restore, and a key the
    /// user already had comes back with its original value. Restoring direct
    /// mode must not leave the aggregate slug behind.
    #[test]
    fn aggregate_subagent_restore_replays_the_pre_takeover_values_per_key() {
        use crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults;

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        // The user had a subagent model but no effort key.
        write_text_file(
            &config_path,
            r#"
[agents]
enabled = true
default_subagent_model = "gpt-5.6-terra"
"#,
        )
        .unwrap();
        let backup = fs::read_to_string(&config_path).unwrap();
        let backup_document = parse_toml_document(&backup, "backup").unwrap();

        let managed = AggregateSubagentDefaults {
            model: Some("luna".to_string()),
            reasoning_effort: Some("xhigh".to_string()),
        };
        patch_codex_agent_defaults(&config_path, &managed).unwrap();

        let mut restored = parse_toml_file(&config_path).unwrap();
        restore_codex_agent_defaults(&mut restored, Some(&backup_document), &managed);
        remove_empty_toml_table(&mut restored, "agents");

        let agents = restored["agents"].as_table().unwrap();
        // Pre-existing key: original value back.
        assert_eq!(
            agents["default_subagent_model"].as_str(),
            Some("gpt-5.6-terra")
        );
        // Key the takeover introduced: gone, not blanked.
        assert!(agents.get("default_subagent_reasoning_effort").is_none());
        // Still nothing else disturbed.
        assert_eq!(agents["enabled"].as_bool(), Some(true));
    }

    /// A takeover that managed no `[agents]` key must leave the section exactly
    /// as it found it — this is the single/failover path.
    #[test]
    fn aggregate_subagent_restore_is_a_noop_when_nothing_was_managed() {
        use crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults;

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            "[agents]\ndefault_subagent_model = \"user-choice\"\n",
        )
        .unwrap();
        let backup = fs::read_to_string(&config_path).unwrap();
        let backup_document = parse_toml_document(&backup, "backup").unwrap();

        // Nothing managed → nothing written by the patch either.
        let empty = AggregateSubagentDefaults::default();
        patch_codex_agent_defaults(&config_path, &empty).unwrap();
        assert_eq!(fs::read_to_string(&config_path).unwrap(), backup);

        let mut restored = parse_toml_file(&config_path).unwrap();
        restore_codex_agent_defaults(&mut restored, Some(&backup_document), &empty);
        assert_eq!(
            restored["agents"]["default_subagent_model"].as_str(),
            Some("user-choice")
        );
    }

    /// Blank form values mean "leave the user's config alone", so clearing the
    /// fields cannot write an empty model name into `config.toml`.
    #[test]
    fn aggregate_subagent_defaults_normalize_blanks_away() {
        use crate::coding::proxy_gateway::cli_proxy::manifest::AggregateSubagentDefaults;

        let normalized = AggregateSubagentDefaults {
            model: Some("  ".to_string()),
            reasoning_effort: Some("  xhigh  ".to_string()),
        }
        .normalized();
        assert_eq!(normalized.model, None);
        assert_eq!(normalized.reasoning_effort.as_deref(), Some("xhigh"));
        assert!(normalized.manages("default_subagent_reasoning_effort"));
        assert!(!normalized.manages("default_subagent_model"));
        assert!(!normalized.manages("enabled"));
    }

    #[test]
    fn codex_takeover_clears_legacy_gateway_provider_table() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        write_text_file(
            &config_path,
            r#"
model_provider = "ai-toolbox-gateway"

[model_providers.custom]
name = "Custom"
base_url = "https://old.example.com/v1"

[model_providers.ai-toolbox-gateway]
name = "AI Toolbox Gateway"
base_url = "http://127.0.0.1:9999/openai/v1"
"#,
        )
        .unwrap();
        let backup = fs::read_to_string(&config_path).unwrap();

        let provider_id = patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            false,
            GatewayProxyMode::Single,
            true,
            false,
        )
        .unwrap();
        assert_eq!(provider_id, "custom");
        let patched = parse_toml_file(&config_path).unwrap();
        assert_eq!(patched["model_provider"].as_str(), Some("custom"));
        assert!(patched["model_providers"]
            .get(GATEWAY_PROVIDER_ID)
            .is_none());
        assert_eq!(
            patched["model_providers"]["custom"]["base_url"].as_str(),
            Some("http://127.0.0.1:37123/openai/v1")
        );

        restore_codex_config(
            &config_path,
            Some(&backup),
            &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
        )
        .unwrap();
        let restored = parse_toml_file(&config_path).unwrap();
        assert_eq!(restored["model_provider"].as_str(), Some("custom"));
        assert!(restored["model_providers"]
            .get(GATEWAY_PROVIDER_ID)
            .is_none());
        assert_eq!(
            restored["model_providers"]["custom"]["base_url"].as_str(),
            Some("https://old.example.com/v1")
        );
    }

    #[test]
    fn codex_takeover_with_auth_preservation_writes_config_token_and_keeps_auth() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let auth_path = dir.path().join("auth.json");
        write_json_file(
            &auth_path,
            &json!({
                "auth_mode": "chatgpt",
                "tokens": {"access_token": "official-access"},
                "last_refresh": "2026-06-14T00:00:00Z"
            }),
        )
        .unwrap();
        let original_auth = read_json_file(&auth_path).unwrap();

        let provider_id = patch_codex_config(
            &config_path,
            "http://127.0.0.1:37123/openai/v1",
            true,
            GatewayProxyMode::Single,
            true,
            false,
        )
        .unwrap();
        assert_eq!(provider_id, "custom");
        patch_codex_auth(&auth_path, true, None).unwrap();

        let patched_config = parse_toml_file(&config_path).unwrap();
        assert_eq!(patched_config["model_provider"].as_str(), Some("custom"));
        assert_eq!(
            patched_config["model_providers"]["custom"]["experimental_bearer_token"].as_str(),
            Some(GATEWAY_API_KEY)
        );

        let patched_auth = read_json_file(&auth_path).unwrap();
        assert_eq!(patched_auth, original_auth);
    }

    #[test]
    fn codex_takeover_with_auth_preservation_restores_previous_gateway_auth() {
        let dir = tempfile::tempdir().unwrap();
        let auth_path = dir.path().join("auth.json");
        write_json_file(
            &auth_path,
            &json!({
                "OPENAI_API_KEY": GATEWAY_API_KEY,
                "auth_mode": "apikey",
                "tokens": {"access_token": "official-access"}
            }),
        )
        .unwrap();
        let backup = serde_json::to_string_pretty(&json!({
            "auth_mode": "chatgpt",
            "tokens": {"access_token": "official-access"}
        }))
        .unwrap();

        patch_codex_auth(&auth_path, true, Some(&backup)).unwrap();

        let patched_auth = read_json_file(&auth_path).unwrap();
        assert_eq!(patched_auth.get("OPENAI_API_KEY"), None);
        assert_eq!(
            patched_auth.get("auth_mode").and_then(Value::as_str),
            Some("chatgpt")
        );
        assert_eq!(
            patched_auth
                .pointer("/tokens/access_token")
                .and_then(Value::as_str),
            Some("official-access")
        );
    }

    #[test]
    fn codex_auth_restore_preserves_runtime_owned_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let auth_path = dir.path().join("auth.json");
        write_json_file(
            &auth_path,
            &json!({
                "OPENAI_API_KEY": "old",
                "auth_mode": "apikey",
                "tokens": {"access": "keep"}
            }),
        )
        .unwrap();
        let backup = fs::read_to_string(&auth_path).unwrap();

        patch_codex_auth(&auth_path, false, None).unwrap();
        let patched = read_json_file(&auth_path).unwrap();
        assert_eq!(
            patched.get("OPENAI_API_KEY").and_then(Value::as_str),
            Some(GATEWAY_API_KEY)
        );
        assert_eq!(
            patched.pointer("/tokens/access").and_then(Value::as_str),
            Some("keep")
        );

        restore_codex_auth(&auth_path, Some(&backup)).unwrap();
        let restored = read_json_file(&auth_path).unwrap();
        assert_eq!(
            restored.get("OPENAI_API_KEY").and_then(Value::as_str),
            Some("old")
        );
        assert_eq!(
            restored.pointer("/tokens/access").and_then(Value::as_str),
            Some("keep")
        );
    }

    #[test]
    fn gemini_takeover_and_restore_keep_unmanaged_env_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let env_path = dir.path().join(".env");
        let settings_path = dir.path().join("settings.json");
        write_text_file(
            &env_path,
            "OTHER=1\nGEMINI_API_KEY=old\nGOOGLE_GEMINI_BASE_URL=https://old.example.com/v1beta\n",
        )
        .unwrap();
        write_json_file(
            &settings_path,
            &json!({
                "security": {"auth": {"selectedType": "oauth-personal"}},
                "ui": {"theme": "dark"}
            }),
        )
        .unwrap();
        let env_backup = fs::read_to_string(&env_path).unwrap();
        let settings_backup = fs::read_to_string(&settings_path).unwrap();

        patch_gemini_env(&env_path, "http://127.0.0.1:37123/gemini/v1beta").unwrap();
        patch_gemini_settings(&settings_path).unwrap();
        let patched_env = fs::read_to_string(&env_path).unwrap();
        assert!(patched_env.contains("OTHER=1"));
        assert!(patched_env.contains("GEMINI_API_KEY=ai-toolbox-gateway"));
        assert!(patched_env.contains("GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:37123/gemini/v1beta"));
        let patched_settings = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched_settings
                .pointer("/security/auth/selectedType")
                .and_then(Value::as_str),
            Some("gemini-api-key")
        );
        assert_eq!(
            patched_settings
                .pointer("/ui/theme")
                .and_then(Value::as_str),
            Some("dark")
        );

        restore_gemini_env(&env_path, Some(&env_backup)).unwrap();
        restore_gemini_settings(&settings_path, Some(&settings_backup)).unwrap();
        let restored_env = fs::read_to_string(&env_path).unwrap();
        assert!(restored_env.contains("OTHER=1"));
        assert!(restored_env.contains("GEMINI_API_KEY=old"));
        assert!(restored_env.contains("GOOGLE_GEMINI_BASE_URL=https://old.example.com/v1beta"));
        let restored_settings = read_json_file(&settings_path).unwrap();
        assert_eq!(
            restored_settings
                .pointer("/security/auth/selectedType")
                .and_then(Value::as_str),
            Some("oauth-personal")
        );
    }

    #[test]
    fn restore_availability_requires_backups_for_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let manifest = CliProxyManifest {
            schema_version: 1,
            managed_by: "ai-toolbox-proxy-gateway".to_string(),
            cli_key: GatewayCliKey::Claude,
            enabled: true,
            mode: GatewayProxyMode::Single,
            primary_provider_id: "provider-1".to_string(),
            base_origin: "http://127.0.0.1:37123".to_string(),
            created_at: "2026-05-17T00:00:00Z".to_string(),
            updated_at: "2026-05-17T00:00:00Z".to_string(),
            aggregate: None,
            files: vec![CliProxyManifestFile {
                kind: CLAUDE_SETTINGS_KIND.to_string(),
                path: "settings.json".to_string(),
                existed: true,
                backup_rel_path: format!("{CLAUDE_SETTINGS_KIND}.bak"),
                backup_sha256: None,
                backup_size: None,
                managed_fields: Vec::new(),
            }],
        };

        assert!(!manifest_restore_available(
            &paths,
            GatewayCliKey::Claude,
            &manifest
        ));
        fs::create_dir_all(paths.backup_dir(GatewayCliKey::Claude)).unwrap();
        fs::write(
            paths
                .backup_dir(GatewayCliKey::Claude)
                .join(format!("{CLAUDE_SETTINGS_KIND}.bak")),
            "{}",
        )
        .unwrap();
        assert!(manifest_restore_available(
            &paths,
            GatewayCliKey::Claude,
            &manifest
        ));
    }

    #[test]
    fn manifest_mode_state_machine_round_trip_restores_direct_config() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path().join("app-data"));
        let settings_path = dir.path().join("runtime").join("settings.json");
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "https://original.example.com"}}),
        )
        .unwrap();
        let mut targets = CliProxyTargets {
            runtime_root: dir.path().join("runtime"),
            is_wsl_direct: false,
            files: vec![CliProxyTarget {
                kind: CLAUDE_SETTINGS_KIND,
                path: settings_path.clone(),
                managed_fields: static_managed_fields(&CLAUDE_MANAGED_FIELDS),
            }],
        };
        let primary_provider = claude_test_provider(
            Some("provider-default"),
            Some("provider-haiku"),
            Some("provider-sonnet"),
            Some("provider-opus"),
        );

        let single_manifest = prepare_manifest(
            &paths,
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123",
            &targets,
            GatewayProxyMode::Single,
            "provider-1",
        )
        .unwrap();
        let db = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        crate::host::async_runtime::block_on(apply_gateway_config(
            &db,
            GatewayCliKey::Claude,
            &mut targets,
            "http://127.0.0.1:37123",
            Some(&primary_provider),
            GatewayProxyMode::Single,
            None,
            None,
            false,
            &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
        ))
        .unwrap();
        write_manifest(&paths, GatewayCliKey::Claude, &single_manifest).unwrap();

        let engaged = read_manifest(&paths, GatewayCliKey::Claude)
            .unwrap()
            .unwrap();
        assert!(engaged.enabled);
        assert_eq!(engaged.mode, GatewayProxyMode::Single);
        assert_eq!(engaged.primary_provider_id, "provider-1");

        let mut failover_manifest = engaged.clone();
        failover_manifest.mode = GatewayProxyMode::Failover;
        write_manifest(&paths, GatewayCliKey::Claude, &failover_manifest).unwrap();
        let failover = read_manifest(&paths, GatewayCliKey::Claude)
            .unwrap()
            .unwrap();
        assert_eq!(failover.mode, GatewayProxyMode::Failover);
        assert_eq!(failover.primary_provider_id, "provider-1");

        let mut single_again_manifest = failover.clone();
        single_again_manifest.mode = GatewayProxyMode::Single;
        write_manifest(&paths, GatewayCliKey::Claude, &single_again_manifest).unwrap();
        let single_again = read_manifest(&paths, GatewayCliKey::Claude)
            .unwrap()
            .unwrap();
        assert_eq!(single_again.mode, GatewayProxyMode::Single);

        restore_gateway_config(GatewayCliKey::Claude, &paths, &targets, &single_again).unwrap();
        let mut restored_manifest = single_again;
        restored_manifest.enabled = false;
        write_manifest(&paths, GatewayCliKey::Claude, &restored_manifest).unwrap();

        let restored = read_json_file(&settings_path).unwrap();
        assert_eq!(
            restored
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str),
            Some("https://original.example.com")
        );
        let final_manifest = read_manifest(&paths, GatewayCliKey::Claude)
            .unwrap()
            .unwrap();
        assert!(!final_manifest.enabled);
        assert_eq!(final_manifest.mode, GatewayProxyMode::Single);
        assert_eq!(final_manifest.primary_provider_id, "provider-1");
    }

    #[test]
    fn reengage_reuses_the_first_pre_aggregate_catalog_snapshot() {
        use crate::coding::proxy_gateway::aggregate_naming::AggregateNamingMode;

        let manifest = CliProxyManifest::new(
            GatewayCliKey::Codex,
            "http://127.0.0.1:37123".to_string(),
            "2026-05-17T00:00:00Z".to_string(),
            GatewayProxyMode::Single,
            "provider-1".to_string(),
        );
        assert!(reused_pre_aggregate_catalog(Some(&manifest)).is_none());

        let snapshot = PreAggregateCodexCatalog {
            pointer: Some("external.json".to_string()),
            file_content: None,
        };
        let aggregate = manifest
            .with_aggregate(
                vec!["provider-1".to_string()],
                ".".to_string(),
                BTreeMap::new(),
                AggregateNamingMode::SiteModel,
                false,
                Vec::new(),
            )
            .with_pre_aggregate_catalog(Some(snapshot.clone()));
        assert_eq!(
            reused_pre_aggregate_catalog(Some(&aggregate)),
            Some(snapshot)
        );

        // A legacy aggregate manifest predates the snapshot and must stay
        // snapshot-less instead of freezing the aggregate catalog.
        let legacy = aggregate.with_pre_aggregate_catalog(None);
        assert!(reused_pre_aggregate_catalog(Some(&legacy)).is_none());
    }

    #[test]
    fn pre_aggregate_catalog_snapshot_survives_manifest_round_trip() {
        use crate::coding::proxy_gateway::aggregate_naming::AggregateNamingMode;

        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let snapshot = PreAggregateCodexCatalog {
            pointer: Some("ai-toolbox-codex-model-catalog.json".to_string()),
            file_content: Some("{\"models\":[]}".to_string()),
        };
        let manifest = CliProxyManifest::new(
            GatewayCliKey::Codex,
            "http://127.0.0.1:37123".to_string(),
            "2026-05-17T00:00:00Z".to_string(),
            GatewayProxyMode::Single,
            "provider-1".to_string(),
        )
        .with_aggregate(
            vec!["provider-1".to_string()],
            ".".to_string(),
            BTreeMap::new(),
            AggregateNamingMode::SiteModel,
            false,
            Vec::new(),
        )
        .with_pre_aggregate_catalog(Some(snapshot.clone()));

        write_manifest(&paths, GatewayCliKey::Codex, &manifest).unwrap();
        let restored = read_manifest(&paths, GatewayCliKey::Codex)
            .unwrap()
            .unwrap()
            .aggregate
            .unwrap()
            .pre_aggregate_catalog;

        assert_eq!(restored, Some(snapshot));
    }

    #[test]
    fn aggregate_leave_replays_the_snapshot_and_falls_back_without_one() {
        use crate::coding::codex::constants::AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME;

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let catalog_path = dir.path().join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        let snapshot = PreAggregateCodexCatalog {
            pointer: Some("external.json".to_string()),
            file_content: None,
        };
        fs::write(
            &config_path,
            format!("model_catalog_json = \"{AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME}\"\n"),
        )
        .unwrap();
        fs::write(&catalog_path, "{\"models\":[]}").unwrap();

        apply_codex_aggregate_catalog_leave(dir.path(), Some(&snapshot)).unwrap();
        let restored = fs::read_to_string(&config_path).unwrap();
        assert!(restored.contains("external.json"));
        assert!(!catalog_path.exists());

        // No snapshot: legacy behavior drops only our own pointer, keeps file.
        fs::write(
            &config_path,
            format!("model_catalog_json = \"{AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME}\"\n"),
        )
        .unwrap();
        fs::write(&catalog_path, "{\"models\":[]}").unwrap();
        apply_codex_aggregate_catalog_leave(dir.path(), None).unwrap();
        assert!(!fs::read_to_string(&config_path)
            .unwrap()
            .contains("model_catalog_json"));
        assert!(catalog_path.exists());
    }

    #[test]
    fn engage_single_refuses_to_leave_aggregate_mode() {
        use crate::coding::proxy_gateway::aggregate_naming::AggregateNamingMode;

        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let aggregate = CliProxyManifest::new(
            GatewayCliKey::Codex,
            "http://127.0.0.1:37123".to_string(),
            "2026-05-17T00:00:00Z".to_string(),
            GatewayProxyMode::Single,
            "provider-1".to_string(),
        )
        .with_aggregate(
            vec!["provider-1".to_string()],
            ".".to_string(),
            BTreeMap::new(),
            AggregateNamingMode::SiteModel,
            false,
            Vec::new(),
        );
        write_manifest(&paths, GatewayCliKey::Codex, &aggregate).unwrap();
        assert!(
            ensure_aggregate_takeover_can_engage_single(&paths, GatewayCliKey::Codex)
                .unwrap_err()
                .contains("aggregate")
        );

        let mut single = aggregate;
        single.mode = GatewayProxyMode::Single;
        single.aggregate = None;
        write_manifest(&paths, GatewayCliKey::Codex, &single).unwrap();
        assert!(ensure_aggregate_takeover_can_engage_single(&paths, GatewayCliKey::Codex).is_ok());

        let mut disabled_aggregate = single;
        disabled_aggregate.enabled = false;
        disabled_aggregate.mode = GatewayProxyMode::Aggregate;
        write_manifest(&paths, GatewayCliKey::Codex, &disabled_aggregate).unwrap();
        assert!(ensure_aggregate_takeover_can_engage_single(&paths, GatewayCliKey::Codex).is_ok());
    }

    #[test]
    fn old_manifest_without_mode_requires_reengage() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let manifest_path = paths.manifest_path(GatewayCliKey::Claude);
        write_text_file(
            &manifest_path,
            r#"{
  "schema_version": 1,
  "managed_by": "ai-toolbox-proxy-gateway",
  "cli_key": "claude",
  "enabled": true,
  "base_origin": "http://127.0.0.1:37123",
  "created_at": "2026-05-17T00:00:00Z",
  "updated_at": "2026-05-17T00:00:00Z",
  "files": []
}
"#,
        )
        .unwrap();

        let error = read_manifest(&paths, GatewayCliKey::Claude).unwrap_err();

        assert!(error.needs_reengage());
        assert!(error.to_string().contains("Click Gateway proxy"));
    }

    #[test]
    fn provider_switch_lock_tracks_enabled_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let mut manifest = CliProxyManifest::new(
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123".to_string(),
            "2026-05-17T00:00:00Z".to_string(),
            GatewayProxyMode::Single,
            "provider-1".to_string(),
        );

        assert!(!provider_switch_locked_by_manifest(
            &paths,
            GatewayCliKey::Claude
        ));

        write_manifest(&paths, GatewayCliKey::Claude, &manifest).unwrap();
        assert!(provider_switch_locked_by_manifest(
            &paths,
            GatewayCliKey::Claude
        ));

        manifest.enabled = false;
        write_manifest(&paths, GatewayCliKey::Claude, &manifest).unwrap();
        assert!(!provider_switch_locked_by_manifest(
            &paths,
            GatewayCliKey::Claude
        ));
    }

    #[test]
    fn wsl_gateway_mapping_targets_are_limited_to_gateway_managed_files() {
        assert_eq!(
            wsl_synced_gateway_target_for_mapping("claude-settings"),
            Some((GatewayCliKey::Claude, CLAUDE_SETTINGS_KIND))
        );
        assert_eq!(
            wsl_synced_gateway_target_for_mapping("codex-config"),
            Some((GatewayCliKey::Codex, CODEX_CONFIG_KIND))
        );
        assert_eq!(
            wsl_synced_gateway_target_for_mapping("geminicli-env"),
            Some((GatewayCliKey::Gemini, GEMINI_ENV_KIND))
        );
        assert_eq!(
            wsl_synced_gateway_target_for_mapping("geminicli-settings"),
            None
        );
        assert_eq!(wsl_synced_gateway_target_for_mapping("codex-auth"), None);
    }

    #[test]
    fn wsl_gateway_rewrite_updates_only_claude_gateway_base_url() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let manifest = test_manifest_with_file(
            GatewayCliKey::Claude,
            CLAUDE_SETTINGS_KIND,
            &CLAUDE_MANAGED_FIELDS,
        );
        write_manifest(&paths, GatewayCliKey::Claude, &manifest).unwrap();

        let content = json!({
            "env": {
                "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic",
                "ANTHROPIC_AUTH_TOKEN": "ai-toolbox-gateway",
                "OTHER_LOCAL": "http://127.0.0.1:9999"
            },
            "hooks": {
                "local": "http://127.0.0.1:8899/hook"
            }
        })
        .to_string();

        let rewritten = rewrite_wsl_synced_gateway_target_content(
            &paths,
            &test_proxy_gateway_settings("172.20.10.1"),
            GatewayCliKey::Claude,
            CLAUDE_SETTINGS_KIND,
            &content,
        )
        .unwrap()
        .unwrap();
        let rewritten_json = serde_json::from_str::<Value>(&rewritten).unwrap();

        assert_eq!(
            rewritten_json
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str),
            Some("http://172.20.10.1:37123/anthropic")
        );
        assert_eq!(
            rewritten_json
                .pointer("/env/OTHER_LOCAL")
                .and_then(Value::as_str),
            Some("http://127.0.0.1:9999")
        );
        assert_eq!(
            rewritten_json
                .pointer("/hooks/local")
                .and_then(Value::as_str),
            Some("http://127.0.0.1:8899/hook")
        );
    }

    #[test]
    fn wsl_gateway_rewrite_skips_claude_without_gateway_sentinel() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let manifest = test_manifest_with_file(
            GatewayCliKey::Claude,
            CLAUDE_SETTINGS_KIND,
            &CLAUDE_MANAGED_FIELDS,
        );
        write_manifest(&paths, GatewayCliKey::Claude, &manifest).unwrap();

        let content = json!({
            "env": {
                "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic",
                "ANTHROPIC_AUTH_TOKEN": "user-token"
            }
        })
        .to_string();

        let rewritten = rewrite_wsl_synced_gateway_target_content(
            &paths,
            &test_proxy_gateway_settings("172.20.10.1"),
            GatewayCliKey::Claude,
            CLAUDE_SETTINGS_KIND,
            &content,
        )
        .unwrap();

        assert!(rewritten.is_none());
    }

    #[test]
    fn wsl_gateway_rewrite_updates_active_codex_provider_base_url_only() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let managed = codex_config_managed_fields_for_provider("custom");
        let managed_refs: Vec<&str> = managed.iter().map(String::as_str).collect();
        let manifest =
            test_manifest_with_file(GatewayCliKey::Codex, CODEX_CONFIG_KIND, &managed_refs);
        write_manifest(&paths, GatewayCliKey::Codex, &manifest).unwrap();

        let content = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "http://127.0.0.1:37123/openai/v1"

[model_providers.local]
name = "Local service"
base_url = "http://127.0.0.1:9999/v1"
"#;

        let rewritten = rewrite_wsl_synced_gateway_target_content(
            &paths,
            &test_proxy_gateway_settings("172.20.10.1"),
            GatewayCliKey::Codex,
            CODEX_CONFIG_KIND,
            content,
        )
        .unwrap()
        .unwrap();
        let rewritten_document = parse_toml_document(&rewritten, "rewritten Codex config").unwrap();

        assert_eq!(
            rewritten_document["model_providers"]["custom"]["base_url"].as_str(),
            Some("http://172.20.10.1:37123/openai/v1")
        );
        assert_eq!(
            rewritten_document["model_providers"]["local"]["base_url"].as_str(),
            Some("http://127.0.0.1:9999/v1")
        );
    }

    #[test]
    fn resolve_kimi_takeover_provider_key_follows_default_model_provider() {
        let document = parse_toml_document(
            r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"
model = "k2"
"#,
            "Kimi config",
        )
        .unwrap();
        assert_eq!(resolve_kimi_takeover_provider_key(&document), "axonhub");
    }

    #[test]
    fn resolve_kimi_takeover_provider_key_accepts_inline_models_table() {
        // Inline `models = { ... }` tables must resolve like header tables.
        let document = parse_toml_document(
            "default_model = \"axonhub/k2\"\nmodels = { \"axonhub/k2\" = { provider = \"axonhub\" } }\n",
            "Kimi config",
        )
        .unwrap();
        assert_eq!(resolve_kimi_takeover_provider_key(&document), "axonhub");
    }

    #[test]
    fn resolve_kimi_takeover_provider_key_falls_back_to_managed_provider() {
        let missing_default = parse_toml_document(
            "[providers.\"managed:kimi-code\"]\ntype = \"kimi\"\n",
            "Kimi config",
        )
        .unwrap();
        assert_eq!(
            resolve_kimi_takeover_provider_key(&missing_default),
            DEFAULT_KIMI_PROVIDER_KEY
        );

        let missing_models =
            parse_toml_document("default_model = \"kimi-code/k3\"\n", "Kimi config").unwrap();
        assert_eq!(
            resolve_kimi_takeover_provider_key(&missing_models),
            DEFAULT_KIMI_PROVIDER_KEY
        );

        let missing_provider_field = parse_toml_document(
            "default_model = \"kimi-code/k3\"\n\n[models.\"kimi-code/k3\"]\nmodel = \"k3\"\n",
            "Kimi config",
        )
        .unwrap();
        assert_eq!(
            resolve_kimi_takeover_provider_key(&missing_provider_field),
            DEFAULT_KIMI_PROVIDER_KEY
        );
    }

    #[test]
    fn patch_kimi_config_rewrites_active_custom_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"
model = "k2"

[providers.axonhub]
type = "openai"
base_url = "https://axonhub.example.com/v1"
api_key = "real-key"

[providers.axonhub.env]
KIMI_CODE_CUSTOM_HEADERS = "x-trace: 1"

[providers."managed:kimi-code"]
type = "kimi"
base_url = "https://api.kimi.com/coding/v1"
"#,
        )
        .unwrap();

        let provider_key = patch_kimi_config(&path, "http://127.0.0.1:37123/kimi/v1").unwrap();
        assert_eq!(provider_key, "axonhub");

        let document = parse_toml_file(&path).unwrap();
        assert_eq!(
            document["providers"]["axonhub"]["base_url"].as_str(),
            Some("http://127.0.0.1:37123/kimi/v1")
        );
        assert_eq!(
            document["providers"]["axonhub"]["api_key"].as_str(),
            Some(GATEWAY_API_KEY)
        );
        assert_eq!(
            document["providers"]["axonhub"]["type"].as_str(),
            Some("openai")
        );
        // Unrelated provider tables and user fields stay untouched.
        assert_eq!(
            document["providers"]["axonhub"]["env"]["KIMI_CODE_CUSTOM_HEADERS"].as_str(),
            Some("x-trace: 1")
        );
        assert_eq!(
            document["providers"]["managed:kimi-code"]["base_url"].as_str(),
            Some("https://api.kimi.com/coding/v1")
        );
    }

    #[test]
    fn patch_kimi_config_without_active_chain_targets_managed_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[providers.\"managed:kimi-code\"]\ntype = \"kimi\"\nbase_url = \"https://api.kimi.com/coding/v1\"\n",
        )
        .unwrap();

        let provider_key = patch_kimi_config(&path, "http://127.0.0.1:37123/kimi/v1").unwrap();
        assert_eq!(provider_key, DEFAULT_KIMI_PROVIDER_KEY);

        let document = parse_toml_file(&path).unwrap();
        assert_eq!(
            document["providers"]["managed:kimi-code"]["base_url"].as_str(),
            Some("http://127.0.0.1:37123/kimi/v1")
        );
        assert_eq!(
            document["providers"]["managed:kimi-code"]["api_key"].as_str(),
            Some(GATEWAY_API_KEY)
        );
    }

    #[test]
    fn current_kimi_gateway_endpoint_follows_active_provider_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"

[providers.axonhub]
type = "openai"
base_url = "http://127.0.0.1:37123/kimi/v1"
api_key = "ai-toolbox-gateway"
"#,
        )
        .unwrap();
        assert_eq!(
            current_kimi_gateway_endpoint(&path).unwrap(),
            Some("http://127.0.0.1:37123/kimi/v1".to_string())
        );

        // Legacy false-green: managed provider holds gateway values but the
        // active model chain points at a direct custom provider.
        fs::write(
            &path,
            r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"

[providers.axonhub]
type = "openai"
base_url = "https://axonhub.example.com/v1"
api_key = "real-key"

[providers."managed:kimi-code"]
type = "openai"
base_url = "http://127.0.0.1:37123/kimi/v1"
api_key = "ai-toolbox-gateway"
"#,
        )
        .unwrap();
        assert_eq!(current_kimi_gateway_endpoint(&path).unwrap(), None);
    }

    #[test]
    fn kimi_patch_and_restore_round_trip_via_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"
model = "k2"

[providers.axonhub]
type = "openai"
base_url = "https://axonhub.example.com/v1"
api_key = "real-key"
"#;
        fs::write(&path, original).unwrap();

        patch_kimi_config(&path, "http://127.0.0.1:37123/kimi/v1").unwrap();
        assert_ne!(fs::read_to_string(&path).unwrap(), original);

        let managed = kimi_config_managed_fields_for_provider("axonhub");
        restore_kimi_config(&path, Some(original), &managed).unwrap();
        let restored =
            parse_toml_document(&fs::read_to_string(&path).unwrap(), "restored Kimi config")
                .unwrap();
        assert_eq!(
            restored["providers"]["axonhub"]["type"].as_str(),
            Some("openai")
        );
        assert_eq!(
            restored["providers"]["axonhub"]["base_url"].as_str(),
            Some("https://axonhub.example.com/v1")
        );
        assert_eq!(
            restored["providers"]["axonhub"]["api_key"].as_str(),
            Some("real-key")
        );
        assert_eq!(restored["default_model"].as_str(), Some("axonhub/k2"));
    }

    #[test]
    fn kimi_restore_is_field_level_and_keeps_unmanaged_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"
model = "k2"

[providers.axonhub]
type = "openai"
base_url = "https://axonhub.example.com/v1"
api_key = "real-key"
"#;
        fs::write(&path, original).unwrap();
        patch_kimi_config(&path, "http://127.0.0.1:37123/kimi/v1").unwrap();

        // User edits unrelated parts of config.toml during the takeover window.
        let drifted = fs::read_to_string(&path).unwrap()
            + "\n[providers.axonhub.env]\nKIMI_CODE_CUSTOM_HEADERS = \"x-trace: 1\"\n\n[mcp_servers.docs]\ncommand = \"docs-mcp\"\n";
        fs::write(&path, drifted).unwrap();

        let managed = kimi_config_managed_fields_for_provider("axonhub");
        restore_kimi_config(&path, Some(original), &managed).unwrap();

        let restored =
            parse_toml_document(&fs::read_to_string(&path).unwrap(), "restored Kimi config")
                .unwrap();
        assert_eq!(
            restored["providers"]["axonhub"]["base_url"].as_str(),
            Some("https://axonhub.example.com/v1")
        );
        assert_eq!(
            restored["providers"]["axonhub"]["api_key"].as_str(),
            Some("real-key")
        );
        // Unmanaged edits made during the takeover window survive the restore.
        assert_eq!(
            restored["providers"]["axonhub"]["env"]["KIMI_CODE_CUSTOM_HEADERS"].as_str(),
            Some("x-trace: 1")
        );
        assert_eq!(
            restored["mcp_servers"]["docs"]["command"].as_str(),
            Some("docs-mcp")
        );
    }

    #[test]
    fn kimi_restore_without_backup_clears_managed_fields_only() {
        // Missing backup (e.g. manifest without the file entry) must not blank
        // the whole config: only the managed fields are cleared.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"
model = "k2"

[providers.axonhub]
type = "openai"
base_url = "https://axonhub.example.com/v1"
api_key = "real-key"
"#;
        fs::write(&path, original).unwrap();
        patch_kimi_config(&path, "http://127.0.0.1:37123/kimi/v1").unwrap();

        let managed = kimi_config_managed_fields_for_provider("axonhub");
        restore_kimi_config(&path, None, &managed).unwrap();

        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("default_model"));
        assert!(content.contains("[models.\"axonhub/k2\"]"));
        let restored = parse_toml_document(&content, "restored Kimi config").unwrap();
        // The provider table only carried managed fields, so it is dropped
        // entirely instead of being left hollow or blanked by a full-file
        // overwrite.
        assert!(restored.get("providers").is_none());
    }

    #[test]
    fn kimi_restore_drops_gateway_created_provider_table() {
        // Backup has no [providers.axonhub]: the patch created the table, so
        // restore removes it once the managed fields are cleared.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"
model = "k2"
"#;
        fs::write(&path, original).unwrap();
        patch_kimi_config(&path, "http://127.0.0.1:37123/kimi/v1").unwrap();

        let managed = kimi_config_managed_fields_for_provider("axonhub");
        restore_kimi_config(&path, Some(original), &managed).unwrap();

        let restored =
            parse_toml_document(&fs::read_to_string(&path).unwrap(), "restored Kimi config")
                .unwrap();
        assert!(restored.get("providers").is_none());
        assert_eq!(restored["default_model"].as_str(), Some("axonhub/k2"));
        assert_eq!(
            restored["models"]["axonhub/k2"]["provider"].as_str(),
            Some("axonhub")
        );
    }

    #[test]
    fn wsl_gateway_rewrite_updates_active_kimi_provider_base_url_only() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let managed = kimi_config_managed_fields_for_provider("axonhub");
        let managed_refs: Vec<&str> = managed.iter().map(String::as_str).collect();
        let manifest =
            test_manifest_with_file(GatewayCliKey::Kimi, KIMI_CONFIG_KIND, &managed_refs);
        write_manifest(&paths, GatewayCliKey::Kimi, &manifest).unwrap();

        let content = r#"
default_model = "axonhub/k2"

[models."axonhub/k2"]
provider = "axonhub"
model = "k2"

[providers.axonhub]
type = "openai"
base_url = "http://127.0.0.1:37123/kimi/v1"
api_key = "ai-toolbox-gateway"

[providers.local]
type = "openai"
base_url = "http://127.0.0.1:9999/v1"
"#;

        let rewritten = rewrite_wsl_synced_gateway_target_content(
            &paths,
            &test_proxy_gateway_settings("172.20.10.1"),
            GatewayCliKey::Kimi,
            KIMI_CONFIG_KIND,
            content,
        )
        .unwrap()
        .unwrap();
        let rewritten_document = parse_toml_document(&rewritten, "rewritten Kimi config").unwrap();

        assert_eq!(
            rewritten_document["providers"]["axonhub"]["base_url"].as_str(),
            Some("http://172.20.10.1:37123/kimi/v1")
        );
        assert_eq!(
            rewritten_document["providers"]["local"]["base_url"].as_str(),
            Some("http://127.0.0.1:9999/v1")
        );
    }

    #[test]
    fn wsl_gateway_rewrite_updates_gemini_gateway_env_only() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let manifest = test_manifest_with_file(
            GatewayCliKey::Gemini,
            GEMINI_ENV_KIND,
            &GEMINI_MANAGED_ENV_KEYS,
        );
        write_manifest(&paths, GatewayCliKey::Gemini, &manifest).unwrap();

        let content = "OTHER=http://127.0.0.1:9999\nGEMINI_API_KEY=ai-toolbox-gateway\nGOOGLE_GEMINI_BASE_URL=http://127.0.0.1:37123/gemini/v1beta\n";

        let rewritten = rewrite_wsl_synced_gateway_target_content(
            &paths,
            &test_proxy_gateway_settings("172.20.10.1"),
            GatewayCliKey::Gemini,
            GEMINI_ENV_KIND,
            content,
        )
        .unwrap()
        .unwrap();
        let rewritten_env = parse_env_content(&rewritten);

        assert_eq!(
            rewritten_env
                .get("GOOGLE_GEMINI_BASE_URL")
                .map(String::as_str),
            Some("http://172.20.10.1:37123/gemini/v1beta")
        );
        assert_eq!(
            rewritten_env.get("OTHER").map(String::as_str),
            Some("http://127.0.0.1:9999")
        );
    }

    #[test]
    fn retakeover_reuses_original_backup_instead_of_backing_up_gateway_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path().join("app-data"));
        let settings_path = dir.path().join("runtime").join("settings.json");
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "https://original.example.com"}}),
        )
        .unwrap();
        let targets = CliProxyTargets {
            runtime_root: dir.path().join("runtime"),
            is_wsl_direct: false,
            files: vec![CliProxyTarget {
                kind: CLAUDE_SETTINGS_KIND,
                path: settings_path.clone(),
                managed_fields: static_managed_fields(&CLAUDE_MANAGED_FIELDS),
            }],
        };

        let first_manifest = prepare_manifest(
            &paths,
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123",
            &targets,
            GatewayProxyMode::Single,
            "provider-1",
        )
        .unwrap();
        write_manifest(&paths, GatewayCliKey::Claude, &first_manifest).unwrap();
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic"}}),
        )
        .unwrap();

        let second_manifest = prepare_manifest(
            &paths,
            GatewayCliKey::Claude,
            "http://127.0.0.1:37124",
            &targets,
            GatewayProxyMode::Single,
            "provider-1",
        )
        .unwrap();
        let backup = backup_content(
            &paths,
            GatewayCliKey::Claude,
            &second_manifest,
            CLAUDE_SETTINGS_KIND,
        )
        .unwrap()
        .unwrap();
        let backup_json = serde_json::from_str::<Value>(&backup).unwrap();

        assert_eq!(
            backup_json
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str),
            Some("https://original.example.com")
        );
        assert_eq!(second_manifest.files.len(), 1);
    }

    #[test]
    fn successful_restore_clears_backup_so_next_engage_rebacks_current_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path().join("app-data"));
        let settings_path = dir.path().join("runtime").join("settings.json");
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "https://original.example.com", "ANTHROPIC_API_KEY": "old-key"}}),
        )
        .unwrap();
        let targets = CliProxyTargets {
            runtime_root: dir.path().join("runtime"),
            is_wsl_direct: false,
            files: vec![CliProxyTarget {
                kind: CLAUDE_SETTINGS_KIND,
                path: settings_path.clone(),
                managed_fields: static_managed_fields(&CLAUDE_MANAGED_FIELDS),
            }],
        };

        let first_manifest = prepare_manifest(
            &paths,
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123",
            &targets,
            GatewayProxyMode::Single,
            "provider-1",
        )
        .unwrap();
        write_manifest(&paths, GatewayCliKey::Claude, &first_manifest).unwrap();
        let backup_path = paths
            .backup_dir(GatewayCliKey::Claude)
            .join(format!("{CLAUDE_SETTINGS_KIND}.bak"));
        assert!(backup_path.exists(), "first engage must create .bak");

        // Successful restore must delete the snapshot and disable the manifest so later
        // engages re-backup the post-direct runtime files.
        clear_gateway_backups(&paths, GatewayCliKey::Claude, &first_manifest);
        assert!(
            !backup_path.exists(),
            "successful restore must remove .bak snapshots"
        );
        let mut restored_manifest = first_manifest;
        restored_manifest.enabled = false;
        restored_manifest.updated_at = chrono::Utc::now().to_rfc3339();
        write_manifest(&paths, GatewayCliKey::Claude, &restored_manifest).unwrap();

        // User edits runtime after direct restore, then re-engages.
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "https://updated.example.com", "ANTHROPIC_API_KEY": "new-key"}}),
        )
        .unwrap();
        let second_manifest = prepare_manifest(
            &paths,
            GatewayCliKey::Claude,
            "http://127.0.0.1:37124",
            &targets,
            GatewayProxyMode::Single,
            "provider-1",
        )
        .unwrap();
        let backup = backup_content(
            &paths,
            GatewayCliKey::Claude,
            &second_manifest,
            CLAUDE_SETTINGS_KIND,
        )
        .unwrap()
        .unwrap();
        let backup_json = serde_json::from_str::<Value>(&backup).unwrap();
        assert_eq!(
            backup_json
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str),
            Some("https://updated.example.com"),
            "re-engage after restore must back up the current post-direct runtime"
        );
        assert_eq!(
            backup_json
                .pointer("/env/ANTHROPIC_API_KEY")
                .and_then(Value::as_str),
            Some("new-key")
        );
    }

    #[test]
    fn retry_after_patch_failure_without_manifest_does_not_overwrite_original_backup() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path().join("app-data"));
        let settings_path = dir.path().join("runtime").join("settings.json");
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "https://original.example.com"}}),
        )
        .unwrap();
        let targets = CliProxyTargets {
            runtime_root: dir.path().join("runtime"),
            is_wsl_direct: false,
            files: vec![CliProxyTarget {
                kind: CLAUDE_SETTINGS_KIND,
                path: settings_path.clone(),
                managed_fields: static_managed_fields(&CLAUDE_MANAGED_FIELDS),
            }],
        };

        // First engage prepares backup but never lands an enabled manifest (apply failed).
        let _ = prepare_manifest(
            &paths,
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123",
            &targets,
            GatewayProxyMode::Single,
            "provider-1",
        )
        .unwrap();
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic"}}),
        )
        .unwrap();

        let retry_manifest = prepare_manifest(
            &paths,
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123",
            &targets,
            GatewayProxyMode::Single,
            "provider-1",
        )
        .unwrap();
        let backup = backup_content(
            &paths,
            GatewayCliKey::Claude,
            &retry_manifest,
            CLAUDE_SETTINGS_KIND,
        )
        .unwrap()
        .unwrap();
        let backup_json = serde_json::from_str::<Value>(&backup).unwrap();

        assert_eq!(
            backup_json
                .pointer("/env/ANTHROPIC_BASE_URL")
                .and_then(Value::as_str),
            Some("https://original.example.com"),
            "retry must keep the pre-patch original backup"
        );
    }

    #[test]
    fn gateway_endpoints_are_cli_specific() {
        assert_eq!(
            cli_gateway_endpoint(GatewayCliKey::Claude, "http://127.0.0.1:37123/"),
            "http://127.0.0.1:37123/anthropic"
        );
        assert_eq!(
            cli_gateway_endpoint(GatewayCliKey::Codex, "http://127.0.0.1:37123"),
            "http://127.0.0.1:37123/openai/v1"
        );
        assert_eq!(
            cli_gateway_endpoint(GatewayCliKey::Gemini, "http://127.0.0.1:37123"),
            "http://127.0.0.1:37123/gemini/v1beta"
        );
    }

    #[test]
    fn replace_origin_host_swaps_loopback_to_lan_ip() {
        assert_eq!(
            replace_origin_host("http://127.0.0.1:37123", "192.168.1.20"),
            "http://192.168.1.20:37123"
        );
    }

    #[test]
    fn replace_origin_host_preserves_scheme_and_port() {
        assert_eq!(
            replace_origin_host("https://localhost:38443", "192.0.2.8"),
            "https://192.0.2.8:38443"
        );
    }

    #[test]
    fn replace_origin_host_returns_original_when_no_port() {
        assert_eq!(
            replace_origin_host("http://127.0.0.1", "192.168.1.20"),
            "http://127.0.0.1"
        );
    }

    #[test]
    fn resolve_effective_base_origin_uses_wsl_host_when_wsl_direct() {
        assert_eq!(
            resolve_effective_base_origin("http://127.0.0.1:37123", true, " 192.168.1.20 "),
            "http://192.168.1.20:37123"
        );
    }

    #[test]
    fn resolve_effective_base_origin_ignores_wsl_host_when_not_wsl_direct() {
        assert_eq!(
            resolve_effective_base_origin("http://127.0.0.1:37123", false, "192.168.1.20"),
            "http://127.0.0.1:37123"
        );
    }

    #[test]
    fn resolve_effective_base_origin_ignores_empty_wsl_host() {
        assert_eq!(
            resolve_effective_base_origin("http://127.0.0.1:37123", true, " "),
            "http://127.0.0.1:37123"
        );
    }

    #[test]
    fn restore_env_content_removes_gateway_env_when_backup_has_no_managed_values() {
        let restored = restore_env_content(
            "OTHER=1\nGEMINI_API_KEY=ai-toolbox-gateway\nGOOGLE_GEMINI_BASE_URL=http://127.0.0.1:37123/gemini/v1beta\n",
            &BTreeMap::new(),
        );

        assert_eq!(restored, "OTHER=1\n");
    }

    #[test]
    fn stop_preflight_blocks_enabled_manifest_even_when_restore_backup_is_missing() {
        let status = build_status(
            GatewayCliKey::Claude,
            GatewayCliTakeoverState::RestoreUnavailable,
            GatewayCliStatusDot::Red,
            true,
            false,
            Some("http://127.0.0.1:37123".to_string()),
            Some("runtime".to_string()),
            Vec::new(),
            Some("backup missing".to_string()),
        );

        assert!(blocks_gateway_stop(&status));
    }

    #[test]
    fn stop_preflight_does_not_block_direct_cli() {
        let status = build_status(
            GatewayCliKey::Claude,
            GatewayCliTakeoverState::Direct,
            GatewayCliStatusDot::Gray,
            true,
            false,
            Some("http://127.0.0.1:37123".to_string()),
            Some("runtime".to_string()),
            Vec::new(),
            None,
        );

        assert!(!blocks_gateway_stop(&status));
    }

    #[test]
    fn has_active_takeover_follows_manifest_enabled_flag() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        assert!(!has_active_takeover(&paths));

        let mut manifest = CliProxyManifest::new(
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123".to_string(),
            "2026-05-17T00:00:00Z".to_string(),
            GatewayProxyMode::Single,
            "provider-1".to_string(),
        );
        write_manifest(&paths, GatewayCliKey::Claude, &manifest).unwrap();
        assert!(has_active_takeover(&paths));

        manifest.enabled = false;
        write_manifest(&paths, GatewayCliKey::Claude, &manifest).unwrap();
        assert!(!has_active_takeover(&paths));
    }

    #[test]
    fn stop_preflight_blocks_no_provider_only_when_cli_is_still_taken_over() {
        let taken_over_status = build_status(
            GatewayCliKey::Claude,
            GatewayCliTakeoverState::NoProxyProvider,
            GatewayCliStatusDot::Orange,
            false,
            true,
            Some("http://127.0.0.1:37123".to_string()),
            Some("runtime".to_string()),
            Vec::new(),
            Some(NO_PROXYABLE_PROVIDER_MESSAGE.to_string()),
        );
        let direct_status = build_status(
            GatewayCliKey::Claude,
            GatewayCliTakeoverState::NoProxyProvider,
            GatewayCliStatusDot::Orange,
            false,
            false,
            Some("http://127.0.0.1:37123".to_string()),
            Some("runtime".to_string()),
            Vec::new(),
            Some(NO_PROXYABLE_PROVIDER_MESSAGE.to_string()),
        );

        assert!(blocks_gateway_stop(&taken_over_status));
        assert!(!blocks_gateway_stop(&direct_status));
    }

    #[test]
    fn stop_preflight_blocks_error_status_when_restore_is_available() {
        let status = build_status(
            GatewayCliKey::Claude,
            GatewayCliTakeoverState::Error,
            GatewayCliStatusDot::Red,
            false,
            true,
            Some("http://127.0.0.1:37123".to_string()),
            Some("runtime".to_string()),
            Vec::new(),
            Some("provider parse failed".to_string()),
        );

        assert!(blocks_gateway_stop(&status));
    }

    #[test]
    fn grok_takeover_round_trip_preserves_unknown_toml_fields() {
        let directory = tempfile::tempdir().expect("temp dir");
        let config_path = directory.path().join("config.toml");
        let backup = r#"
[models]
default = "user-model"
fallback = "fallback-model"

[model.user-model]
model = "upstream-user-model"
base_url = "https://api.example.com/v1"
api_backend = "responses"

[mcp_servers.filesystem]
command = "npx"

[custom]
keep = true
"#;
        fs::write(&config_path, backup).expect("write fixture");

        patch_grok_config(&config_path, "http://127.0.0.1:37123/grok/v1")
            .expect("patch Grok config");
        let patched = fs::read_to_string(&config_path).expect("read patched config");
        assert_eq!(
            current_grok_gateway_endpoint(&config_path).expect("read endpoint"),
            Some("http://127.0.0.1:37123/grok/v1".to_string())
        );
        assert!(patched.contains("[mcp_servers.filesystem]"));
        assert!(patched.contains("keep = true"));

        restore_grok_config(&config_path, Some(backup)).expect("restore Grok config");
        let restored = fs::read_to_string(&config_path).expect("read restored config");
        let document = restored
            .parse::<DocumentMut>()
            .expect("parse restored config");
        assert_eq!(document["models"]["default"].as_str(), Some("user-model"));
        assert_eq!(
            document["models"]["fallback"].as_str(),
            Some("fallback-model")
        );
        assert!(document["model"].get(GATEWAY_PROVIDER_ID).is_none());
        assert_eq!(document["custom"]["keep"].as_bool(), Some(true));
        assert!(document.get("mcp_servers").is_some());
    }

    #[test]
    fn grok_wsl_rewrite_changes_only_managed_gateway_model() {
        let content = r#"
[models]
default = "ai-toolbox-gateway"

[model.ai-toolbox-gateway]
model = "grok-build"
base_url = "http://127.0.0.1:37123/grok/v1"
api_key = "ai-toolbox-gateway"
api_backend = "responses"
"#;
        let rewritten = rewrite_grok_wsl_gateway_content(
            content,
            "http://127.0.0.1:37123/grok/v1",
            "http://172.20.0.1:37123/grok/v1",
        )
        .expect("rewrite")
        .expect("managed content");
        assert!(rewritten.contains("http://172.20.0.1:37123/grok/v1"));
    }

    #[test]
    fn restore_deletes_gateway_created_file_when_it_did_not_exist_before() {
        // G-03 regression guard: when the gateway created a config file that
        // did not exist before engaging, restore must delete it rather than
        // leaving an empty `{}` file behind.
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("settings.json");
        // The gateway wrote the file during engage; it did not pre-exist.
        std::fs::write(&file_path, "{\"managed\":\"by-gateway\"}").unwrap();
        let manifest = CliProxyManifest {
            schema_version: 1,
            managed_by: "ai-toolbox".to_string(),
            cli_key: GatewayCliKey::Claude,
            enabled: true,
            mode: GatewayProxyMode::Single,
            primary_provider_id: "provider-1".to_string(),
            base_origin: "http://127.0.0.1:37123".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            aggregate: None,
            files: vec![CliProxyManifestFile {
                kind: CLAUDE_SETTINGS_KIND.to_string(),
                path: path_to_string(&file_path),
                existed: false,
                backup_rel_path: format!("{CLAUDE_SETTINGS_KIND}.bak"),
                backup_sha256: None,
                backup_size: None,
                managed_fields: Vec::new(),
            }],
        };

        assert!(
            should_delete_gateway_created_file(&manifest, CLAUDE_SETTINGS_KIND),
            "a file the gateway created (existed=false) must be flagged for deletion"
        );
        delete_if_exists(&file_path).unwrap();
        assert!(
            !file_path.exists(),
            "restore must delete the gateway-created file"
        );
    }

    #[test]
    fn restore_keeps_pre_existing_file_when_it_existed_before() {
        // The inverse case: a file that pre-existed (existed=true) must NOT be
        // flagged for deletion; restore restores its backup instead.
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("settings.json");
        std::fs::write(&file_path, "{\"pre\":\"existing\"}").unwrap();
        let manifest = CliProxyManifest {
            schema_version: 1,
            managed_by: "ai-toolbox".to_string(),
            cli_key: GatewayCliKey::Claude,
            enabled: true,
            mode: GatewayProxyMode::Single,
            primary_provider_id: "provider-1".to_string(),
            base_origin: "http://127.0.0.1:37123".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            aggregate: None,
            files: vec![CliProxyManifestFile {
                kind: CLAUDE_SETTINGS_KIND.to_string(),
                path: path_to_string(&file_path),
                existed: true,
                backup_rel_path: format!("{CLAUDE_SETTINGS_KIND}.bak"),
                backup_sha256: None,
                backup_size: None,
                managed_fields: Vec::new(),
            }],
        };

        assert!(
            !should_delete_gateway_created_file(&manifest, CLAUDE_SETTINGS_KIND),
            "a pre-existing file (existed=true) must not be deleted on restore"
        );
        assert!(
            file_path.exists(),
            "pre-existing file must be untouched by the delete path"
        );
    }

    fn claude_relay_provider() -> UpstreamProvider {
        let mut provider = claude_test_provider(Some("provider-default"), None, None, None);
        provider.base_url = "https://relay.example.com/anthropic".to_string();
        provider
    }

    fn claude_official_provider() -> UpstreamProvider {
        let mut provider = claude_test_provider(None, None, None, None);
        provider.base_url = "https://api.anthropic.com".to_string();
        provider
    }

    fn claude_single_targets(settings_path: &Path) -> CliProxyTargets {
        CliProxyTargets {
            runtime_root: settings_path.parent().unwrap().to_path_buf(),
            is_wsl_direct: false,
            files: vec![CliProxyTarget {
                kind: CLAUDE_SETTINGS_KIND,
                path: settings_path.to_path_buf(),
                managed_fields: static_managed_fields(&CLAUDE_MANAGED_FIELDS),
            }],
        }
    }

    fn claude_auto_mode_gateway_settings(
        force_local_classifier: bool,
        safeguards_enabled: bool,
    ) -> ProxyGatewaySettings {
        let mut settings = ProxyGatewaySettings::default();
        settings.claude_auto_mode_force_local_classifier = force_local_classifier;
        settings.claude_safeguards_enabled = safeguards_enabled;
        settings
    }

    fn apply_claude_single_config_for_test(
        provider: &UpstreamProvider,
        settings: ProxyGatewaySettings,
        settings_path: &Path,
        backup_content: Option<&str>,
    ) {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut targets = claude_single_targets(settings_path);
        crate::host::async_runtime::block_on(async {
            settings::save_settings(&db, settings).unwrap();
            apply_gateway_config(
                &db,
                GatewayCliKey::Claude,
                &mut targets,
                "http://127.0.0.1:37123",
                Some(provider),
                GatewayProxyMode::Single,
                backup_content,
                None,
                false,
                &DEFAULT_AGGREGATE_SUBAGENT_DEFAULTS,
            )
            .await
        })
        .unwrap();
    }

    #[test]
    fn claude_auto_mode_force_off_does_not_write_auto_mode_env() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        write_json_file(
            &settings_path,
            &json!({"env": {"CLAUDE_CODE_ENABLE_TELEMETRY": false}}),
        )
        .unwrap();
        let backup = fs::read_to_string(&settings_path).unwrap();
        let provider = claude_relay_provider();

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &provider,
            true,
            Some(&backup),
            false,
        )
        .unwrap();

        let patched = read_json_file(&settings_path).unwrap();
        assert!(patched.pointer(CLAUDE_AUTO_MODE_SERVER_POINTER).is_none());
        assert_eq!(
            patched
                .pointer("/env/CLAUDE_CODE_ENABLE_TELEMETRY")
                .and_then(Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn claude_auto_mode_force_writes_zero_for_non_native_candidates_and_restore_removes_it() {
        let mut cross_protocol_provider = claude_official_provider();
        cross_protocol_provider.target_protocol = AiProtocol::OpenAiChat;

        for provider in [claude_relay_provider(), cross_protocol_provider] {
            let dir = tempfile::tempdir().unwrap();
            let settings_path = dir.path().join("settings.json");
            write_json_file(
                &settings_path,
                &json!({
                    "env": {
                        "ANTHROPIC_BASE_URL": "https://original.example.com",
                        "KEEP_ME": "1"
                    }
                }),
            )
            .unwrap();
            let backup = fs::read_to_string(&settings_path).unwrap();

            apply_claude_single_config_for_test(
                &provider,
                claude_auto_mode_gateway_settings(true, false),
                &settings_path,
                Some(&backup),
            );

            let patched = read_json_file(&settings_path).unwrap();
            assert_eq!(
                patched
                    .pointer(CLAUDE_AUTO_MODE_SERVER_POINTER)
                    .and_then(Value::as_str),
                Some("0"),
                "non-native candidate {:?} must force the local classifier",
                provider.base_url
            );
            assert_eq!(
                patched.pointer("/env/KEEP_ME").and_then(Value::as_str),
                Some("1")
            );

            restore_claude_settings(&settings_path, Some(&backup)).unwrap();
            let restored = read_json_file(&settings_path).unwrap();
            assert!(restored.pointer(CLAUDE_AUTO_MODE_SERVER_POINTER).is_none());
            assert_eq!(
                restored
                    .pointer("/env/ANTHROPIC_BASE_URL")
                    .and_then(Value::as_str),
                Some("https://original.example.com")
            );
        }
    }

    #[test]
    fn claude_auto_mode_force_is_suppressed_when_safeguards_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "https://original.example.com"}}),
        )
        .unwrap();
        let backup = fs::read_to_string(&settings_path).unwrap();

        apply_claude_single_config_for_test(
            &claude_relay_provider(),
            claude_auto_mode_gateway_settings(true, true),
            &settings_path,
            Some(&backup),
        );

        let patched = read_json_file(&settings_path).unwrap();
        assert!(patched.pointer(CLAUDE_AUTO_MODE_SERVER_POINTER).is_none());
    }

    #[test]
    fn claude_auto_mode_force_is_suppressed_for_official_native_anthropic_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        write_json_file(
            &settings_path,
            &json!({"env": {"ANTHROPIC_BASE_URL": "https://original.example.com"}}),
        )
        .unwrap();
        let backup = fs::read_to_string(&settings_path).unwrap();

        apply_claude_single_config_for_test(
            &claude_official_provider(),
            claude_auto_mode_gateway_settings(true, false),
            &settings_path,
            Some(&backup),
        );

        let patched = read_json_file(&settings_path).unwrap();
        assert!(patched.pointer(CLAUDE_AUTO_MODE_SERVER_POINTER).is_none());
    }

    #[test]
    fn claude_auto_mode_user_value_is_preserved_through_takeover_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        let original = json!({
            "env": {
                "CLAUDE_CODE_AUTO_MODE_SERVER": "1",
                "ANTHROPIC_BASE_URL": "https://original.example.com"
            }
        });
        write_json_file(&settings_path, &original).unwrap();
        let backup = write_json_value_to_string(&original).unwrap();
        let provider = claude_relay_provider();

        patch_claude_settings(
            &settings_path,
            "http://127.0.0.1:37123/anthropic",
            &provider,
            true,
            Some(&backup),
            true,
        )
        .unwrap();
        let patched = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched
                .pointer(CLAUDE_AUTO_MODE_SERVER_POINTER)
                .and_then(Value::as_str),
            Some("1")
        );

        restore_claude_settings(&settings_path, Some(&backup)).unwrap();
        let restored = read_json_file(&settings_path).unwrap();
        assert_eq!(
            restored
                .pointer(CLAUDE_AUTO_MODE_SERVER_POINTER)
                .and_then(Value::as_str),
            Some("1")
        );

        // Without backup content, the pre-takeover value already on disk is
        // still treated as the user's own value.
        let no_backup_path = dir.path().join("settings-no-backup.json");
        write_json_file(&no_backup_path, &original).unwrap();
        patch_claude_settings(
            &no_backup_path,
            "http://127.0.0.1:37123/anthropic",
            &provider,
            true,
            None,
            true,
        )
        .unwrap();
        let patched = read_json_file(&no_backup_path).unwrap();
        assert_eq!(
            patched
                .pointer(CLAUDE_AUTO_MODE_SERVER_POINTER)
                .and_then(Value::as_str),
            Some("1")
        );
    }

    #[test]
    fn sync_claude_auto_mode_env_rewrites_engaged_settings_and_refreshes_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path().join("app-data"));
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir_all(&runtime_dir).unwrap();
        let settings_path = runtime_dir.join("settings.json");
        let original = json!({"env": {"ANTHROPIC_BASE_URL": "https://original.example.com"}});
        let backup_text = format!("{}\n", write_json_value_to_string(&original).unwrap());
        fs::create_dir_all(paths.backup_dir(GatewayCliKey::Claude)).unwrap();
        fs::write(
            paths
                .backup_dir(GatewayCliKey::Claude)
                .join(format!("{CLAUDE_SETTINGS_KIND}.bak")),
            &backup_text,
        )
        .unwrap();
        write_json_file(
            &settings_path,
            &json!({
                "env": {
                    "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic",
                    "ANTHROPIC_AUTH_TOKEN": GATEWAY_API_KEY
                }
            }),
        )
        .unwrap();

        let mut manifest = CliProxyManifest::new(
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123".to_string(),
            "2026-06-01T00:00:00Z".to_string(),
            GatewayProxyMode::Single,
            "provider-1".to_string(),
        );
        // Simulate a manifest written before this field existed.
        let legacy_managed_fields = CLAUDE_MANAGED_FIELDS
            .iter()
            .filter(|field| **field != CLAUDE_AUTO_MODE_SERVER_MANAGED_FIELD)
            .map(|field| (*field).to_string())
            .collect();
        manifest.files = vec![CliProxyManifestFile {
            kind: CLAUDE_SETTINGS_KIND.to_string(),
            path: path_to_string(&settings_path),
            existed: true,
            backup_rel_path: format!("{CLAUDE_SETTINGS_KIND}.bak"),
            backup_sha256: None,
            backup_size: None,
            managed_fields: legacy_managed_fields,
        }];
        write_manifest(&paths, GatewayCliKey::Claude, &manifest).unwrap();

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut settings = claude_auto_mode_gateway_settings(true, false);
        let changed = crate::host::async_runtime::block_on(sync_claude_auto_mode_env_if_engaged(
            &db, &paths, &settings,
        ))
        .unwrap();
        assert!(changed, "rewriting the auto-mode env must report a change");

        let patched = read_json_file(&settings_path).unwrap();
        assert_eq!(
            patched
                .pointer(CLAUDE_AUTO_MODE_SERVER_POINTER)
                .and_then(Value::as_str),
            Some("0")
        );

        let refreshed = read_manifest(&paths, GatewayCliKey::Claude)
            .unwrap()
            .unwrap();
        let file = &refreshed.files[0];
        assert!(file
            .managed_fields
            .iter()
            .any(|field| field == CLAUDE_AUTO_MODE_SERVER_MANAGED_FIELD));
        assert_eq!(file.backup_size, Some(backup_text.len() as u64));
        assert_eq!(
            file.backup_sha256.as_deref(),
            Some(sha256_hex(backup_text.as_bytes()).as_str())
        );
        assert!(manifest_restore_available(
            &paths,
            GatewayCliKey::Claude,
            &refreshed
        ));

        // Turning the switch off clears the gateway-owned env value and leaves
        // the manifest's recorded backup hash/size identical (no drift).
        settings.claude_auto_mode_force_local_classifier = false;
        let cleared_changed =
            crate::host::async_runtime::block_on(sync_claude_auto_mode_env_if_engaged(
                &db, &paths, &settings,
            ))
            .unwrap();
        assert!(
            cleared_changed,
            "clearing the auto-mode env must report a change"
        );
        let cleared = read_json_file(&settings_path).unwrap();
        assert!(cleared.pointer(CLAUDE_AUTO_MODE_SERVER_POINTER).is_none());
        let unchanged =
            crate::host::async_runtime::block_on(sync_claude_auto_mode_env_if_engaged(
                &db, &paths, &settings,
            ))
            .unwrap();
        assert!(
            !unchanged,
            "an already-synced settings.json must report no change"
        );
        let after_clear = read_manifest(&paths, GatewayCliKey::Claude)
            .unwrap()
            .unwrap();
        assert_eq!(
            after_clear.files[0].backup_sha256,
            refreshed.files[0].backup_sha256
        );
        assert_eq!(
            after_clear.files[0].backup_size,
            refreshed.files[0].backup_size
        );
    }

    #[test]
    fn sync_claude_auto_mode_env_leaves_user_supplied_value_alone() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path().join("app-data"));
        let runtime_dir = dir.path().join("runtime");
        fs::create_dir_all(&runtime_dir).unwrap();
        let settings_path = runtime_dir.join("settings.json");
        let original = json!({
            "env": {
                "CLAUDE_CODE_AUTO_MODE_SERVER": "1",
                "ANTHROPIC_BASE_URL": "https://original.example.com"
            }
        });
        let backup_text = format!("{}\n", write_json_value_to_string(&original).unwrap());
        fs::create_dir_all(paths.backup_dir(GatewayCliKey::Claude)).unwrap();
        fs::write(
            paths
                .backup_dir(GatewayCliKey::Claude)
                .join(format!("{CLAUDE_SETTINGS_KIND}.bak")),
            &backup_text,
        )
        .unwrap();
        write_json_file(
            &settings_path,
            &json!({
                "env": {
                    "CLAUDE_CODE_AUTO_MODE_SERVER": "1",
                    "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/anthropic",
                    "ANTHROPIC_AUTH_TOKEN": GATEWAY_API_KEY
                }
            }),
        )
        .unwrap();

        let mut manifest = CliProxyManifest::new(
            GatewayCliKey::Claude,
            "http://127.0.0.1:37123".to_string(),
            "2026-06-01T00:00:00Z".to_string(),
            GatewayProxyMode::Single,
            "provider-1".to_string(),
        );
        manifest.files = vec![CliProxyManifestFile {
            kind: CLAUDE_SETTINGS_KIND.to_string(),
            path: path_to_string(&settings_path),
            existed: true,
            backup_rel_path: format!("{CLAUDE_SETTINGS_KIND}.bak"),
            backup_sha256: None,
            backup_size: None,
            managed_fields: static_managed_fields(&CLAUDE_MANAGED_FIELDS),
        }];
        write_manifest(&paths, GatewayCliKey::Claude, &manifest).unwrap();

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = claude_auto_mode_gateway_settings(false, false);
        let changed = crate::host::async_runtime::block_on(sync_claude_auto_mode_env_if_engaged(
            &db, &paths, &settings,
        ))
        .unwrap();
        assert!(
            !changed,
            "a user-supplied auto-mode value must report no change"
        );

        let current = read_json_file(&settings_path).unwrap();
        assert_eq!(
            current
                .pointer(CLAUDE_AUTO_MODE_SERVER_POINTER)
                .and_then(Value::as_str),
            Some("1"),
            "a user-supplied value from the backup must never be removed or overwritten"
        );
    }

    #[test]
    fn claude_native_answer_predicate_requires_official_anthropic_messages_without_plugin() {
        let official = claude_official_provider();
        assert!(provider_answered_natively_by_anthropic(&official));

        let mut uppercase = official.clone();
        uppercase.base_url = "https://API.Anthropic.COM/v1".to_string();
        assert!(provider_answered_natively_by_anthropic(&uppercase));

        let mut relay = official.clone();
        relay.base_url = "https://relay.example.com".to_string();
        assert!(!provider_answered_natively_by_anthropic(&relay));

        let mut lookalike = official.clone();
        lookalike.base_url = "https://api.anthropic.com.evil.example".to_string();
        assert!(!provider_answered_natively_by_anthropic(&lookalike));

        let mut cross_protocol = official.clone();
        cross_protocol.target_protocol = AiProtocol::OpenAiChat;
        assert!(!provider_answered_natively_by_anthropic(&cross_protocol));

        let mut plugin = official.clone();
        plugin.plugin_provider = Some(crate::plugins::gateway_bridge::PluginProviderRef {
            plugin_spec: "demo".to_string(),
            provider_id: "claude".to_string(),
            account_key: None,
            account_strategy: crate::plugins::gateway_bridge::PluginAccountStrategy::AutoRotate,
        });
        assert!(!provider_answered_natively_by_anthropic(&plugin));

        let mut invalid = official;
        invalid.base_url = "not a url".to_string();
        assert!(!provider_answered_natively_by_anthropic(&invalid));
    }
}
