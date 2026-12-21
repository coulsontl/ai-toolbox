use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::adapter;
use super::constants::{AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME, CODEX_LOCAL_PROVIDER_ID};
use super::history_sync;
use super::official_accounts::{
    auth_has_official_runtime, clear_all_codex_official_account_apply_status,
    codex_login_stash_path, codex_provider_has_official_accounts,
    ensure_codex_provider_has_no_official_accounts, protect_live_official_auth_before_overwrite,
    sync_codex_official_account_apply_status,
};
use super::plugin_ops;
use super::plugin_state;
use super::plugin_types::{
    CodexInstalledPlugin, CodexMarketplacePlugin, CodexPluginActionInput,
    CodexPluginBulkActionInput, CodexPluginBulkActionResult, CodexPluginMarketplace,
    CodexPluginRuntimeStatus, CodexPluginWorkspaceRoot, CodexPluginWorkspaceRootInput,
};
use super::plugin_workspace;
use super::types::*;
use super::unified_history;
use crate::coding::all_api_hub;
use crate::coding::db_id::db_new_id;
use crate::coding::prompt_file::{read_prompt_content_file, write_prompt_content_file};
use crate::coding::proxy_gateway::aggregate_naming::AggregateSlugEntry;
use crate::coding::proxy_gateway::{
    cli_proxy, paths::ProxyGatewayPaths, provider_profiles, provider_protocol, provider_switch,
    self_loop, types::GatewayCliKey,
};
use crate::coding::runtime_location;
use crate::coding::skills::commands::resync_all_skills_if_tool_path_changed;
use crate::db::helpers::{
    db_count, db_delete, db_delete_all, db_get, db_list, db_max_i64, db_patch_fields, db_put,
    db_query_by_bool, db_update_applied_status,
};
use crate::db::schema::{
    Cli, CliConfigKind, DbTable, JsonFieldPath, OrderDirection, OrderField, OrderSpec,
    SyncEntityKind,
};
use crate::db::SqliteDbState;
use crate::http_client;
use chrono::Local;
use crate::host::{Emitter, Runtime};

/// Runtime-owned `config.toml` sections AI Toolbox never manages.
///
/// `projects` is Codex's own trust map (`[projects."<dir>"] trust_level`): it is
/// written by Codex, read by Codex, and cleanup of the project-less chat entries
/// in it is a separate, explicitly requested operation
/// (`coding::codex::scratch_workspace`). A provider or common-config rewrite must
/// never drop or re-project it.
///
/// `notify` launches a machine-local program and `hooks` holds hook definitions
/// plus per-machine hook state, so the same rule applies to both.
const PROTECTED_TOP_LEVEL_TOML_KEYS: [&str; 5] =
    ["mcp_servers", "plugins", "projects", "notify", "hooks"];
const PROTECTED_FEATURE_TOML_KEYS: [&str; 1] = ["plugins"];
const CODEX_NO_LOCAL_PROVIDER_CONFIG_ERROR: &str = "No config files found";
const CODEX_MODEL_CATALOG_URLS: [&str; 2] = [
    "https://raw.githubusercontent.com/router-for-me/models/refs/heads/main/models.json",
    "https://models.router-for.me/models.json",
];

const CODEX_BUILTIN_IMAGE_MODEL_ID: &str = "gpt-image-2";

const CODEX_BUNDLED_FREE_MODELS: [(&str, &str); 6] = [
    ("gpt-5.2", "GPT 5.2"),
    ("gpt-5.3-codex", "GPT 5.3 Codex"),
    ("gpt-5.4", "GPT 5.4"),
    ("gpt-5.4-mini", "GPT 5.4 Mini"),
    ("gpt-5.5", "GPT 5.5"),
    ("codex-auto-review", "Codex Auto Review"),
];

const CODEX_BUNDLED_PLUS_PRO_MODELS: [(&str, &str); 7] = [
    ("gpt-5.2", "GPT 5.2"),
    ("gpt-5.3-codex", "GPT 5.3 Codex"),
    ("gpt-5.3-codex-spark", "GPT 5.3 Codex Spark"),
    ("gpt-5.4", "GPT 5.4"),
    ("gpt-5.4-mini", "GPT 5.4 Mini"),
    ("gpt-5.5", "GPT 5.5"),
    ("codex-auto-review", "Codex Auto Review"),
];

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CodexHistorySourceInput {
    #[serde(default)]
    pub source_mode: Option<String>,
    /// Existing provider ids to migrate. `Some` (even an empty list) turns the
    /// sync into a strictly selection-based operation.
    #[serde(default)]
    pub source_providers: Option<Vec<String>>,
    /// Whether rows/files without a recorded `model_provider` are part of the
    /// selection. Only meaningful together with `source_providers`.
    #[serde(default)]
    pub include_missing_provider: Option<bool>,
}

impl CodexHistorySourceInput {
    fn sync_selection(&self) -> Option<history_sync::CodexHistorySyncSelection> {
        if self.source_providers.is_none() && self.include_missing_provider.is_none() {
            return None;
        }
        Some(history_sync::CodexHistorySyncSelection {
            source_providers: self.source_providers.clone(),
            include_missing_provider: self.include_missing_provider,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexHistorySourceMode {
    All,
    Local,
    Wsl,
}

impl CodexHistorySourceMode {
    fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("all")
        {
            "all" => Ok(Self::All),
            "local" => Ok(Self::Local),
            "wsl" => Ok(Self::Wsl),
            value => Err(format!("Unsupported Codex history source mode: {value}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CodexHistoryRuntimeSource {
    Local,
    Wsl,
}

impl CodexHistoryRuntimeSource {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Wsl => "wsl",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct CodexHistorySourceCandidate {
    pub(super) root_dir: PathBuf,
    pub(super) source: CodexHistoryRuntimeSource,
    pub(super) distro: Option<String>,
}

#[derive(Debug, Clone)]
struct CodexHistorySourceTarget {
    root_dir: PathBuf,
    source: CodexHistoryRuntimeSource,
    distro: Option<String>,
    available_sources: Vec<history_sync::CodexHistorySourceOption>,
}

#[derive(Debug, Deserialize)]
struct RemoteCodexModelCatalog {
    #[serde(default, rename = "codex-free")]
    codex_free: Vec<RemoteCodexModel>,
    #[serde(default, rename = "codex-team")]
    codex_team: Vec<RemoteCodexModel>,
    #[serde(default, rename = "codex-plus")]
    codex_plus: Vec<RemoteCodexModel>,
    #[serde(default, rename = "codex-pro")]
    codex_pro: Vec<RemoteCodexModel>,
}

#[derive(Debug, Deserialize)]
struct RemoteCodexModel {
    id: String,
    #[serde(default, alias = "displayName")]
    display_name: Option<String>,
    #[serde(default, alias = "ownedBy")]
    owned_by: Option<String>,
    #[serde(default)]
    created: Option<i64>,
}

// ============================================================================
// Codex Config Path Commands
// ============================================================================

/// Get Codex config directory path (~/.codex/)
fn get_home_dir() -> Result<PathBuf, String> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .map_err(|_| "Failed to get home directory".to_string())
}

pub fn get_codex_default_root_dir() -> Result<PathBuf, String> {
    Ok(get_home_dir()?.join(".codex"))
}

/// Codex's root directory when no database is available.
///
/// The resolution order (env → shell config → default) lives in
/// `runtime_location::resolve_codex_root_dir_without_db`; this is the
/// `Result`-shaped alias the backup restore path and the official-account
/// helpers call.
pub(crate) fn get_codex_root_dir_without_db() -> Result<PathBuf, String> {
    Ok(runtime_location::resolve_codex_root_dir_without_db())
}

pub(super) async fn get_codex_custom_root_dir_async(
    db: &crate::db::SqliteDbState,
) -> Option<PathBuf> {
    if let Ok(Some(config)) = get_codex_common_from_sqlite(db) {
        return config
            .root_dir
            .filter(|dir| !dir.trim().is_empty())
            .map(PathBuf::from);
    }
    None
}

pub fn get_codex_root_dir_from_db(db: &crate::db::SqliteDbState) -> Result<PathBuf, String> {
    Ok(runtime_location::get_codex_runtime_location_sync(db)?.host_path)
}

fn resolve_local_provider_meta(
    provider_input: Option<&CodexProviderInput>,
    base_meta: Option<Value>,
) -> Option<Value> {
    provider_input
        .and_then(|provider| provider.meta.clone())
        .or(base_meta)
}

pub(super) async fn get_codex_root_dir_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<PathBuf, String> {
    Ok(runtime_location::get_codex_runtime_location_async(db)
        .await?
        .host_path)
}

pub fn get_codex_root_path_info_from_db(
    db: &crate::db::SqliteDbState,
) -> Result<ConfigPathInfo, String> {
    let location = runtime_location::get_codex_runtime_location_sync(db)?;
    Ok(ConfigPathInfo {
        path: location.host_path.to_string_lossy().to_string(),
        source: location.source,
    })
}

async fn resolve_codex_history_source_target(
    db: &crate::db::SqliteDbState,
    input: Option<&CodexHistorySourceInput>,
) -> Result<CodexHistorySourceTarget, String> {
    let source_mode =
        CodexHistorySourceMode::parse(input.and_then(|value| value.source_mode.as_deref()))?;
    let candidates = resolve_codex_history_source_candidates(db).await?;
    let available_sources = codex_history_available_sources(&candidates);

    let selected = select_codex_history_source_candidate(source_mode, &candidates)?;

    Ok(CodexHistorySourceTarget {
        root_dir: selected.root_dir.clone(),
        source: selected.source,
        distro: selected.distro.clone(),
        available_sources,
    })
}

fn select_codex_history_source_candidate<'a>(
    source_mode: CodexHistorySourceMode,
    candidates: &'a [CodexHistorySourceCandidate],
) -> Result<&'a CodexHistorySourceCandidate, String> {
    match source_mode {
        CodexHistorySourceMode::All => candidates
            .iter()
            .find(|candidate| candidate.source == CodexHistoryRuntimeSource::Local)
            .or_else(|| candidates.first()),
        CodexHistorySourceMode::Local => candidates
            .iter()
            .find(|candidate| candidate.source == CodexHistoryRuntimeSource::Local),
        CodexHistorySourceMode::Wsl => candidates
            .iter()
            .find(|candidate| candidate.source == CodexHistoryRuntimeSource::Wsl),
    }
    .ok_or_else(|| match source_mode {
        CodexHistorySourceMode::Local => {
            "Codex history local source is unavailable for the current runtime".to_string()
        }
        CodexHistorySourceMode::Wsl => {
            "Codex history WSL source is unavailable. Enable WSL sync or use a WSL Codex root first"
                .to_string()
        }
        CodexHistorySourceMode::All => "No Codex history source is available".to_string(),
    })
}

pub(super) async fn resolve_codex_history_source_candidates(
    db: &crate::db::SqliteDbState,
) -> Result<Vec<CodexHistorySourceCandidate>, String> {
    let runtime_location = runtime_location::get_codex_runtime_location_async(db).await?;
    if let Some(wsl) = runtime_location.wsl.clone().or_else(|| {
        runtime_location
            .host_path
            .to_str()
            .and_then(runtime_location::parse_wsl_unc_path)
    }) {
        return Ok(vec![CodexHistorySourceCandidate {
            root_dir: runtime_location.host_path,
            source: CodexHistoryRuntimeSource::Wsl,
            distro: Some(wsl.distro),
        }]);
    }

    let mut candidates = vec![CodexHistorySourceCandidate {
        root_dir: runtime_location.host_path,
        source: CodexHistoryRuntimeSource::Local,
        distro: None,
    }];

    if let Some(wsl_candidate) = resolve_wsl_sync_codex_history_source(db) {
        candidates.push(wsl_candidate);
    }

    Ok(candidates)
}

fn resolve_wsl_sync_codex_history_source(
    db: &crate::db::SqliteDbState,
) -> Option<CodexHistorySourceCandidate> {
    let config = db
        .with_conn(|conn| db_get(conn, DbTable::SyncEntity(SyncEntityKind::WslConfig), "config"))
        .ok()??;

    if config.get("enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }

    let configured_distro = config
        .get("distro")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let distro = crate::coding::wsl::get_effective_distro(configured_distro).ok()?;
    let linux_home = crate::coding::wsl::get_wsl_user_home(&distro).ok()?;
    let codex_linux_root = linux_join(&linux_home, ".codex");

    Some(CodexHistorySourceCandidate {
        root_dir: runtime_location::build_windows_unc_path(&distro, &codex_linux_root),
        source: CodexHistoryRuntimeSource::Wsl,
        distro: Some(distro),
    })
}

fn linux_join(root: &str, suffix: &str) -> String {
    format!(
        "{}/{}",
        root.trim_end_matches('/'),
        suffix.trim_start_matches('/')
    )
}

fn codex_history_available_sources(
    candidates: &[CodexHistorySourceCandidate],
) -> Vec<history_sync::CodexHistorySourceOption> {
    let mut sources = Vec::new();
    let mut seen = BTreeSet::new();

    for source in [
        CodexHistoryRuntimeSource::Local,
        CodexHistoryRuntimeSource::Wsl,
    ] {
        let Some(candidate) = candidates
            .iter()
            .find(|candidate| candidate.source == source)
        else {
            continue;
        };
        if seen.insert(source.as_str()) {
            sources.push(history_sync::CodexHistorySourceOption {
                source: source.as_str().to_string(),
                distro: candidate.distro.clone(),
            });
        }
    }

    sources
}

fn decorate_codex_history_status(
    status: &mut history_sync::CodexHistorySyncStatus,
    target: &CodexHistorySourceTarget,
) {
    status.available_sources = target.available_sources.clone();
    status.runtime_source = Some(target.source.as_str().to_string());
    status.runtime_distro = target.distro.clone();
}

async fn get_codex_root_path_info_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<ConfigPathInfo, String> {
    let location = runtime_location::get_codex_runtime_location_async(db).await?;
    Ok(ConfigPathInfo {
        path: location.host_path.to_string_lossy().to_string(),
        source: location.source,
    })
}

fn get_codex_config_dir() -> Result<std::path::PathBuf, String> {
    get_codex_root_dir_without_db()
}

pub(crate) async fn get_codex_config_dir_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<std::path::PathBuf, String> {
    get_codex_root_dir_from_db_async(db).await
}

async fn get_codex_auth_path_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<std::path::PathBuf, String> {
    runtime_location::get_codex_auth_path_async(db).await
}

async fn get_codex_config_path_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<std::path::PathBuf, String> {
    runtime_location::get_codex_config_path_async(db).await
}

fn get_codex_prompt_file_path() -> Result<std::path::PathBuf, String> {
    Ok(runtime_location::resolve_codex_prompt_file_path(
        &get_codex_config_dir()?,
    ))
}

async fn get_codex_prompt_file_path_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<std::path::PathBuf, String> {
    Ok(runtime_location::resolve_codex_prompt_file_path(
        &get_codex_config_dir_from_db_async(db).await?,
    ))
}

async fn get_local_prompt_config(
    db: Option<&crate::db::SqliteDbState>,
) -> Result<Option<CodexPromptConfig>, String> {
    let prompt_path = if let Some(db) = db {
        get_codex_prompt_file_path_from_db_async(db).await?
    } else {
        get_codex_prompt_file_path()?
    };
    let Some(prompt_content) = read_prompt_content_file(&prompt_path, "Codex")? else {
        return Ok(None);
    };

    let now = Local::now().to_rfc3339();
    Ok(Some(CodexPromptConfig {
        id: CODEX_LOCAL_PROVIDER_ID.to_string(),
        name: "default".to_string(),
        content: prompt_content,
        is_applied: true,
        sort_index: None,
        created_at: Some(now.clone()),
        updated_at: Some(now),
    }))
}

async fn read_codex_settings_from_disk(
    db: Option<&crate::db::SqliteDbState>,
) -> Result<CodexSettings, String> {
    let (auth_path, config_path) = if let Some(db) = db {
        (
            get_codex_auth_path_from_db_async(db).await?,
            get_codex_config_path_from_db_async(db).await?,
        )
    } else {
        let root_dir = get_codex_config_dir()?;
        (root_dir.join("auth.json"), root_dir.join("config.toml"))
    };

    let auth: Option<serde_json::Value> = if auth_path.exists() {
        let content = fs::read_to_string(&auth_path)
            .map_err(|e| format!("Failed to read auth.json: {}", e))?;
        Some(
            serde_json::from_str(&content)
                .map_err(|e| format!("Failed to parse auth.json: {}", e))?,
        )
    } else {
        None
    };

    let config = if config_path.exists() {
        let raw = fs::read_to_string(&config_path)
            .map_err(|e| format!("Failed to read config.toml: {}", e))?;
        // Self-heal a dangling `model_provider` that points to a missing
        // `[model_providers.<id>]` table. Older gateway takeovers wrote
        // `model_provider = "ai-toolbox-gateway"`; if that sentinel table was
        // later lost (manual edit, partial migration, cross-replica sync) the
        // leftover field makes Codex CLI refuse to load config.toml with
        // "Model provider `ai-toolbox-gateway` not found".
        heal_dangling_codex_model_provider(&config_path, &raw)?.or(Some(raw))
    } else {
        None
    };

    let catalog_preview = read_codex_catalog_preview(&config_path, config.as_deref()).await;
    let model_catalog_active =
        if catalog_preview.content.is_some() || catalog_preview.pointer_active {
            Some(catalog_preview.pointer_active)
        } else {
            None
        };

    Ok(CodexSettings {
        auth,
        config,
        model_catalog: catalog_preview.content,
        model_catalog_active,
    })
}

/// Model catalog state for the read-only config preview.
struct CodexCatalogPreview {
    /// Raw catalog file text when a readable file was found.
    content: Option<String>,
    /// Whether config.toml's top-level `model_catalog_json` pointer is set
    /// (i.e. Codex actually reads the catalog). `true` even when the named
    /// file is missing so the preview can surface the dangling pointer.
    pointer_active: bool,
}

/// Read the model catalog for the config preview tab.
///
/// With config.toml's `model_catalog_json` pointer set, the pointed file is
/// read (relative pointers resolve against config.toml's directory, absolute
/// pointers as-is) — this covers user-owned external catalogs too, so the
/// preview shows exactly what Codex reads. Without a usable pointer, the
/// AI Toolbox-managed catalog file is shown as a fallback when it exists: the
/// pointer is removed whenever mappings are cleared or aggregate mode leaves,
/// but the file is intentionally kept, and that leftover state is exactly
/// what needs diagnosing ("why is the model list missing?"). Read errors and
/// missing files degrade to `content: None` (with a warning) so a catalog
/// problem never fails the whole preview. File I/O goes through
/// `coding::file_io` because the Codex root may be a WSL UNC / network path.
async fn read_codex_catalog_preview(
    config_path: &Path,
    config_text: Option<&str>,
) -> CodexCatalogPreview {
    let none_preview = CodexCatalogPreview {
        content: None,
        pointer_active: false,
    };
    let Some(root_dir) = config_path.parent() else {
        return none_preview;
    };
    let pointer = config_text
        .and_then(|text| parse_toml_document(text, "config.toml catalog preview").ok())
        .and_then(|document| {
            document
                .as_table()
                .get("model_catalog_json")
                .and_then(toml_edit::Item::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        });

    let catalog_path = match pointer.as_deref() {
        Some(pointer) => {
            if Path::new(pointer).is_absolute() {
                PathBuf::from(pointer)
            } else {
                root_dir.join(pointer)
            }
        }
        // No usable pointer: fall back to the AI Toolbox catalog file.
        None => root_dir.join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
    };
    let content = match crate::coding::file_io::read_optional_text_file_with_timeout(
        catalog_path,
        "Codex model catalog",
    )
    .await
    {
        Ok(content) => content,
        Err(error) => {
            log::warn!("Failed to read Codex model catalog for preview: {error}");
            None
        }
    };

    CodexCatalogPreview {
        content,
        pointer_active: pointer.is_some(),
    }
}

/// Remove a dangling top-level `model_provider` when it points to a
/// `[model_providers.<id>]` table that does not exist in config.toml.
///
/// Returns `Some(healed_text)` and writes it back to disk when a dangling
/// reference was repaired; returns `None` when no healing was needed (empty,
/// unparseable, no `model_provider`, or the referenced table is present).
/// Reads are the widest funnel to repair this regardless of how the dangling
/// state was produced, so Codex CLI can always load config.toml.
fn heal_dangling_codex_model_provider(
    config_path: &Path,
    config_text: &str,
) -> Result<Option<String>, String> {
    if config_text.trim().is_empty() {
        return Ok(None);
    }
    let mut document = match parse_toml_document(config_text, "config.toml self-heal") {
        Ok(document) => document,
        // Don't break the read path on a pre-existing parse error; surface the
        // raw text so the caller or Codex itself can report it.
        Err(_) => return Ok(None),
    };

    let Some(provider_id) = active_codex_model_provider_id(&document) else {
        return Ok(None);
    };

    let table_exists = document
        .as_table()
        .get("model_providers")
        .and_then(toml_edit::Item::as_table)
        .and_then(|providers| providers.get(provider_id.as_str()))
        .is_some();

    if table_exists {
        return Ok(None);
    }

    document.as_table_mut().remove("model_provider");
    let healed = document.to_string();
    fs::write(config_path, &healed)
        .map_err(|e| format!("Failed to heal dangling model_provider in config.toml: {e}"))?;
    log::warn!(
        "Codex config.toml had dangling model_provider = \"{}\" with no matching [model_providers.{}] table; removed it to restore Codex loadability.",
        provider_id,
        provider_id
    );
    Ok(Some(healed))
}

fn normalize_codex_model_tier(plan_type: &str) -> &'static str {
    match plan_type.trim().to_lowercase().as_str() {
        "free" => "free",
        "team" | "business" | "go" => "team",
        "plus" => "plus",
        "pro" => "pro",
        _ => "pro",
    }
}

fn push_codex_official_model(
    models: &mut Vec<CodexOfficialModel>,
    seen_model_ids: &mut BTreeSet<String>,
    model: CodexOfficialModel,
) {
    let model_id = model.id.trim();
    if model_id.is_empty() {
        return;
    }

    let model_id_key = model_id.to_lowercase();
    if seen_model_ids.contains(&model_id_key) {
        return;
    }

    seen_model_ids.insert(model_id_key);
    models.push(CodexOfficialModel {
        id: model_id.to_string(),
        name: model
            .name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty()),
        owned_by: model
            .owned_by
            .map(|owned_by| owned_by.trim().to_string())
            .filter(|owned_by| !owned_by.is_empty()),
        created: model.created,
    });
}

fn codex_bundled_models_for_tier(tier: &str) -> &'static [(&'static str, &'static str)] {
    match tier {
        "free" | "team" => &CODEX_BUNDLED_FREE_MODELS,
        _ => &CODEX_BUNDLED_PLUS_PRO_MODELS,
    }
}

fn append_codex_builtin_models(
    models: &mut Vec<CodexOfficialModel>,
    seen_model_ids: &mut BTreeSet<String>,
) {
    push_codex_official_model(
        models,
        seen_model_ids,
        CodexOfficialModel {
            id: CODEX_BUILTIN_IMAGE_MODEL_ID.to_string(),
            name: Some("GPT Image 2".to_string()),
            owned_by: Some("openai".to_string()),
            created: Some(1_704_067_200),
        },
    );
}

fn static_codex_official_models(tier: &str) -> Vec<CodexOfficialModel> {
    let mut models = Vec::new();
    let mut seen_model_ids = BTreeSet::new();

    for (model_id, display_name) in codex_bundled_models_for_tier(tier) {
        push_codex_official_model(
            &mut models,
            &mut seen_model_ids,
            CodexOfficialModel {
                id: (*model_id).to_string(),
                name: Some((*display_name).to_string()),
                owned_by: Some("openai".to_string()),
                created: None,
            },
        );
    }

    append_codex_builtin_models(&mut models, &mut seen_model_ids);
    models
}

fn select_remote_codex_models(
    catalog: RemoteCodexModelCatalog,
    tier: &str,
) -> Vec<RemoteCodexModel> {
    match tier {
        "free" => catalog.codex_free,
        "team" => catalog.codex_team,
        "plus" => catalog.codex_plus,
        _ => catalog.codex_pro,
    }
}

fn merge_remote_codex_official_models(
    remote_models: Vec<RemoteCodexModel>,
) -> Vec<CodexOfficialModel> {
    let mut models = Vec::new();
    let mut seen_model_ids = BTreeSet::new();

    for remote_model in remote_models {
        if remote_model
            .id
            .trim()
            .eq_ignore_ascii_case(CODEX_BUILTIN_IMAGE_MODEL_ID)
        {
            continue;
        }

        push_codex_official_model(
            &mut models,
            &mut seen_model_ids,
            CodexOfficialModel {
                id: remote_model.id,
                name: remote_model.display_name,
                owned_by: remote_model.owned_by.or_else(|| Some("openai".to_string())),
                created: remote_model.created,
            },
        );
    }

    append_codex_builtin_models(&mut models, &mut seen_model_ids);
    models
}

async fn fetch_remote_codex_model_catalog(
    client: &reqwest::Client,
    url: &str,
    tier: &str,
) -> Result<Vec<RemoteCodexModel>, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("request failed: {}", error))?;

    if !response.status().is_success() {
        return Err(format!("request failed with status {}", response.status()));
    }

    let catalog = response
        .json::<RemoteCodexModelCatalog>()
        .await
        .map_err(|error| format!("failed to parse model catalog: {}", error))?;
    let models = select_remote_codex_models(catalog, tier);
    if models.is_empty() {
        return Err(format!("codex {} model catalog is empty", tier));
    }

    Ok(models)
}

#[ai_toolbox_rpc_macros::command]
pub async fn fetch_codex_official_models(
    state: crate::host::State<'_, SqliteDbState>,
    plan_type: String,
) -> Result<CodexOfficialModelsResponse, String> {
    let tier = normalize_codex_model_tier(&plan_type);

    if let Ok(client) = http_client::client_with_timeout(&state, 30).await {
        for url in CODEX_MODEL_CATALOG_URLS {
            match fetch_remote_codex_model_catalog(&client, url, tier).await {
                Ok(remote_models) => {
                    let models = merge_remote_codex_official_models(remote_models);
                    let total = models.len();
                    return Ok(CodexOfficialModelsResponse {
                        models,
                        total,
                        source: "remote".to_string(),
                        tier: tier.to_string(),
                    });
                }
                Err(error) => {
                    log::warn!(
                        "[Codex] Failed to fetch official model catalog from {} for tier {}: {}",
                        url,
                        tier,
                        error
                    );
                }
            }
        }
    } else {
        log::warn!("[Codex] Failed to create HTTP client for official model catalog");
    }

    let models = static_codex_official_models(tier);
    let total = models.len();
    Ok(CodexOfficialModelsResponse {
        models,
        total,
        source: "bundled".to_string(),
        tier: tier.to_string(),
    })
}

async fn write_prompt_content_to_file(
    db: Option<&crate::db::SqliteDbState>,
    prompt_content: Option<&str>,
) -> Result<(), String> {
    let prompt_path = if let Some(db) = db {
        get_codex_prompt_file_path_from_db_async(db).await?
    } else {
        get_codex_prompt_file_path()?
    };
    write_prompt_content_file(&prompt_path, prompt_content, "Codex")
}

fn emit_prompt_sync_requests<R: crate::host::Runtime>(_app: &crate::host::AppHandle<R>) {
    #[cfg(target_os = "windows")]
    let _ = _app.emit("wsl-sync-request-codex", ());
}

fn emit_codex_runtime_config_changed<R: Runtime>(app: &crate::host::AppHandle<R>) {
    let _ = app.emit("config-changed", "window");
    #[cfg(target_os = "windows")]
    let _ = app.emit("wsl-sync-request-codex", ());
}

fn codex_gateway_takeover_active<R: Runtime>(_app: &crate::host::AppHandle<R>) -> bool {
    let paths = ProxyGatewayPaths::new(crate::app_paths::resolved_data_dir());
    cli_proxy::provider_switch_locked_by_manifest(&paths, GatewayCliKey::Codex)
}

fn ensure_codex_provider_native_for_direct<R: crate::host::Runtime>(
    db: &SqliteDbState,
    app: Option<&crate::host::AppHandle<R>>,
    provider_id: &str,
) -> Result<(), String> {
    let Some(provider) = get_codex_provider_from_sqlite(db, provider_id)? else {
        return Ok(());
    };
    let gateway_addrs = self_loop::configured_and_active_gateway_addrs(db, app);
    if provider_protocol::provider_needs_gateway_proxy_with_addrs(
        GatewayCliKey::Codex,
        &provider.category,
        provider.meta.as_ref(),
        &provider.settings_config,
        &gateway_addrs,
    ) {
        return Err("该渠道协议不是 Codex 原生协议，请先开启网关后使用“应用并代理”".to_string());
    }
    Ok(())
}

fn codex_provider_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::single(OrderField::json_integer(
        "sort_index",
        OrderDirection::Asc,
    )?))
}

fn codex_prompt_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("name", OrderDirection::Asc)?,
    ]))
}

pub(crate) fn list_codex_providers_from_sqlite(
    sqlite_state: &SqliteDbState,
) -> Result<Vec<CodexProvider>, String> {
    let order = codex_provider_order()?;
    sqlite_state.with_conn(|conn| {
        Ok(db_list(conn, DbTable::CliProvider(Cli::Codex), Some(&order))?
            .into_iter()
            .map(adapter::from_db_value_provider)
            .collect())
    })
}

pub(crate) fn get_codex_provider_from_sqlite(
    sqlite_state: &SqliteDbState,
    provider_id: &str,
) -> Result<Option<CodexProvider>, String> {
    sqlite_state.with_conn(|conn| {
        Ok(db_get(conn, DbTable::CliProvider(Cli::Codex), provider_id)?.map(adapter::from_db_value_provider))
    })
}

/// Launch Codex CLI for one provider via in-memory `-c` overrides.
///
/// Side-channel launch, not an apply: reads the live `config.toml` only to
/// neutralize leftover keys, then runs `codex -c ...` with the provider's
/// settings pinned in process memory and (when a managed key exists) the API
/// key passed via `AI_TOOLBOX_CODEX_API_KEY`. The live `config.toml`,
/// `auth.json` and `is_applied` are never touched.
#[ai_toolbox_rpc_macros::command]
pub async fn launch_codex_provider_cli(
    state: crate::host::State<'_, SqliteDbState>,
    provider_id: String,
    full_access: Option<bool>,
    cwd: Option<String>,
    terminal: Option<String>,
) -> Result<(), String> {
    let db = state.db();
    let provider = get_codex_provider_from_sqlite(&db, &provider_id)?
        .ok_or_else(|| format!("Provider not found: {provider_id}"))?;

    if provider.is_disabled {
        return Err(format!(
            "Provider '{}' is disabled and cannot launch CLI",
            provider.name
        ));
    }

    // A launch is a direct connection: there is no local transformer in the
    // loop, so a provider that needs the gateway cannot be launched this way.
    let gateway_addrs =
        self_loop::configured_and_active_gateway_addrs::<crate::host::DefaultRuntime>(&db, None);
    if provider_protocol::provider_needs_gateway_proxy_with_addrs(
        GatewayCliKey::Codex,
        &provider.category,
        provider.meta.as_ref(),
        &provider.settings_config,
        &gateway_addrs,
    ) {
        return Err(
            "该渠道协议不是 Codex 原生 Responses，暂不支持直接启动 CLI；请开启网关代理后使用"
                .to_string(),
        );
    }

    let runtime_location = runtime_location::get_codex_runtime_location_async(&db).await?;
    let resolved_cwd = crate::coding::cli_launch_terminal::resolve_launch_cwd(cwd)?;
    let catalog_tool_profile =
        codex_catalog_tool_profile_for_provider(&provider, &gateway_addrs);

    super::cli_launch::launch_codex_provider_cli_session(
        &runtime_location,
        &provider.id,
        &provider.name,
        &provider.category,
        &provider.settings_config,
        catalog_tool_profile,
        full_access.unwrap_or(false),
        resolved_cwd.as_deref(),
        terminal.as_deref(),
    )
    .await
}

fn put_codex_provider_to_sqlite(
    sqlite_state: &SqliteDbState,
    provider_id: &str,
    content: &CodexProviderContent,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliProvider(Cli::Codex),
            provider_id,
            &adapter::to_db_value_provider(content),
        )
    })
}

fn delete_codex_provider_from_sqlite(
    sqlite_state: &SqliteDbState,
    provider_id: &str,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| db_delete(conn, DbTable::CliProvider(Cli::Codex), provider_id).map(|_| ()))
}

fn list_codex_prompts_from_sqlite(
    sqlite_state: &SqliteDbState,
) -> Result<Vec<CodexPromptConfig>, String> {
    let order = codex_prompt_order()?;
    sqlite_state.with_conn(|conn| {
        Ok(db_list(conn, DbTable::CliConfig(Cli::Codex, CliConfigKind::Prompt), Some(&order))?
            .into_iter()
            .map(adapter::from_db_value_prompt)
            .collect())
    })
}

fn get_codex_prompt_from_sqlite(
    sqlite_state: &SqliteDbState,
    config_id: &str,
) -> Result<Option<CodexPromptConfig>, String> {
    sqlite_state.with_conn(|conn| {
        Ok(db_get(conn, DbTable::CliConfig(Cli::Codex, CliConfigKind::Prompt), config_id)?.map(adapter::from_db_value_prompt))
    })
}

fn put_codex_prompt_to_sqlite(
    sqlite_state: &SqliteDbState,
    config_id: &str,
    content: &CodexPromptConfigContent,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliConfig(Cli::Codex, CliConfigKind::Prompt),
            config_id,
            &adapter::to_db_value_prompt(content),
        )
    })
}

fn delete_codex_prompt_from_sqlite(
    sqlite_state: &SqliteDbState,
    config_id: &str,
) -> Result<(), String> {
    sqlite_state
        .with_conn(|conn| db_delete(conn, DbTable::CliConfig(Cli::Codex, CliConfigKind::Prompt), config_id).map(|_| ()))
}

fn get_codex_common_from_sqlite(
    sqlite_state: &SqliteDbState,
) -> Result<Option<CodexCommonConfig>, String> {
    sqlite_state.with_conn(|conn| {
        Ok(db_get(conn, DbTable::CliConfig(Cli::Codex, CliConfigKind::Common), "common")?.map(adapter::from_db_value_common))
    })
}

fn put_codex_common_to_sqlite(sqlite_state: &SqliteDbState, data: &Value) -> Result<(), String> {
    sqlite_state.with_conn(|conn| db_put(conn, DbTable::CliConfig(Cli::Codex, CliConfigKind::Common), "common", data))
}

fn emit_codex_plugin_config_changed<R: crate::host::Runtime>(app: &crate::host::AppHandle<R>) {
    let _ = app.emit("config-changed", "window");
    emit_prompt_sync_requests(app);
}

/// Get Codex config directory path
#[ai_toolbox_rpc_macros::command]
pub async fn get_codex_config_dir_path(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<String, String> {
    let db = state.db();
    let config_dir = get_codex_config_dir_from_db_async(&db).await?;
    Ok(config_dir.to_string_lossy().to_string())
}

#[ai_toolbox_rpc_macros::command]
pub async fn get_codex_plugin_runtime_status(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<CodexPluginRuntimeStatus, String> {
    let db = state.db();
    plugin_state::get_codex_plugin_runtime_status(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_codex_installed_plugins(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<CodexInstalledPlugin>, String> {
    let db = state.db();
    plugin_state::list_codex_installed_plugins(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_codex_marketplaces(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<CodexPluginMarketplace>, String> {
    let db = state.db();
    plugin_state::list_codex_marketplaces(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_codex_marketplace_plugins(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<CodexMarketplacePlugin>, String> {
    let db = state.db();
    plugin_state::list_codex_marketplace_plugins(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_codex_plugin_workspace_roots(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<CodexPluginWorkspaceRoot>, String> {
    let db = state.db();
    plugin_workspace::list_codex_plugin_workspace_roots(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn add_codex_plugin_workspace_root(
    state: crate::host::State<'_, SqliteDbState>,
    input: CodexPluginWorkspaceRootInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_workspace::add_codex_plugin_workspace_root(&db, &input.path).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn remove_codex_plugin_workspace_root(
    state: crate::host::State<'_, SqliteDbState>,
    input: CodexPluginWorkspaceRootInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_workspace::remove_codex_plugin_workspace_root(&db, &input.path).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn install_codex_plugin(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_ops::install_codex_plugin(&db, &input.plugin_id).await?;
    emit_codex_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn enable_codex_plugin(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_ops::set_codex_plugin_enabled(&db, &input.plugin_id, true).await?;
    emit_codex_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn disable_codex_plugin(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_ops::set_codex_plugin_enabled(&db, &input.plugin_id, false).await?;
    emit_codex_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn set_codex_installed_plugins_enabled(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPluginBulkActionInput,
) -> Result<CodexPluginBulkActionResult, String> {
    let db = state.db();
    let updated_count = plugin_ops::set_codex_installed_plugins_enabled(&db, input.enabled).await?;
    emit_codex_plugin_config_changed(&app);
    Ok(CodexPluginBulkActionResult { updated_count })
}

#[ai_toolbox_rpc_macros::command]
pub async fn uninstall_codex_plugin(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_ops::uninstall_codex_plugin(&db, &input.plugin_id).await?;
    emit_codex_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn enable_codex_plugins_feature(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
) -> Result<(), String> {
    let db = state.db();
    plugin_ops::ensure_codex_plugins_feature_enabled(&db).await?;
    emit_codex_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn get_codex_root_path_info(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ConfigPathInfo, String> {
    let db = state.db();
    get_codex_root_path_info_from_db_async(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn get_codex_history_sync_status(
    state: crate::host::State<'_, SqliteDbState>,
    input: Option<CodexHistorySourceInput>,
) -> Result<history_sync::CodexHistorySyncStatus, String> {
    let target = resolve_codex_history_source_target(&state.db(), input.as_ref()).await?;
    let root_dir = target.root_dir.clone();
    let mut status =
        crate::host::async_runtime::spawn_blocking(move || history_sync::get_status(&root_dir))
            .await
            .map_err(|error| format!("Failed to get Codex history sync status: {error}"))??;
    decorate_codex_history_status(&mut status, &target);
    Ok(status)
}

#[ai_toolbox_rpc_macros::command]
pub async fn backup_codex_history(
    state: crate::host::State<'_, SqliteDbState>,
    input: Option<CodexHistorySourceInput>,
) -> Result<history_sync::CodexHistoryBackupResult, String> {
    let target = resolve_codex_history_source_target(&state.db(), input.as_ref()).await?;
    let root_dir = target.root_dir;
    crate::host::async_runtime::spawn_blocking(move || history_sync::backup(&root_dir, "manual"))
        .await
        .map_err(|error| format!("Failed to backup Codex history: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn sync_codex_history(
    state: crate::host::State<'_, SqliteDbState>,
    input: Option<CodexHistorySourceInput>,
) -> Result<history_sync::CodexHistorySyncResult, String> {
    let selection = input
        .as_ref()
        .and_then(CodexHistorySourceInput::sync_selection);
    let target = resolve_codex_history_source_target(&state.db(), input.as_ref()).await?;
    let root_dir = target.root_dir.clone();
    let mut result = crate::host::async_runtime::spawn_blocking(move || {
        history_sync::sync(&root_dir, selection.as_ref())
    })
    .await
    .map_err(|error| format!("Failed to sync Codex history: {error}"))??;
    decorate_codex_history_status(&mut result.status, &target);
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn get_codex_history_legacy_hint(
    state: crate::host::State<'_, SqliteDbState>,
    input: Option<CodexHistorySourceInput>,
) -> Result<history_sync::CodexHistoryLegacyHint, String> {
    let target = resolve_codex_history_source_target(&state.db(), input.as_ref()).await?;
    crate::host::async_runtime::spawn_blocking(move || history_sync::get_legacy_hint(&target.root_dir))
        .await
        .map_err(|error| format!("Failed to inspect Codex history legacy providers: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn restore_latest_codex_history_backup(
    state: crate::host::State<'_, SqliteDbState>,
    input: Option<CodexHistorySourceInput>,
) -> Result<history_sync::CodexHistoryRestoreResult, String> {
    let target = resolve_codex_history_source_target(&state.db(), input.as_ref()).await?;
    let root_dir = target.root_dir.clone();
    let mut result =
        crate::host::async_runtime::spawn_blocking(move || history_sync::restore_latest(&root_dir))
            .await
            .map_err(|error| format!("Failed to restore Codex history backup: {error}"))??;
    decorate_codex_history_status(&mut result.status, &target);
    Ok(result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexUnifiedSessionHistoryInput {
    pub enabled: bool,
    #[serde(default)]
    pub migrate_existing: bool,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexUnifiedSessionHistoryUpdateResult {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub migration: Option<unified_history::CodexUnifiedHistoryMigrationResult>,
}

#[ai_toolbox_rpc_macros::command]
pub async fn set_codex_unified_session_history(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexUnifiedSessionHistoryInput,
) -> Result<CodexUnifiedSessionHistoryUpdateResult, String> {
    if codex_gateway_takeover_active(&app) {
        return Err("当前 Codex 已由网关接管，请先恢复直连后再修改统一会话历史设置".to_string());
    }

    let db = state.db();
    let existing_settings = crate::settings::store::load_settings_from_sqlite_state(&db)?;
    let applied_provider = get_applied_codex_provider(&db).await?;
    let previous_managed_config_toml = match applied_provider.as_ref() {
        Some(provider) => Some(
            get_managed_codex_config_for_provider_cleanup_with_unified_history(
                &db,
                provider,
                existing_settings.codex_unified_session_history_enabled,
            )
            .await?,
        ),
        None => None,
    };

    let mut next_settings = existing_settings.clone();
    next_settings.codex_unified_session_history_enabled = input.enabled;
    crate::settings::store::save_settings_to_sqlite_state(&db, &next_settings)?;

    if let Some(provider) = applied_provider
        .as_ref()
        .filter(|provider| provider.category == "official")
    {
        if let Err(error) = apply_config_to_file_with_previous_managed_config(
            &db,
            &provider.id,
            previous_managed_config_toml,
        )
        .await
        {
            if let Err(rollback_error) =
                crate::settings::store::save_settings_to_sqlite_state(&db, &existing_settings)
            {
                log::error!(
                    "Failed to roll back Codex unified session history setting: {rollback_error}"
                );
            }
            return Err(format!(
                "统一 Codex 会话历史设置未生效（live 配置重写失败）: {error}"
            ));
        }
        emit_codex_runtime_config_changed(&app);
    }

    let migration = if input.enabled && input.migrate_existing {
        let root_dir = get_codex_root_dir_from_db_async(&db).await?;
        Some(
            match crate::host::async_runtime::spawn_blocking(move || {
                unified_history::migrate_official_history_to_unified(&root_dir)
            })
            .await
            {
                Ok(Ok(result)) => result,
                Ok(Err(error)) => {
                    log::warn!("Failed to migrate Codex official history after enabling unified session history: {error}");
                    unified_history::CodexUnifiedHistoryMigrationResult {
                        migrated_session_files: 0,
                        migrated_session_entries: 0,
                        migrated_thread_rows: 0,
                        rewritten_index_entries: 0,
                        backup_path: None,
                        skipped_reason: Some("migration_failed".to_string()),
                        duration_ms: 0,
                    }
                }
                Err(error) => {
                    log::warn!("Failed to join Codex official history migration task after enabling unified session history: {error}");
                    unified_history::CodexUnifiedHistoryMigrationResult {
                        migrated_session_files: 0,
                        migrated_session_entries: 0,
                        migrated_thread_rows: 0,
                        rewritten_index_entries: 0,
                        backup_path: None,
                        skipped_reason: Some("migration_failed".to_string()),
                        duration_ms: 0,
                    }
                }
            },
        )
    } else {
        None
    };

    Ok(CodexUnifiedSessionHistoryUpdateResult {
        enabled: input.enabled,
        migration,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexPreserveOfficialAuthOnSwitchInput {
    pub enabled: bool,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexPreserveOfficialAuthOnSwitchUpdateResult {
    pub enabled: bool,
}

/// Toggle "keep official login when switching third-party providers".
///
/// Writes the setting first, then re-applies the current provider (if any) so
/// live `auth.json` / `config.toml` pick up the new projection immediately.
/// Gateway takeover reuses `apply_or_switch_provider` (restore direct → apply →
/// re-engage single/failover).
#[ai_toolbox_rpc_macros::command]
pub async fn set_codex_preserve_official_auth_on_switch(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPreserveOfficialAuthOnSwitchInput,
) -> Result<CodexPreserveOfficialAuthOnSwitchUpdateResult, String> {
    let db = state.db();
    let existing_settings = crate::settings::store::load_settings_from_sqlite_state(&db)?;
    if existing_settings.codex_preserve_official_auth_on_switch == input.enabled {
        return Ok(CodexPreserveOfficialAuthOnSwitchUpdateResult {
            enabled: input.enabled,
        });
    }

    let applied_provider = get_applied_codex_provider(&db).await?;
    let mut next_settings = existing_settings.clone();
    next_settings.codex_preserve_official_auth_on_switch = input.enabled;
    crate::settings::store::save_settings_to_sqlite_state(&db, &next_settings)?;

    if let Some(provider) = applied_provider {
        if let Err(error) = provider_switch::apply_or_switch_provider(
            &app,
            GatewayCliKey::Codex,
            &provider.id,
            false,
        )
        .await
        {
            if let Err(rollback_error) =
                crate::settings::store::save_settings_to_sqlite_state(&db, &existing_settings)
            {
                log::error!(
                    "Failed to roll back Codex preserve official auth setting: {rollback_error}"
                );
            }
            return Err(format!(
                "切换第三方时保留官方登录设置未生效（live 配置重写失败）: {error}"
            ));
        }
    }

    Ok(CodexPreserveOfficialAuthOnSwitchUpdateResult {
        enabled: input.enabled,
    })
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDaemonRestartModeInput {
    pub mode: String,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDaemonRestartModeUpdateResult {
    pub mode: String,
}

/// Persist what to do after applying a provider while a Codex process still
/// holds the previous config (issue #443).
///
/// Nothing else has to happen here: the setting only steers the frontend,
/// which reads it back from the store before each apply. Unlike the auth
/// preservation toggle this does not reproject live config — it changes no
/// files, only how the next apply reports itself.
#[ai_toolbox_rpc_macros::command]
pub async fn set_codex_daemon_restart_mode(
    state: crate::host::State<'_, SqliteDbState>,
    input: CodexDaemonRestartModeInput,
) -> Result<CodexDaemonRestartModeUpdateResult, String> {
    // Reject unknown values instead of silently persisting something the
    // frontend cannot interpret; the reader would fall back to `prompt` and the
    // user's choice would appear to be forgotten.
    if !matches!(input.mode.as_str(), "prompt" | "auto" | "off") {
        return Err(format!("未知的重启模式: {}", input.mode));
    }

    let db = state.db();
    let mut settings = crate::settings::store::load_settings_from_sqlite_state(&db)?;
    if settings.codex_daemon_restart_mode == input.mode {
        return Ok(CodexDaemonRestartModeUpdateResult {
            mode: input.mode,
        });
    }
    settings.codex_daemon_restart_mode = input.mode.clone();
    crate::settings::store::save_settings_to_sqlite_state(&db, &settings)?;

    Ok(CodexDaemonRestartModeUpdateResult { mode: input.mode })
}

#[ai_toolbox_rpc_macros::command]
pub async fn has_codex_unified_history_backup(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<bool, String> {
    let root_dir = get_codex_root_dir_from_db_async(&state.db()).await?;
    crate::host::async_runtime::spawn_blocking(move || {
        unified_history::has_codex_unified_history_backup(&root_dir)
    })
    .await
    .map_err(|error| format!("Failed to inspect Codex unified history backup: {error}"))
}

#[ai_toolbox_rpc_macros::command]
pub async fn restore_codex_unified_session_history(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<unified_history::CodexUnifiedHistoryRestoreResult, String> {
    let db = state.db();
    let settings = crate::settings::store::load_settings_from_sqlite_state(&db)?;
    let unified_history_enabled = settings.codex_unified_session_history_enabled;
    let root_dir = get_codex_root_dir_from_db_async(&db).await?;
    crate::host::async_runtime::spawn_blocking(move || {
        unified_history::restore_official_history_from_unified_backups(
            &root_dir,
            unified_history_enabled,
        )
    })
    .await
    .map_err(|error| format!("Failed to restore Codex unified history: {error}"))?
}

/// Get Codex config.toml file path
#[ai_toolbox_rpc_macros::command]
pub async fn get_codex_config_file_path(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<String, String> {
    let db = state.db();
    let config_path = get_codex_config_path_from_db_async(&db).await?;
    Ok(config_path.to_string_lossy().to_string())
}

/// Reveal Codex config folder in file explorer
#[ai_toolbox_rpc_macros::command]
pub async fn reveal_codex_config_folder(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<(), String> {
    let db = state.db();
    let config_dir = get_codex_config_dir_from_db_async(&db).await?;

    // Ensure directory exists
    if !config_dir.exists() {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create .codex directory: {}", e))?;
    }

    // Open in file explorer (platform-specific)
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(&config_dir)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&config_dir)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&config_dir)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    Ok(())
}

// ============================================================================
// Codex Provider Commands
// ============================================================================

/// List all Codex providers ordered by sort_index
/// If database is empty, persists a local official login as the default provider before
/// falling back to a temporary provider loaded from local config files.
#[ai_toolbox_rpc_macros::command]
pub async fn list_codex_providers(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<CodexProvider>, String> {
    list_codex_providers_for_db(state.db()).await
}

pub async fn list_codex_providers_for_db(
    db: &crate::db::SqliteDbState,
) -> Result<Vec<CodexProvider>, String> {
    let mut providers = list_codex_providers_from_sqlite(db)?;
    if providers.is_empty() {
        import_codex_default_provider_from_local_files(db, true).await?;
        providers = list_codex_providers_from_sqlite(db)?;
    }
    if providers.is_empty() {
        if let Ok(temp_provider) = load_temp_provider_from_files_with_db(Some(db)).await {
            return Ok(vec![temp_provider]);
        }
    }
    Ok(providers)
}

/// 修复损坏的 Codex provider 数据
/// This is used when the database is empty and we want to show the local config
async fn load_local_codex_provider_snapshot(
    db: Option<&crate::db::SqliteDbState>,
) -> Result<(serde_json::Value, serde_json::Value, String), String> {
    let root_dir = if let Some(db) = db {
        get_codex_root_dir_from_db_async(db).await?
    } else {
        get_codex_root_dir_without_db()?
    };
    let auth_path = root_dir.join("auth.json");
    let config_path = root_dir.join("config.toml");

    if !auth_path.exists() && !config_path.exists() {
        return Err(CODEX_NO_LOCAL_PROVIDER_CONFIG_ERROR.to_string());
    }

    let auth: serde_json::Value = if auth_path.exists() {
        let auth_content = fs::read_to_string(&auth_path)
            .map_err(|e| format!("Failed to read auth.json: {}", e))?;
        serde_json::from_str(&auth_content)
            .map_err(|e| format!("Failed to parse auth.json: {}", e))?
    } else {
        serde_json::json!({})
    };

    let config_toml = if config_path.exists() {
        fs::read_to_string(&config_path).unwrap_or_default()
    } else {
        String::new()
    };

    // Capture a hand-tuned live `requires_openai_auth` as an explicit mode before
    // the stored TOML drops the projection-owned line (issue #394).
    let requires_openai_auth_mode = codex_requires_openai_auth_mode_from_config_toml(&config_toml);
    let mut settings = serde_json::json!({
        "auth": auth,
        "config": config_toml
    });
    if let Some(mode) = requires_openai_auth_mode.as_storage_str() {
        if let Some(settings_object) = settings.as_object_mut() {
            settings_object.insert(
                CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY.to_string(),
                serde_json::Value::String(mode.to_string()),
            );
        }
    }
    let stored_common_toml = if let Some(db) = db {
        get_codex_common_toml(db).await?
    } else {
        None
    };
    let provider_settings =
        extract_provider_settings_for_storage(&settings, stored_common_toml.as_deref())?;
    let settings_config = serde_json::to_string(&provider_settings)
        .map_err(|error| format!("Failed to serialize provider settings: {error}"))?;

    Ok((auth, provider_settings, settings_config))
}

/// 修复损坏的 Codex provider 数据
/// This is used when the database is empty and we want to show the local config
async fn load_temp_provider_from_files_with_db(
    db: Option<&crate::db::SqliteDbState>,
) -> Result<CodexProvider, String> {
    let (_, provider_settings, settings_config) = load_local_codex_provider_snapshot(db).await?;
    let category = infer_codex_provider_category_from_settings(&provider_settings);
    if category == "official" {
        return Err("No third-party local config found".to_string());
    }

    let now = Local::now().to_rfc3339();
    Ok(CodexProvider {
        id: CODEX_LOCAL_PROVIDER_ID.to_string(), // Special ID to indicate this is from local files
        name: "default".to_string(),
        category,
        settings_config,
        source_provider_id: None,
        website_url: None,
        notes: None,
        icon: None,
        icon_color: None,
        sort_index: Some(0),
        meta: None,
        is_applied: true,
        is_disabled: false,
        created_at: now.clone(),
        updated_at: now,
    })
}

pub async fn import_codex_default_provider_from_local_files(
    db: &crate::db::SqliteDbState,
    require_local_official_runtime: bool,
) -> Result<Option<CodexProvider>, String> {
    if db.with_conn(|conn| db_count(conn, DbTable::CliProvider(Cli::Codex)))? > 0 {
        return Ok(None);
    }

    let (auth, provider_settings, settings_config) =
        match load_local_codex_provider_snapshot(Some(db)).await {
            Ok(snapshot) => snapshot,
            Err(error) if error == CODEX_NO_LOCAL_PROVIDER_CONFIG_ERROR => return Ok(None),
            Err(error) => return Err(error),
        };
    let category = infer_codex_provider_category_from_settings(&provider_settings);
    if require_local_official_runtime
        && (category != "official" || !auth_has_official_runtime(&auth))
    {
        return Ok(None);
    }

    let now = Local::now().to_rfc3339();
    let content = CodexProviderContent {
        name: "默认配置".to_string(),
        category,
        settings_config,
        source_provider_id: None,
        website_url: None,
        notes: Some("从配置文件自动导入".to_string()),
        icon: None,
        icon_color: None,
        sort_index: Some(0),
        meta: None,
        is_applied: true,
        is_disabled: false,
        created_at: now.clone(),
        updated_at: now,
    };

    let provider_id = db_new_id();
    let inserted = db.with_conn(|conn| {
        if db_count(conn, DbTable::CliProvider(Cli::Codex))? > 0 {
            return Ok(false);
        }
        db_put(
            conn,
            DbTable::CliProvider(Cli::Codex),
            &provider_id,
            &adapter::to_db_value_provider(&content),
        )?;
        Ok(true)
    })?;

    if !inserted {
        return Ok(None);
    }

    Ok(Some(CodexProvider {
        id: provider_id,
        name: content.name,
        category: content.category,
        settings_config: content.settings_config,
        source_provider_id: content.source_provider_id,
        website_url: content.website_url,
        notes: content.notes,
        icon: content.icon,
        icon_color: content.icon_color,
        sort_index: content.sort_index,
        meta: content.meta,
        is_applied: content.is_applied,
        is_disabled: content.is_disabled,
        created_at: content.created_at,
        updated_at: content.updated_at,
    }))
}

async fn get_codex_common_toml(db: &crate::db::SqliteDbState) -> Result<Option<String>, String> {
    Ok(get_codex_common_from_sqlite(db)?
        .map(|config| config.config)
        .filter(|config| !config.trim().is_empty()))
}

async fn normalize_provider_settings_for_storage(
    db: &crate::db::SqliteDbState,
    raw_settings_config: &str,
    common_config_override: Option<&str>,
    provider_category: Option<&str>,
) -> Result<String, String> {
    let parsed_settings = parse_codex_settings_config(raw_settings_config)?;
    let effective_common_config = match common_config_override {
        Some(value) => Some(value.to_string()),
        None => get_codex_common_toml(db).await?,
    };

    let mut normalized_settings = extract_provider_settings_for_storage(
        &parsed_settings,
        effective_common_config.as_deref(),
    )?;
    if provider_category == Some("official") {
        if let Some(settings_object) = normalized_settings.as_object_mut() {
            settings_object.remove(CODEX_MODEL_DISCOVERY_ENABLED_KEY);
            settings_object.remove(CODEX_MODEL_DISCOVERY_ENABLED_KEY_SNAKE);
        }
    }

    serde_json::to_string(&normalized_settings)
        .map_err(|error| format!("Failed to serialize normalized provider config: {}", error))
}

async fn extract_codex_common_config_from_current_files_with_db(
    db: &crate::db::SqliteDbState,
) -> Result<CodexCommonConfig, String> {
    // Resolve root once and read only config.toml. Do not reuse read_codex_settings_from_disk:
    // that path also opens auth.json, which is unused here and can hang on unreachable WSL UNC.
    let config_path = get_codex_config_path_from_db_async(db).await?;
    let config_toml =
        crate::coding::file_io::read_text_file_with_timeout(config_path, "Codex config.toml")
            .await?;
    let common_toml = extract_codex_common_config_from_settings_toml(&config_toml)?;
    let now = Local::now().to_rfc3339();

    Ok(CodexCommonConfig {
        config: common_toml,
        root_dir: get_codex_custom_root_dir_async(db)
            .await
            .map(|path| path.to_string_lossy().to_string()),
        updated_at: now,
    })
}

fn extract_codex_common_config_from_settings_toml(config_toml: &str) -> Result<String, String> {
    if config_toml.trim().is_empty() {
        return Ok(String::new());
    }

    let mut document = parse_toml_document(config_toml, "config.toml")?;
    let root_table = document.as_table_mut();
    if config_contains_managed_codex_provider(config_toml)
        || root_table
            .get("base_url")
            .and_then(|item| item.as_str())
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
    {
        root_table.remove("model");
    }
    root_table.remove("model_provider");
    root_table.remove("base_url");
    root_table.remove("model_providers");
    strip_protected_top_level_toml_keys(&mut document);

    Ok(document.to_string().trim().to_string())
}

async fn get_applied_codex_provider(
    db: &crate::db::SqliteDbState,
) -> Result<Option<CodexProvider>, String> {
    let providers = db.with_conn(|conn| {
        db_query_by_bool(
            conn,
            DbTable::CliProvider(Cli::Codex),
            &JsonFieldPath::new("is_applied")?,
            true,
            None,
            Some(1),
        )
    })?;
    Ok(providers
        .into_iter()
        .next()
        .map(adapter::from_db_value_provider))
}

async fn query_codex_provider_by_id(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<CodexProvider, String> {
    get_codex_provider_from_sqlite(db, provider_id)?.ok_or_else(|| "Provider not found".to_string())
}

fn parse_toml_document(raw_toml: &str, context: &str) -> Result<toml_edit::DocumentMut, String> {
    if raw_toml.trim().is_empty() {
        Ok(toml_edit::DocumentMut::new())
    } else {
        raw_toml
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| format!("Failed to parse {}: {}", context, e))
    }
}

fn parse_codex_settings_config(
    provider_settings_config: &str,
) -> Result<serde_json::Value, String> {
    serde_json::from_str(provider_settings_config)
        .map_err(|error| format!("Failed to parse provider config: {}", error))
}

fn config_contains_managed_codex_provider(config_toml: &str) -> bool {
    let trimmed_config = config_toml.trim();
    if trimmed_config.is_empty() {
        return false;
    }

    let parsed_document = match parse_toml_document(trimmed_config, "provider config") {
        Ok(document) => document,
        Err(_) => return false,
    };

    selected_codex_provider_has_base_url(parsed_document.as_table())
}

fn config_contains_managed_base_url(config_toml: &str) -> bool {
    let trimmed_config = config_toml.trim();
    if trimmed_config.is_empty() {
        return false;
    }

    let parsed_document = match parse_toml_document(trimmed_config, "provider config") {
        Ok(document) => document,
        Err(_) => return false,
    };

    let root_table = parsed_document.as_table();
    root_table
        .get("base_url")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
        || selected_codex_provider_has_base_url(root_table)
}

fn selected_codex_provider_has_base_url(root_table: &toml_edit::Table) -> bool {
    let provider_key = root_table
        .get("model_provider")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let Some(provider_key) = provider_key else {
        return false;
    };

    let Some(model_providers_item) = root_table.get("model_providers") else {
        return false;
    };
    let Some(model_providers_table) = model_providers_item.as_table() else {
        return false;
    };
    let Some(selected_provider_item) = model_providers_table.get(provider_key) else {
        return false;
    };
    let Some(selected_provider_table) = selected_provider_item.as_table() else {
        return false;
    };

    selected_provider_table.contains_key("base_url")
}

pub(super) fn infer_codex_provider_category_from_settings(
    provider_settings: &serde_json::Value,
) -> String {
    let has_managed_api_key = provider_settings
        .get("auth")
        .and_then(|value| value.as_object())
        .and_then(|auth| auth.get("OPENAI_API_KEY"))
        .and_then(|value| value.as_str())
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);

    let has_managed_base_url = provider_settings
        .get("config")
        .and_then(|value| value.as_str())
        .map(config_contains_managed_base_url)
        .unwrap_or(false);

    if !has_managed_api_key && !has_managed_base_url {
        "official".to_string()
    } else {
        "custom".to_string()
    }
}

fn extract_codex_managed_api_key(auth: &serde_json::Value) -> Option<String> {
    auth.as_object()
        .and_then(|auth| auth.get("OPENAI_API_KEY"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn active_codex_model_provider_id(document: &toml_edit::DocumentMut) -> Option<String> {
    document
        .as_table()
        .get("model_provider")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn extract_codex_experimental_bearer_token(config_toml: &str) -> Result<Option<String>, String> {
    if config_toml.trim().is_empty() {
        return Ok(None);
    }

    let document = parse_toml_document(config_toml, "config.toml")?;
    if let Some(provider_id) = active_codex_model_provider_id(&document) {
        if let Some(token) = document
            .as_table()
            .get("model_providers")
            .and_then(|item| item.as_table_like())
            .and_then(|providers| providers.get(&provider_id))
            .and_then(|provider| provider.as_table_like())
            .and_then(|provider| provider.get("experimental_bearer_token"))
            .and_then(|token| token.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Ok(Some(token.to_string()));
        }
    }

    Ok(document
        .as_table()
        .get("experimental_bearer_token")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string))
}

fn set_codex_experimental_bearer_token(config_toml: &str, token: &str) -> Result<String, String> {
    let token = token.trim();
    if token.is_empty() {
        return Ok(config_toml.to_string());
    }

    let mut document = parse_toml_document(config_toml, "config.toml")?;
    document.as_table_mut().remove("experimental_bearer_token");
    let active_provider_id = active_codex_model_provider_id(&document).ok_or_else(|| {
        "Cannot preserve official Codex auth for this provider because config.toml has no active model_provider".to_string()
    })?;
    let provider_table = document
        .as_table_mut()
        .get_mut("model_providers")
        .and_then(|item| item.as_table_like_mut())
        .and_then(|providers| providers.get_mut(&active_provider_id))
        .and_then(|provider| provider.as_table_like_mut())
        .ok_or_else(|| {
            format!(
                "Cannot preserve official Codex auth for this provider because [model_providers.{active_provider_id}] is missing"
            )
        })?;

    provider_table.insert("experimental_bearer_token", toml_edit::value(token));

    Ok(document.to_string())
}

fn remove_codex_experimental_bearer_token(config_toml: &str) -> Result<String, String> {
    if config_toml.trim().is_empty() {
        return Ok(String::new());
    }

    let mut document = parse_toml_document(config_toml, "config.toml")?;
    let active_provider_id = active_codex_model_provider_id(&document);
    document.as_table_mut().remove("experimental_bearer_token");

    if let Some(provider_id) = active_provider_id {
        if let Some(provider_table) = document
            .as_table_mut()
            .get_mut("model_providers")
            .and_then(|item| item.as_table_like_mut())
            .and_then(|providers| providers.get_mut(&provider_id))
            .and_then(|item| item.as_table_like_mut())
        {
            provider_table.remove("experimental_bearer_token");
        }
    }

    Ok(document.to_string())
}

/// Explicit per-provider override for `requires_openai_auth` (issue #394).
///
/// The projection normally derives the flag from the provider's auth mechanism.
/// This lets a user state the intent directly instead. The motivating case is a
/// third-party relay (a `/backend-api/codex`-style path) that consumes the
/// ChatGPT OAuth token from `auth.json`: it needs the flag but carries no managed
/// API key, so the automatic rule classified it as keyless and stripped the flag
/// with no way to opt back in.
///
/// `Auto` is the absence of the stored key, so pre-existing providers are
/// unaffected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequiresOpenaiAuthMode {
    Auto,
    Keep,
    Strip,
}

impl RequiresOpenaiAuthMode {
    /// Canonical stored value. `Auto` has none by design: it is represented by
    /// the key being absent.
    fn as_storage_str(self) -> Option<&'static str> {
        match self {
            RequiresOpenaiAuthMode::Keep => Some("keep"),
            RequiresOpenaiAuthMode::Strip => Some("strip"),
            RequiresOpenaiAuthMode::Auto => None,
        }
    }
}

/// Storage keys for the explicit override. Only `keep`/`strip` are ever written;
/// `auto` is represented by the key being absent, mirroring `modelCatalog` and
/// `autoReviewModelOverride`, which are likewise omitted when default.
const CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY: &str = "requiresOpenaiAuthMode";
const CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY_SNAKE: &str = "requires_openai_auth_mode";

/// Per-provider opt-in for Codex model discovery (issue #501). Stored only
/// when `true` on custom providers; absence (or `false`) means disabled.
pub(crate) const CODEX_MODEL_DISCOVERY_ENABLED_KEY: &str = "modelDiscoveryEnabled";
const CODEX_MODEL_DISCOVERY_ENABLED_KEY_SNAKE: &str = "model_discovery_enabled";

pub(crate) fn extract_codex_model_discovery_enabled(settings: &Value) -> bool {
    let Some(settings_object) = settings.as_object() else {
        return false;
    };
    settings_object
        .get(CODEX_MODEL_DISCOVERY_ENABLED_KEY)
        .or_else(|| settings_object.get(CODEX_MODEL_DISCOVERY_ENABLED_KEY_SNAKE))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn is_codex_loopback_host(host: &str) -> bool {
    let unwrapped_host = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    unwrapped_host.eq_ignore_ascii_case("localhost")
        || unwrapped_host
            .parse::<std::net::IpAddr>()
            .map(|address| address.is_loopback())
            .unwrap_or(false)
}

/// Derive the same-origin models endpoint Codex should query when model
/// discovery is enabled and the provider's default discovery URL cannot work
/// (loopback HTTP or a `base_url` carrying a query string).
///
/// Standard `https://` base URLs without a query return `None` so Codex keeps
/// its built-in `supports_gateway_catalog` behaviour and can degrade gracefully
/// when the upstream has no discovery endpoint.
pub(crate) fn derive_codex_model_catalog_url(base_url: &str) -> Option<String> {
    let parsed_url = reqwest::Url::parse(base_url.trim()).ok()?;
    let scheme = parsed_url.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let has_query = parsed_url.query().is_some();
    let is_loopback_http =
        scheme == "http" && parsed_url.host_str().is_some_and(is_codex_loopback_host);
    if !has_query && !is_loopback_http {
        return None;
    }
    let host = parsed_url.host_str()?;
    let mut origin = format!("{scheme}://{host}");
    if let Some(port) = parsed_url.port() {
        origin.push_str(&format!(":{port}"));
    }
    let trimmed_path = parsed_url.path().trim_end_matches('/');
    Some(format!("{origin}{trimmed_path}/models"))
}

pub(crate) fn is_codex_ai_toolbox_model_catalog_pointer(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        == Some(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME)
}

/// Unknown values and `auto` fall back to [`RequiresOpenaiAuthMode::Auto`], so a
/// typo can never drive the projection into a state Codex rejects.
fn normalize_codex_requires_openai_auth_mode(value: Option<&Value>) -> RequiresOpenaiAuthMode {
    match value.and_then(|item| item.as_str()).map(str::trim) {
        Some("keep") => RequiresOpenaiAuthMode::Keep,
        Some("strip") => RequiresOpenaiAuthMode::Strip,
        _ => RequiresOpenaiAuthMode::Auto,
    }
}

pub(super) fn resolve_codex_requires_openai_auth_mode(
    settings_object: &serde_json::Map<String, serde_json::Value>,
) -> RequiresOpenaiAuthMode {
    normalize_codex_requires_openai_auth_mode(
        settings_object
            .get(CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY)
            .or_else(|| settings_object.get(CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY_SNAKE)),
    )
}

/// Read the live `requires_openai_auth` value of the active provider as an
/// explicit mode, for the live-config adoption path (`__local__`).
///
/// Adopting must not lose a hand-tuned value: the projection owns the field now,
/// so a live `true` the user set by hand would otherwise be dropped along with
/// the stored line. `false` and an absent key are equivalent to Codex, but only
/// `false` is a deliberate statement — so only it becomes `Strip`; absent stays
/// `Auto` and keeps deriving from the auth mechanism.
fn codex_requires_openai_auth_mode_from_config_toml(config_toml: &str) -> RequiresOpenaiAuthMode {
    if config_toml.trim().is_empty() {
        return RequiresOpenaiAuthMode::Auto;
    }
    let Ok(document) = parse_toml_document(config_toml, "config.toml") else {
        return RequiresOpenaiAuthMode::Auto;
    };
    let Some(provider_id) = active_codex_model_provider_id(&document) else {
        return RequiresOpenaiAuthMode::Auto;
    };

    match document
        .as_table()
        .get("model_providers")
        .and_then(|item| item.as_table_like())
        .and_then(|providers| providers.get(&provider_id))
        .and_then(|provider| provider.as_table_like())
        .and_then(|provider| provider.get("requires_openai_auth"))
        .and_then(|item| item.as_bool())
    {
        Some(true) => RequiresOpenaiAuthMode::Keep,
        Some(false) => RequiresOpenaiAuthMode::Strip,
        None => RequiresOpenaiAuthMode::Auto,
    }
}

/// Drop `requires_openai_auth` from the active provider's `[model_providers.<id>]`
/// table.
///
/// Codex treats `requires_openai_auth = true` as "this provider needs the OpenAI
/// auth flow" and resolves the credential from `auth.json` or the `OPENAI_API_KEY`
/// environment variable. When neither is available it aborts with
/// "Missing environment variable: OPENAI_API_KEY". Gateway/relay providers
/// (ccNexus, AxonHub) leave this flag unset and let the upstream manage auth;
/// we do the same for custom providers that carry no managed key, so users no
/// longer have to hand-delete the line from `config.toml` after every switch
/// (see issue #353).
fn strip_active_provider_requires_openai_auth(config_toml: &str) -> Result<String, String> {
    if config_toml.trim().is_empty() {
        return Ok(config_toml.to_string());
    }

    let mut document = parse_toml_document(config_toml, "config.toml")?;
    if let Some(provider_id) = active_codex_model_provider_id(&document) {
        if let Some(provider_table) = document
            .as_table_mut()
            .get_mut("model_providers")
            .and_then(|item| item.as_table_like_mut())
            .and_then(|providers| providers.get_mut(&provider_id))
            .and_then(|item| item.as_table_like_mut())
        {
            provider_table.remove("requires_openai_auth");
        }
    }

    Ok(document.to_string())
}

/// Name of the provider-table field that makes Codex read the credential from a
/// process environment variable.
const CODEX_PROVIDER_ENV_KEY_FIELD: &str = "env_key";

/// Drop `env_key` from the active provider's `[model_providers.<id>]` table.
///
/// Codex resolves a provider `env_key` *before* every credential source we
/// manage: `bearer_auth_for_provider`
/// (`codex-rs/model-provider/src/auth.rs`) calls `provider.api_key()?` first, and
/// that returns `CodexErr::EnvVar` — "Missing environment variable:
/// `OPENAI_API_KEY`" — whenever the named variable is unset or empty. It
/// short-circuits both `auth.json` and `experimental_bearer_token`, so a stale
/// line is fatal even when the key is present (verified against codex-cli
/// 0.157.0). AI Toolbox cannot set that variable in the user's shell, so as soon
/// as the projection supplies the credential the line is at best redundant and at
/// worst the error users have to hand-delete after every switch (issue #401,
/// originally reported in #353).
///
/// Only the active table is touched, and only when the caller decided the
/// projection manages this provider's credential: a provider with no managed key
/// that names an env var is a deliberate indirection (issue #330) and stays as-is.
fn strip_active_provider_env_key(config_toml: &str) -> Result<String, String> {
    if config_toml.trim().is_empty() {
        return Ok(config_toml.to_string());
    }

    let mut document = parse_toml_document(config_toml, "config.toml")?;
    let Some(provider_id) = active_codex_model_provider_id(&document) else {
        return Ok(document.to_string());
    };

    let removed = document
        .as_table_mut()
        .get_mut("model_providers")
        .and_then(|item| item.as_table_like_mut())
        .and_then(|providers| providers.get_mut(&provider_id))
        .and_then(|item| item.as_table_like_mut())
        .and_then(|provider_table| provider_table.remove(CODEX_PROVIDER_ENV_KEY_FIELD))
        .is_some();

    if removed {
        log::warn!(
            "removed env_key from model_providers.{provider_id}: AI Toolbox supplies this provider's credential, and Codex resolves env_key before it"
        );
    }

    Ok(document.to_string())
}

/// Whether AI Toolbox supplies this provider's credential, i.e. the projection —
/// not a user environment variable — decides how Codex authenticates: official
/// providers read the login written to `auth.json`, custom providers read the
/// managed `OPENAI_API_KEY` (projected into `auth.json` or, under login
/// preservation, into the provider bearer token).
///
/// Shared by the projection and the live-file cleanup so both agree on when an
/// `env_key` has to go — including the shapes where the projected TOML alone
/// cannot show it (`mode = "strip"` drops `requires_openai_auth` while the key
/// still lands in `auth.json`).
fn codex_projection_manages_provider_credential(
    provider_category: &str,
    managed_auth: &serde_json::Value,
) -> bool {
    provider_category == "official" || extract_codex_managed_api_key(managed_auth).is_some()
}

/// Force `requires_openai_auth = true` on the active provider's
/// `[model_providers.<id>]` table (issue #394).
///
/// This has to actively write rather than merely "not strip": the flag used to
/// exist only because the frontend injected it into every custom provider, and
/// issue #353's users had hand-deleted the line — exactly the configs that now
/// need it back.
///
/// A config with no resolvable active provider table is left untouched with a
/// warning instead of being rejected. That shape (notably official providers
/// whose stored config carries no `model_provider`) applies successfully today,
/// and Codex then falls back to its built-in `openai` provider, which already
/// requires OpenAI auth — so the user's intent holds without our help. Rejecting
/// would turn a working apply into a hard failure.
fn set_active_provider_requires_openai_auth(config_toml: &str) -> Result<String, String> {
    if config_toml.trim().is_empty() {
        return Ok(config_toml.to_string());
    }

    let mut document = parse_toml_document(config_toml, "config.toml")?;
    let Some(provider_id) = active_codex_model_provider_id(&document) else {
        log::warn!(
            "config.toml has no active model_provider; leaving requires_openai_auth unchanged"
        );
        return Ok(document.to_string());
    };

    if let Some(provider_table) = document
        .as_table_mut()
        .get_mut("model_providers")
        .and_then(|item| item.as_table_like_mut())
        .and_then(|providers| providers.get_mut(&provider_id))
        .and_then(|item| item.as_table_like_mut())
    {
        provider_table.insert("requires_openai_auth", toml_edit::value(true));
    } else {
        log::warn!(
            "model_providers.{provider_id} is missing; leaving requires_openai_auth unchanged"
        );
    }

    Ok(document.to_string())
}

/// [`project_codex_auth_to_runtime_config_with_mode`] with the automatic rule.
///
/// The real apply/cleanup call sites all go through the mode-aware variant; this
/// 4-arg entry point is kept so the pre-existing tests keep asserting the
/// automatic behaviour unchanged (issue #394).
#[cfg(test)]
fn project_codex_auth_to_runtime_config(
    managed_config_toml: &str,
    managed_auth: &serde_json::Value,
    preserve_official_auth: bool,
    provider_category: &str,
) -> Result<String, String> {
    project_codex_auth_to_runtime_config_with_mode(
        managed_config_toml,
        managed_auth,
        preserve_official_auth,
        provider_category,
        RequiresOpenaiAuthMode::Auto,
        false,
    )
}

/// Project the per-provider model discovery opt-in into the managed config:
/// `[features].api_key_model_discovery = true` plus a derived
/// `model_catalog_url` when the active provider's `base_url` cannot rely on
/// Codex's default discovery URL and the user did not write one explicitly.
///
/// Written into the managed snapshot (not only the live file) so the
/// `previous_managed` diff removes both keys when the switch is turned off or
/// another provider is applied.
fn apply_codex_model_discovery_projection(config_toml: &str) -> Result<String, String> {
    let mut document = parse_toml_document(config_toml, "managed config")?;
    apply_codex_feature_overrides(&mut document, &[("api_key_model_discovery", true)]);

    if let Some(provider_id) = active_codex_model_provider_id(&document) {
        if let Some(provider_table) = document
            .as_table_mut()
            .get_mut("model_providers")
            .and_then(|item| item.as_table_like_mut())
            .and_then(|providers| providers.get_mut(&provider_id))
            .and_then(|item| item.as_table_like_mut())
        {
            let has_explicit_catalog_url = provider_table
                .get("model_catalog_url")
                .and_then(|item| item.as_str())
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false);
            if !has_explicit_catalog_url {
                if let Some(derived_url) = provider_table
                    .get("base_url")
                    .and_then(|item| item.as_str())
                    .and_then(derive_codex_model_catalog_url)
                {
                    provider_table
                        .insert("model_catalog_url", toml_edit::value(derived_url));
                }
            }
        }
    }

    Ok(document.to_string())
}

fn project_codex_auth_to_runtime_config_with_mode(
    managed_config_toml: &str,
    managed_auth: &serde_json::Value,
    preserve_official_auth: bool,
    provider_category: &str,
    mode: RequiresOpenaiAuthMode,
    model_discovery_enabled: bool,
) -> Result<String, String> {
    let api_key = extract_codex_managed_api_key(managed_auth);
    let manages_provider_credential =
        codex_projection_manages_provider_credential(provider_category, managed_auth);

    // Decide whether Codex should use the OpenAI auth flow for this provider,
    // i.e. read the credential from `auth.json` (or the `OPENAI_API_KEY` env
    // var). `requires_openai_auth = true` is only correct when that is the
    // intended credential source; otherwise Codex either demands a missing
    // credential ("Missing environment variable: OPENAI_API_KEY") or sends the
    // wrong one (auth.json creds instead of the provider bearer token → 401).
    // See issue #353 and the parallel cc-switch#7211 investigation.
    //
    // Under the automatic rule, keep it only when Codex should read auth.json:
    // official providers (ChatGPT OAuth tokens) and a custom provider whose
    // managed key is written there (mirrors `codex login --with-api-key`). Drop
    // it for a keyless custom provider — nothing to read, so don't demand — which
    // is also what gateway/relay providers (ccNexus, AxonHub) do.
    //
    // Precedence: official > explicit mode > preserve > automatic rule.
    //
    // The projection always writes or removes the field — there is no "leave
    // as-is" branch — so its presence on disk never depends on an earlier
    // projection having happened to contain it.
    //
    // An explicit `keep` deliberately beats `preserve_official_auth`. The two
    // fields are complementary in Codex, not mutually exclusive:
    // `experimental_bearer_token`/`env_key` select the credential, while
    // `requires_openai_auth` only declares the provider first-party-account
    // backed. `provider_uses_first_party_auth_path`
    // (codex-rs/model-provider/src/provider.rs) requires
    // `experimental_bearer_token.is_none()`, so a bearer token short-circuits
    // that path and Codex keeps using the relay key — the cc-switch#7211 401
    // does not arise from this shape. Meanwhile `account_state()` resolves the
    // account whenever the flag is set, which is what enables the account-gated
    // features (fast mode, voice, image generation) issue #394 asked for. So an
    // explicit intent wins and the form warns instead of blocking.
    let should_keep_requires_openai_auth = if provider_category == "official" {
        true
    } else {
        match mode {
            RequiresOpenaiAuthMode::Keep => true,
            RequiresOpenaiAuthMode::Strip => false,
            // Only the automatic rule consults `preserve_official_auth`: the
            // bearer-token projection owns the auth mechanism when the user has
            // not said otherwise.
            RequiresOpenaiAuthMode::Auto if preserve_official_auth => false,
            RequiresOpenaiAuthMode::Auto => api_key.is_some(),
        }
    };

    let mut config_toml = if should_keep_requires_openai_auth {
        set_active_provider_requires_openai_auth(managed_config_toml)?
    } else {
        strip_active_provider_requires_openai_auth(managed_config_toml)?
    };

    // A provider `env_key` outranks every credential written below, so it only
    // survives when this provider brings no managed credential of its own —
    // otherwise Codex demands an environment variable AI Toolbox cannot set and
    // ignores the key entirely (issue #401).
    if manages_provider_credential {
        config_toml = strip_active_provider_env_key(&config_toml)?;
    }

    if model_discovery_enabled && provider_category != "official" {
        config_toml = apply_codex_model_discovery_projection(&config_toml)?;
    }

    if !preserve_official_auth {
        return Ok(config_toml);
    }

    let Some(api_key) = api_key else {
        return Ok(config_toml);
    };

    set_codex_experimental_bearer_token(&config_toml, &api_key)
}

fn should_preserve_codex_official_auth(provider: &CodexProvider, setting_enabled: bool) -> bool {
    setting_enabled && provider.category != "official"
}

fn load_codex_auth_preservation_enabled(db: &crate::db::SqliteDbState) -> Result<bool, String> {
    Ok(crate::settings::store::load_settings_from_sqlite_state(db)?
        .codex_preserve_official_auth_on_switch)
}

fn load_codex_unified_session_history_enabled(
    db: &crate::db::SqliteDbState,
) -> Result<bool, String> {
    Ok(crate::settings::store::load_settings_from_sqlite_state(db)?
        .codex_unified_session_history_enabled)
}

fn restore_codex_provider_token_for_storage(
    settings_value: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut settings_object = settings_value
        .as_object()
        .cloned()
        .ok_or_else(|| "Codex settings must be a JSON object".to_string())?;
    let config_toml = settings_object
        .get("config")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let Some(token) = extract_codex_experimental_bearer_token(config_toml)? else {
        return Ok(serde_json::Value::Object(settings_object));
    };

    let cleaned_config_toml = remove_codex_experimental_bearer_token(config_toml)?;
    settings_object.insert(
        "config".to_string(),
        serde_json::Value::String(cleaned_config_toml),
    );

    let auth_value = settings_object
        .entry("auth".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !auth_value.is_object() {
        *auth_value = serde_json::json!({});
    }
    if let Some(auth_object) = auth_value.as_object_mut() {
        auth_object.insert(
            "OPENAI_API_KEY".to_string(),
            serde_json::Value::String(token),
        );
    }

    Ok(serde_json::Value::Object(settings_object))
}

fn merge_codex_auth_json(
    existing_auth: &serde_json::Value,
    managed_auth: &serde_json::Value,
) -> serde_json::Value {
    let mut merged_auth = existing_auth.as_object().cloned().unwrap_or_default();

    let next_api_key = extract_codex_managed_api_key(managed_auth);

    match next_api_key {
        Some(api_key) => {
            merged_auth.insert(
                "OPENAI_API_KEY".to_string(),
                serde_json::Value::String(api_key),
            );
            merged_auth.insert(
                "auth_mode".to_string(),
                serde_json::Value::String("apikey".to_string()),
            );
        }
        None => {
            merged_auth.remove("OPENAI_API_KEY");
            if merged_auth
                .get("tokens")
                .and_then(|value| value.as_object())
                .is_some_and(|tokens| !tokens.is_empty())
            {
                merged_auth.insert(
                    "auth_mode".to_string(),
                    serde_json::Value::String("chatgpt".to_string()),
                );
            }
        }
    }

    serde_json::Value::Object(merged_auth)
}

fn toml_value_is_subset(target: &toml_edit::Value, source: &toml_edit::Value) -> bool {
    match (target, source) {
        (toml_edit::Value::String(target), toml_edit::Value::String(source)) => {
            target.value() == source.value()
        }
        (toml_edit::Value::Integer(target), toml_edit::Value::Integer(source)) => {
            target.value() == source.value()
        }
        (toml_edit::Value::Float(target), toml_edit::Value::Float(source)) => {
            target.value() == source.value()
        }
        (toml_edit::Value::Boolean(target), toml_edit::Value::Boolean(source)) => {
            target.value() == source.value()
        }
        (toml_edit::Value::Datetime(target), toml_edit::Value::Datetime(source)) => {
            target.value() == source.value()
        }
        (toml_edit::Value::Array(target), toml_edit::Value::Array(source)) => {
            toml_array_contains_subset(target, source)
        }
        (toml_edit::Value::InlineTable(target), toml_edit::Value::InlineTable(source)) => {
            source.iter().all(|(key, source_item)| {
                target
                    .get(key)
                    .is_some_and(|target_item| toml_value_is_subset(target_item, source_item))
            })
        }
        _ => false,
    }
}

fn toml_array_contains_subset(target: &toml_edit::Array, source: &toml_edit::Array) -> bool {
    let mut matched = vec![false; target.len()];
    let target_items: Vec<&toml_edit::Value> = target.iter().collect();

    source.iter().all(|source_item| {
        if let Some((index, _)) = target_items
            .iter()
            .enumerate()
            .find(|(index, target_item)| {
                !matched[*index] && toml_value_is_subset(target_item, source_item)
            })
        {
            matched[index] = true;
            true
        } else {
            false
        }
    })
}

fn toml_remove_array_items(target: &mut toml_edit::Array, source: &toml_edit::Array) {
    for source_item in source.iter() {
        let index = {
            let target_items: Vec<&toml_edit::Value> = target.iter().collect();
            target_items
                .iter()
                .enumerate()
                .find(|(_, target_item)| toml_value_is_subset(target_item, source_item))
                .map(|(index, _)| index)
        };

        if let Some(index) = index {
            target.remove(index);
        }
    }
}

fn remove_toml_item(target: &mut toml_edit::Item, source: &toml_edit::Item) {
    if let Some(source_table) = source.as_table_like() {
        if let Some(target_table) = target.as_table_like_mut() {
            remove_toml_table_like(target_table, source_table);
            if target_table.is_empty() {
                *target = toml_edit::Item::None;
            }
            return;
        }
    }

    if let Some(source_value) = source.as_value() {
        let mut remove_item = false;

        if let Some(target_value) = target.as_value_mut() {
            match (target_value, source_value) {
                (toml_edit::Value::Array(target_array), toml_edit::Value::Array(source_array)) => {
                    toml_remove_array_items(target_array, source_array);
                    remove_item = target_array.is_empty();
                }
                (target_value, source_value)
                    if toml_value_is_subset(target_value, source_value) =>
                {
                    remove_item = true;
                }
                _ => {}
            }
        }

        if remove_item {
            *target = toml_edit::Item::None;
        }
    }
}

fn remove_toml_table_like(
    target: &mut dyn toml_edit::TableLike,
    source: &dyn toml_edit::TableLike,
) {
    let keys: Vec<String> = source.iter().map(|(key, _)| key.to_string()).collect();

    for key in keys {
        let mut remove_key = false;
        if let (Some(target_item), Some(source_item)) = (target.get_mut(&key), source.get(&key)) {
            remove_toml_item(target_item, source_item);
            remove_key = target_item.is_none()
                || target_item
                    .as_table_like()
                    .is_some_and(|table_like| table_like.is_empty());
        }

        if remove_key {
            target.remove(&key);
        }
    }
}

fn strip_codex_common_config_from_toml(
    config_toml: &str,
    common_config_toml: &str,
) -> Result<String, String> {
    if config_toml.trim().is_empty() || common_config_toml.trim().is_empty() {
        return Ok(config_toml.to_string());
    }

    let mut config_document = parse_toml_document(config_toml, "provider config.toml")?;
    let mut common_document = parse_toml_document(common_config_toml, "common config.toml")?;
    strip_protected_top_level_toml_keys(&mut common_document);
    remove_toml_table_like(config_document.as_table_mut(), common_document.as_table());
    Ok(config_document.to_string())
}

fn strip_protected_top_level_sections_from_toml(config_toml: &str) -> Result<String, String> {
    if config_toml.trim().is_empty() {
        return Ok(String::new());
    }

    let mut document = parse_toml_document(config_toml, "config.toml")?;
    strip_protected_top_level_toml_keys(&mut document);
    Ok(document.to_string())
}

fn extract_provider_settings_for_storage(
    settings_value: &serde_json::Value,
    common_config_toml: Option<&str>,
) -> Result<serde_json::Value, String> {
    let restored_settings_value = restore_codex_provider_token_for_storage(settings_value)?;
    let settings_object = restored_settings_value
        .as_object()
        .ok_or_else(|| "Codex settings must be a JSON object".to_string())?;

    let auth_value = settings_object
        .get("auth")
        .and_then(|value| value.as_object())
        .map(|auth_object| {
            let mut managed_auth = serde_json::Map::new();
            if let Some(api_key) = auth_object
                .get("OPENAI_API_KEY")
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                managed_auth.insert(
                    "OPENAI_API_KEY".to_string(),
                    serde_json::Value::String(api_key.to_string()),
                );
            }
            serde_json::Value::Object(managed_auth)
        })
        .unwrap_or_else(|| serde_json::json!({}));
    let config_toml = settings_object
        .get("config")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let storage_config_toml = unified_history::strip_unified_session_history_config(config_toml)?;

    let stripped_common_config_toml = if let Some(common_toml) = common_config_toml {
        strip_codex_common_config_from_toml(&storage_config_toml, common_toml)?
    } else {
        storage_config_toml
    };
    let normalized_config_toml =
        strip_protected_top_level_sections_from_toml(&stripped_common_config_toml)?;
    // The projection owns `requires_openai_auth` outright, so storage must not
    // carry it: otherwise the editor would advertise a value the next apply
    // silently overrides — the exact confusion behind issue #394. The explicit
    // mode below is the sanctioned way to express intent.
    let normalized_config_toml =
        strip_active_provider_requires_openai_auth(&normalized_config_toml)?;

    let mut provider_settings = serde_json::json!({
        "auth": auth_value,
        "config": normalized_config_toml,
    });
    let model_catalog = normalize_codex_model_catalog_for_storage(settings_object);
    let catalog_models = codex_catalog_model_ids(model_catalog.as_ref());
    if let Some(model_catalog) = model_catalog {
        provider_settings["modelCatalog"] = model_catalog;
    }
    if let Some(auto_review_model_override) = validate_codex_auto_review_model_override(
        resolve_codex_auto_review_model_override(settings_object),
        &catalog_models,
        &normalized_config_toml,
    ) {
        provider_settings["autoReviewModelOverride"] =
            serde_json::Value::String(auto_review_model_override);
    }
    // Per-task auxiliary routes are user intent, not derived data. Preserve the
    // object verbatim so catalog saves, imports and provider copies cannot drop
    // it; the gateway validates individual entries when it loads the provider.
    if let Some(auxiliary_models) = normalize_codex_auxiliary_models_for_storage(settings_object) {
        provider_settings["auxiliaryModels"] = auxiliary_models;
    }
    if let Some(requires_openai_auth_mode) =
        resolve_codex_requires_openai_auth_mode(settings_object).as_storage_str()
    {
        provider_settings[CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY] =
            serde_json::Value::String(requires_openai_auth_mode.to_string());
    }
    // Model discovery is opt-in user intent for custom providers only: write
    // the canonical camelCase key when enabled and drop every spelling
    // otherwise (including snake_case input and official providers).
    if extract_codex_model_discovery_enabled(&restored_settings_value)
        && infer_codex_provider_category_from_settings(&provider_settings) != "official"
    {
        provider_settings[CODEX_MODEL_DISCOVERY_ENABLED_KEY] = serde_json::Value::Bool(true);
    }

    Ok(provider_settings)
}

fn normalize_codex_optional_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
}

fn normalize_codex_auxiliary_models_for_storage(
    settings_object: &serde_json::Map<String, serde_json::Value>,
) -> Option<serde_json::Value> {
    settings_object
        .get("auxiliaryModels")
        .filter(|value| value.is_object())
        .cloned()
}

fn resolve_codex_auto_review_model_override(
    settings_object: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    if let Some(top_level) = normalize_codex_optional_string(
        settings_object
            .get("autoReviewModelOverride")
            .or_else(|| settings_object.get("auto_review_model_override")),
    ) {
        return Some(top_level);
    }

    let models = settings_object
        .get("modelCatalog")
        .and_then(|catalog| catalog.get("models"))
        .and_then(|models| models.as_array())?;
    for item in models {
        if let Some(legacy) = normalize_codex_optional_string(
            item.get("autoReviewModelOverride")
                .or_else(|| item.get("auto_review_model_override")),
        ) {
            return Some(legacy);
        }
    }

    None
}

/// Collect the non-empty model ids declared in a Codex `modelCatalog`.
fn codex_catalog_model_ids(model_catalog: Option<&Value>) -> BTreeSet<String> {
    model_catalog
        .and_then(|catalog| catalog.get("models"))
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|item| item.get("model").and_then(Value::as_str))
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Resolve the effective provider-level auto-review override.
///
/// A non-empty `modelCatalog` defines the models the provider offers, so an
/// override that names neither a catalog model nor the config.toml top-level
/// default `model` is stale (the model was deleted, renamed, or refreshed) and
/// must be ignored. An empty catalog keeps the legacy behavior where an
/// override alone can still seed the default model.
fn validate_codex_auto_review_model_override(
    auto_review_model_override: Option<String>,
    catalog_models: &BTreeSet<String>,
    config_toml: &str,
) -> Option<String> {
    let override_model = auto_review_model_override?;
    if catalog_models.is_empty() || catalog_models.contains(&override_model) {
        return Some(override_model);
    }
    if extract_codex_top_level_model(config_toml).as_deref() == Some(override_model.as_str()) {
        return Some(override_model);
    }
    None
}

/// Top-level `model` of a Codex `config.toml`.
///
/// `pub(crate)` because the gateway router has to know a site's own default
/// model for the same reason the catalog publishes it: a bare request for that
/// model must reach the site that actually serves it.
pub(crate) fn extract_codex_top_level_model(config_toml: &str) -> Option<String> {
    let document = config_toml.parse::<toml_edit::DocumentMut>().ok()?;
    document
        .get("model")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Writes a canonical channel address/model into a Codex provider's `config`
/// TOML string. Used by the control plane so it never has to own Codex TOML
/// semantics (Hard Rule 15).
pub fn patch_provider_config_toml(
    existing: &str,
    base_url: Option<&str>,
    model: Option<&str>,
) -> Result<String, String> {
    use toml_edit::{DocumentMut, Item, Table, Value as TomlValue};
    let mut document = if existing.trim().is_empty() {
        DocumentMut::new()
    } else {
        existing
            .parse::<DocumentMut>()
            .map_err(|error| format!("Invalid TOML: {error}"))?
    };
    if let Some(model) = model {
        // Older Codex configs may pin the model inside `[chat]`; keep that
        // location when present, otherwise write the top-level key.
        let handled = document
            .get_mut("chat")
            .and_then(Item::as_table_mut)
            .filter(|chat| chat.contains_key("model"))
            .map(|chat| chat["model"] = Item::Value(TomlValue::from(model)))
            .is_some();
        if !handled {
            document["model"] = Item::Value(TomlValue::from(model));
        }
    }
    if let Some(base_url) = base_url {
        let provider_id = document
            .get("model_provider")
            .and_then(Item::as_str)
            .unwrap_or("custom")
            .to_string();
        if !document.contains_key("model_provider") {
            document["model_provider"] = Item::Value(TomlValue::from(provider_id.clone()));
        }
        if !document.contains_key("model_providers") {
            document["model_providers"] = Item::Table(Table::new());
        }
        let providers = document["model_providers"]
            .as_table_mut()
            .ok_or_else(|| "model_providers must be a table".to_string())?;
        if !providers.contains_key(&provider_id) {
            providers[&provider_id] = Item::Table(Table::new());
        }
        let table = providers[&provider_id]
            .as_table_mut()
            .ok_or_else(|| "model_provider entry must be a table".to_string())?;
        table["base_url"] = Item::Value(TomlValue::from(base_url));
        if !table.contains_key("name") {
            table["name"] = Item::Value(TomlValue::from("AI Toolbox"));
        }
        if !table.contains_key("wire_api") {
            table["wire_api"] = Item::Value(TomlValue::from("responses"));
        }
    }
    Ok(document.to_string())
}

/// Sets the default model in a Codex provider's `config` TOML string, keeping
/// a legacy `[chat].model` in sync when that table exists.
pub fn patch_default_model_in_config_toml(
    existing: &str,
    model_id: &str,
) -> Result<String, String> {
    use toml_edit::{DocumentMut, Item, Value as TomlValue};
    let mut document = if existing.trim().is_empty() {
        DocumentMut::new()
    } else {
        existing
            .parse::<DocumentMut>()
            .map_err(|error| format!("Invalid TOML: {error}"))?
    };
    document["model"] = Item::Value(TomlValue::from(model_id));
    if document.get("chat").is_some() {
        document["chat"]["model"] = Item::Value(TomlValue::from(model_id));
    }
    Ok(document.to_string())
}

/// Remove the default model pointer when the provider no longer has any models.
pub fn clear_default_model_in_config_toml(existing: &str) -> Result<String, String> {
    use toml_edit::DocumentMut;
    let mut document = if existing.trim().is_empty() {
        DocumentMut::new()
    } else {
        existing
            .parse::<DocumentMut>()
            .map_err(|error| format!("Invalid TOML: {error}"))?
    };
    document.as_table_mut().remove("model");
    if let Some(chat) = document.get_mut("chat").and_then(|item| item.as_table_mut()) {
        chat.remove("model");
    }
    Ok(document.to_string())
}

fn normalize_codex_model_catalog_for_storage(
    settings_object: &serde_json::Map<String, serde_json::Value>,
) -> Option<serde_json::Value> {
    let models = settings_object
        .get("modelCatalog")
        .and_then(|catalog| catalog.get("models"))
        .and_then(|models| models.as_array())?;
    let mut seen_keys = BTreeSet::new();
    let mut normalized_models = Vec::new();

    for item in models {
        let Some(model) = item
            .get("model")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|model| !model.is_empty())
        else {
            continue;
        };
        let display_name = item
            .get("displayName")
            .or_else(|| item.get("display_name"))
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        // Dedup by (model, displayName) so the same request model can appear
        // under multiple menu display names; fully identical rows still collapse.
        let dedup_key = (model.to_string(), display_name.clone());
        if !seen_keys.insert(dedup_key) {
            continue;
        }

        let mut normalized_item = serde_json::Map::new();
        normalized_item.insert(
            "model".to_string(),
            serde_json::Value::String(model.to_string()),
        );

        if let Some(display_name) = display_name.as_deref() {
            normalized_item.insert(
                "displayName".to_string(),
                serde_json::Value::String(display_name.to_string()),
            );
        }

        if let Some(context_window) = parse_codex_positive_u64(
            item.get("contextWindow")
                .or_else(|| item.get("context_window")),
        ) {
            normalized_item.insert(
                "contextWindow".to_string(),
                serde_json::Value::Number(serde_json::Number::from(context_window)),
            );
        }

        for key in ["supportsImage", "vision", "attachment"] {
            if let Some(value) = item.get(key).and_then(|value| value.as_bool()) {
                normalized_item.insert(key.to_string(), serde_json::Value::Bool(value));
            }
        }

        if let Some(modalities) = normalize_codex_model_catalog_modalities(item.get("modalities")) {
            normalized_item.insert("modalities".to_string(), modalities);
        }

        // Per-model reasoning-level override: preserve user-declared levels
        // (camelCase only — DB is the SSOT). Unknown values are dropped later
        // at catalog-generation time; here we only keep non-empty arrays so
        // the storage stays compact and round-trips cleanly.
        let reasoning_levels = item
            .get("reasoningLevels")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .map(str::trim)
                    .filter(|level| !level.is_empty())
                    .map(|level| serde_json::Value::String(level.to_string()))
                    .collect::<Vec<_>>()
            })
            .filter(|levels| !levels.is_empty());
        if let Some(levels) = reasoning_levels {
            normalized_item.insert(
                "reasoningLevels".to_string(),
                serde_json::Value::Array(levels),
            );
        }

        let default_reasoning_level = item
            .get("defaultReasoningLevel")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|level| !level.is_empty())
            .map(|level| serde_json::Value::String(level.to_string()));
        if let Some(default_level) = default_reasoning_level {
            normalized_item.insert("defaultReasoningLevel".to_string(), default_level);
        }

        // Per-model service (speed) tier ids: preserve user-declared ids
        // (camelCase only — DB is the SSOT). Unknown ids are dropped later at
        // catalog-generation time; here we only keep non-empty arrays so the
        // storage stays compact and round-trips cleanly. Reuses the shared
        // `normalize_codex_model_catalog_string_array` helper (same path as
        // modalities) instead of inlining the trim/filter/collect chain.
        if let Some(items) = normalize_codex_model_catalog_string_array(item.get("serviceTiers")) {
            normalized_item.insert("serviceTiers".to_string(), items);
        }

        normalized_models.push(serde_json::Value::Object(normalized_item));
    }

    if normalized_models.is_empty() {
        return None;
    }

    Some(serde_json::json!({ "models": normalized_models }))
}

fn normalize_codex_model_catalog_modalities(value: Option<&serde_json::Value>) -> Option<Value> {
    let object = value?.as_object()?;
    let mut normalized = serde_json::Map::new();

    for key in ["input", "output"] {
        if let Some(items) = normalize_codex_model_catalog_string_array(object.get(key)) {
            normalized.insert(key.to_string(), items);
        }
    }

    if normalized.is_empty() {
        return None;
    }

    Some(Value::Object(normalized))
}

fn normalize_codex_model_catalog_string_array(value: Option<&serde_json::Value>) -> Option<Value> {
    let items = value?.as_array()?;
    let normalized: Vec<Value> = items
        .iter()
        .filter_map(|item| item.as_str().map(str::trim))
        .filter(|item| !item.is_empty())
        .map(|item| Value::String(item.to_string()))
        .collect();

    if normalized.is_empty() {
        return None;
    }

    Some(Value::Array(normalized))
}

/// Modalities Codex's `InputModality` enum can deserialize; anything else is
/// dropped at generation time so a typo can never make Codex reject the whole
/// catalog file.
const CODEX_CATALOG_INPUT_MODALITIES: &[&str] = &["text", "image", "audio"];

/// Keep only the values Codex's `InputModality` enum can deserialize,
/// lowercased and trimmed; declaration order is preserved.
fn recognized_codex_catalog_input_modalities(modalities: &[String]) -> Vec<String> {
    modalities
        .iter()
        .map(|item| item.trim().to_ascii_lowercase())
        .filter(|item| CODEX_CATALOG_INPUT_MODALITIES.contains(&item.as_str()))
        .collect()
}

/// Final `input_modalities` for one generated catalog entry. Values Codex
/// cannot deserialize (the `video`/`pdf` some bundled presets declare) are
/// dropped so a single unknown value can never make Codex reject the whole
/// catalog file; an empty remainder falls back to the same text+image default
/// Codex applies when the field is omitted.
fn sanitize_codex_catalog_input_modalities(modalities: &[String]) -> Vec<String> {
    let recognized = recognized_codex_catalog_input_modalities(modalities);

    if recognized.is_empty() {
        return vec!["text".to_string(), "image".to_string()];
    }

    recognized
}

/// Per-row `input_modalities` override from a mapping row's `modalities.input`
/// (camelCase `modalities` only — DB is the SSOT). Unknown values are dropped
/// and lowercased; an empty remainder means the row did not declare anything
/// usable, so the preset/vendor chain stays in effect.
fn codex_catalog_input_modalities_override(
    value: Option<&serde_json::Value>,
) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    let declared: Vec<String> = items
        .iter()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect();
    let recognized = recognized_codex_catalog_input_modalities(&declared);

    if recognized.is_empty() {
        return None;
    }

    Some(recognized)
}

/// Effective `input_modalities` for one generated catalog entry, resolved
/// through a four-step chain (issue #368):
///
/// 1. The user's explicit per-row `modalities.input` declaration wins — it is
///    the only user-facing way to force text-only.
/// 2. When the bundled preset models declare image input for the id, that
///    declaration wins, still filtered down to Codex-supported modalities on
///    the way out (preset-only `video`/`pdf` values never reach the catalog).
/// 3. Same for a matched official vendor entry: an image declaration wins over
///    the other source's possibly stale text-only snapshot, because a visible
///    upstream error beats silently stripping user images.
/// 4. A known-but-text-only id (presets double as the confirmed-text-only
///    registry, e.g. `deepseek-chat`) keeps that declaration; a fully unknown
///    id fails open to text+image, matching Codex's own
///    `default_input_modalities` (the field omitted defaults to text+image).
///
/// Backend preset lookups read the compile-time bundled file only, so BOTH
/// data sources have the same release-time freshness — no source can claim
/// authority, which is why "any source declaring image wins" instead of a
/// linear priority that would let a stale snapshot re-strip user images.
fn codex_catalog_effective_input_modalities(
    spec: &CodexCatalogModelSpec,
    vendor_declared: Option<&serde_json::Value>,
) -> Vec<String> {
    // 1. Explicit per-row declaration wins.
    if let Some(declared) = spec.input_modalities.as_deref() {
        return sanitize_codex_catalog_input_modalities(declared);
    }

    let declares_image = |modalities: &[String]| {
        modalities
            .iter()
            .any(|item| item.eq_ignore_ascii_case("image"))
    };

    let preset_declared = crate::coding::preset_models::input_modalities_for_model_id(&spec.model);
    let vendor_declared = vendor_declared.and_then(|value| {
        let items = value.as_array()?;
        let modalities: Vec<String> = items
            .iter()
            .filter_map(|item| item.as_str().map(str::trim))
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect();
        (!modalities.is_empty()).then_some(modalities)
    });

    // 2/3. A source that declares image wins over the other source's
    // text-only snapshot.
    if let Some(preset) = preset_declared.as_ref() {
        if declares_image(preset) {
            return sanitize_codex_catalog_input_modalities(preset);
        }
    }
    if let Some(vendor) = vendor_declared.as_ref() {
        if declares_image(vendor) {
            return sanitize_codex_catalog_input_modalities(vendor);
        }
    }

    // 4. Known text-only id keeps its declaration; fully unknown fails open.
    if let Some(preset) = preset_declared {
        return sanitize_codex_catalog_input_modalities(&preset);
    }
    if let Some(vendor) = vendor_declared {
        return sanitize_codex_catalog_input_modalities(&vendor);
    }
    vec!["text".to_string(), "image".to_string()]
}

fn strip_protected_top_level_toml_keys(document: &mut toml_edit::DocumentMut) {
    for protected_key in PROTECTED_TOP_LEVEL_TOML_KEYS {
        document.as_table_mut().remove(protected_key);
    }

    let mut remove_features_table = false;
    if let Some(features_item) = document.as_table_mut().get_mut("features") {
        if let Some(features_table) = features_item.as_table_like_mut() {
            for protected_key in PROTECTED_FEATURE_TOML_KEYS {
                features_table.remove(protected_key);
            }
            remove_features_table = features_table.is_empty();
        }
    }
    if remove_features_table {
        document.as_table_mut().remove("features");
    }
}

fn merge_toml_tables(base: &mut toml_edit::Table, overlay: &toml_edit::Table) {
    for (key, overlay_item) in overlay.iter() {
        if let Some(base_item) = base.get_mut(key) {
            merge_toml_items(base_item, overlay_item);
        } else {
            base.insert(key, overlay_item.clone());
        }
    }
}

fn merge_toml_items(base: &mut toml_edit::Item, overlay: &toml_edit::Item) {
    match (base, overlay) {
        (toml_edit::Item::Table(base_table), toml_edit::Item::Table(overlay_table)) => {
            merge_toml_tables(base_table, overlay_table);
        }
        (base_item, overlay_item) => {
            *base_item = overlay_item.clone();
        }
    }
}

fn remove_managed_toml_fields(
    current_table: &mut toml_edit::Table,
    previous_table: &toml_edit::Table,
    preserve_protected_top_level_keys: bool,
) {
    let mut keys_to_remove = Vec::new();

    for (key, previous_item) in previous_table.iter() {
        let key_name = key.to_string();
        if preserve_protected_top_level_keys
            && PROTECTED_TOP_LEVEL_TOML_KEYS.contains(&key_name.as_str())
        {
            continue;
        }

        let should_remove_key = if let Some(current_item) = current_table.get_mut(key) {
            match previous_item {
                toml_edit::Item::Table(previous_child_table) => {
                    if let Some(current_child_table) = current_item.as_table_mut() {
                        remove_managed_toml_fields(
                            current_child_table,
                            previous_child_table,
                            false,
                        );
                        current_child_table.is_empty()
                    } else {
                        true
                    }
                }
                _ => true,
            }
        } else {
            false
        };

        if should_remove_key {
            keys_to_remove.push(key.to_string());
        }
    }

    for key in keys_to_remove {
        current_table.remove(&key);
    }
}

fn render_codex_config_document(document: &toml_edit::DocumentMut) -> String {
    let document_content = document.to_string();
    if document_content.trim_start().starts_with("#:schema") {
        document_content
    } else {
        format!("#:schema none\n{}", document_content)
    }
}

/// Provider-table auth fields the projection owns outright.
const CODEX_MANAGED_PROVIDER_AUTH_KEYS: [&str; 2] =
    ["requires_openai_auth", "experimental_bearer_token"];

/// Provider-table auth fields that are only ours to clear while the projection
/// manages the credential. They are *not* in [`CODEX_MANAGED_PROVIDER_AUTH_KEYS`]
/// because a provider without a managed key owns its own credential path
/// (`env_key` indirection, issue #330) and the line must stay.
const CODEX_CREDENTIAL_DEPENDENT_PROVIDER_KEYS: [&str; 1] = [CODEX_PROVIDER_ENV_KEY_FIELD];

/// Clear the projection-owned auth fields from the provider table the next
/// config activates.
///
/// [`remove_managed_toml_fields`] only deletes keys that `previous_managed`
/// actually contains, so a field survives on disk forever whenever the snapshot
/// was projected under a different rule than the apply that wrote the file. That
/// is not hypothetical: flipping `codex_preserve_official_auth_on_switch`
/// re-projects `previous_managed` with the *new* flag, which left both
/// `requires_openai_auth` and `experimental_bearer_token` on disk at once — the
/// exact 401 that cc-switch#7211 describes. Clearing them here makes the
/// outcome independent of `previous_managed` entirely, which is also what lets
/// an explicit `keep` work on a config whose line the user had hand-deleted
/// (issue #394).
///
/// Only the active table is touched: other provider tables in the user's file
/// are not ours to edit.
///
/// `manages_provider_credential` additionally clears the fields in
/// [`CODEX_CREDENTIAL_DEPENDENT_PROVIDER_KEYS`]. The projected `next` TOML cannot
/// express that decision on its own (an explicit `strip` mode removes
/// `requires_openai_auth` while the key still lands in `auth.json`), so the
/// caller passes it in from
/// [`codex_projection_manages_provider_credential`] — the same predicate the
/// projection uses to decide whether to strip `env_key`.
fn clear_managed_provider_auth_keys(
    document: &mut toml_edit::DocumentMut,
    next_managed_document: &toml_edit::DocumentMut,
    manages_provider_credential: bool,
) {
    let Some(provider_id) = active_codex_model_provider_id(next_managed_document)
        .or_else(|| active_codex_model_provider_id(document))
    else {
        return;
    };

    if let Some(provider_table) = document
        .as_table_mut()
        .get_mut("model_providers")
        .and_then(|item| item.as_table_like_mut())
        .and_then(|providers| providers.get_mut(&provider_id))
        .and_then(|item| item.as_table_like_mut())
    {
        for key in CODEX_MANAGED_PROVIDER_AUTH_KEYS {
            provider_table.remove(key);
        }
        if manages_provider_credential {
            for key in CODEX_CREDENTIAL_DEPENDENT_PROVIDER_KEYS {
                provider_table.remove(key);
            }
        }
    }
}

fn build_written_codex_config_toml(
    existing_config_toml: &str,
    previous_managed_config_toml: Option<&str>,
    next_managed_config_toml: &str,
    manages_provider_credential: bool,
) -> Result<String, String> {
    let mut current_document = parse_toml_document(existing_config_toml, "existing config.toml")?;
    let mut next_managed_document =
        parse_toml_document(next_managed_config_toml, "new config.toml")?;
    strip_protected_top_level_toml_keys(&mut next_managed_document);

    if let Some(previous_managed_config_toml) = previous_managed_config_toml {
        let mut previous_managed_document =
            parse_toml_document(previous_managed_config_toml, "previous managed config.toml")?;
        strip_protected_top_level_toml_keys(&mut previous_managed_document);
        remove_managed_toml_fields(
            current_document.as_table_mut(),
            previous_managed_document.as_table(),
            true,
        );
    }

    // The projection owns the provider auth fields, so clear them from the table
    // the next config activates before merging: the diff above can only remove
    // keys that `previous_managed` happened to contain.
    clear_managed_provider_auth_keys(
        &mut current_document,
        &next_managed_document,
        manages_provider_credential,
    );

    merge_toml_tables(
        current_document.as_table_mut(),
        next_managed_document.as_table(),
    );

    Ok(render_codex_config_document(&current_document))
}

fn build_managed_codex_config(
    provider_settings_config: &str,
    common_toml: Option<&str>,
    feature_overrides: &[(&'static str, bool)],
) -> Result<String, String> {
    let provider_config = parse_codex_settings_config(provider_settings_config)?;
    let provider_toml = provider_config
        .get("config")
        .and_then(|value| value.as_str())
        .unwrap_or("");

    let merged_toml = if let Some(common_toml) = common_toml {
        if !common_toml.trim().is_empty() {
            append_toml_configs(provider_toml, common_toml)?
        } else {
            provider_toml.to_string()
        }
    } else {
        provider_toml.to_string()
    };

    let mut managed_document = parse_toml_document(&merged_toml, "managed config")?;
    strip_protected_top_level_toml_keys(&mut managed_document);
    // Applied last so a compatibility override always wins over the provider
    // and common config; Codex would otherwise reject the provider's requests.
    apply_codex_feature_overrides(&mut managed_document, feature_overrides);
    Ok(managed_document.to_string())
}

/// Write managed `[features]` keys into the projected config.
///
/// `[features]` is not a protected section except for `features.plugins`
/// (stripped earlier), so these keys stay part of the managed snapshot and are
/// removed again by the `previous_managed` diff when the user switches
/// providers.
fn apply_codex_feature_overrides(
    document: &mut toml_edit::DocumentMut,
    feature_overrides: &[(&'static str, bool)],
) {
    if feature_overrides.is_empty() {
        return;
    }
    let Some(features_table) = document
        .as_table_mut()
        .entry("features")
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_like_mut()
    else {
        log::warn!(
            "[Codex] config.toml [features] is not a table; managed feature overrides skipped"
        );
        return;
    };
    for (key, enabled) in feature_overrides {
        features_table.insert(*key, toml_edit::value(*enabled));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexCatalogModelSpec {
    model: String,
    /// Explicit user value only (falls back to `model` for the neutral
    /// template; official vendor catalog entries keep their own display name).
    display_name: Option<String>,
    /// Explicit user value only. Unset rows fall back to the config's top-level
    /// `model_context_window`, then the bundled preset models' `contextLimit`,
    /// then Codex's neutral 272k default; official vendor catalog entries keep
    /// the vendor's declared window.
    context_window: Option<u64>,
    auto_review_model_override: Option<String>,
    /// Per-row override for the generated catalog's `supported_reasoning_levels`.
    /// When omitted the neutral template keeps its 6-level default; official
    /// vendor entries keep the vendor's declared levels.
    reasoning_levels: Option<Vec<String>>,
    /// Per-row override for the generated catalog's `default_reasoning_level`.
    /// Only meaningful together with `reasoning_levels`; when absent the
    /// template default is kept if still supported, otherwise the highest
    /// declared level wins.
    default_reasoning_level: Option<String>,
    /// Per-row override for the generated catalog's `service_tiers` (speed
    /// tiers like Fast/Ultrafast). Stored as bare tier ids; the catalog
    /// generator expands them to `{ id, name, description }` objects. When
    /// omitted the neutral template writes an empty array (no tier advertised,
    /// matching cc-switch's safe default); official vendor entries keep the
    /// vendor's declared tiers.
    service_tiers: Option<Vec<String>>,
    /// Per-row override for the generated catalog's `input_modalities`,
    /// sourced from the mapping row's `modalities.input`. `Some` values are
    /// pre-filtered to modalities Codex understands; when omitted the entry
    /// falls back to the preset/vendor chain, also filtered to Codex-supported
    /// modalities before the catalog is written.
    input_modalities: Option<Vec<String>>,
}

/// Canonical reasoning effort levels Codex understands, with the descriptions
/// the official models.json uses. `none` disables thinking. `persistent` is a
/// continuous work mode (Codex maps ordinary requests to
/// `reasoning.effort="disabled"`), not a depth tier above `ultra`, so it is
/// listed last but must never be picked as an implicit default. Its
/// description is the one Codex's official gpt-6.3-astra entry carries
/// (mirrored by magpie's `persistentDescription`). Source:
/// codex-rs/models-manager/models.json.
const CODEX_REASONING_LEVEL_DESCRIPTIONS: &[(&str, &str)] = &[
    ("none", "Disable Thinking"),
    ("minimal", "Minimal reasoning"),
    ("low", "Fast responses with lighter reasoning"),
    (
        "medium",
        "Balances speed and reasoning depth for everyday tasks",
    ),
    ("high", "Greater reasoning depth for complex problems"),
    ("xhigh", "Extra high reasoning depth for complex problems"),
    ("max", "Maximum reasoning depth for the hardest problems"),
    ("ultra", "Maximum reasoning with automatic task delegation"),
    (CODEX_PERSISTENT_EFFORT, CODEX_PERSISTENT_DESCRIPTION),
];

/// Effort id Codex's catalog uses for Persistent Mode.
const CODEX_PERSISTENT_EFFORT: &str = "persistent";

/// Official description Codex's models.json gives the `persistent` level on
/// gpt-6.3-astra. Source: Codex models.json, mirrored by magpie.
const CODEX_PERSISTENT_DESCRIPTION: &str = "Keep working on long-running tasks";

fn codex_reasoning_level_description(effort: &str) -> Option<&'static str> {
    CODEX_REASONING_LEVEL_DESCRIPTIONS
        .iter()
        .find(|(candidate, _)| *candidate == effort)
        .map(|(_, description)| *description)
}

/// Canonical service (speed) tiers Codex understands, mirroring the entries
/// the official gpt-5.5 catalog declares. Each tier is emitted into a model's
/// `service_tiers` array as `{ id, name, description }`. Only these ids are
/// recognized; user-declared values are filtered to this set so a typo can
/// never produce a tier Codex would reject. Source: codex-rs/models-manager.
const CODEX_SERVICE_TIER_ENTRIES: &[(&str, &str, &str)] = &[
    ("priority", "Fast", "1.5x speed, increased usage"),
    (
        "ultrafast",
        "Ultrafast",
        "The fastest available responses for latency-sensitive work.",
    ),
];

/// Build a `service_tiers` array from user-declared tier ids. Unknown ids are
/// dropped so a typo can never produce a tier Codex would reject; the result
/// preserves canonical order (Fast before Ultrafast) regardless of input order.
fn codex_service_tiers_value(ids: &[String]) -> Value {
    let entries: Vec<Value> = CODEX_SERVICE_TIER_ENTRIES
        .iter()
        .filter(|(id, _, _)| ids.iter().any(|candidate| candidate == id))
        .map(|(id, name, description)| {
            serde_json::json!({ "id": id, "name": name, "description": description })
        })
        .collect();
    serde_json::json!(entries)
}

/// User-declared levels reduced to the canonical efforts Codex understands,
/// in canonical (lowest → highest) order regardless of declaration order.
/// Unknown efforts are dropped so a typo can never produce an entry Codex
/// would reject.
fn codex_canonical_efforts(levels: &[String]) -> Vec<&str> {
    CODEX_REASONING_LEVEL_DESCRIPTIONS
        .iter()
        .filter(|(effort, _)| levels.iter().any(|candidate| candidate == effort))
        .map(|(effort, _)| *effort)
        .collect()
}

/// Build a `supported_reasoning_levels` array from user-declared effort values.
fn codex_supported_reasoning_levels(levels: &[String]) -> Value {
    let entries: Vec<Value> = codex_canonical_efforts(levels)
        .into_iter()
        .map(|effort| {
            let description = codex_reasoning_level_description(effort)
                .expect("canonical effort always has a description");
            serde_json::json!({ "effort": effort, "description": description })
        })
        .collect();
    serde_json::json!(entries)
}

/// Pick the implicit default reasoning level when neither an explicit user
/// default nor the template default applies. `persistent` is a continuous
/// work mode, not a depth tier, so the highest real level wins; it is only
/// used when it is the sole declared level. Empty input yields `None`.
fn codex_implicit_default_reasoning_level<'a>(canonical: &[&'a str]) -> Option<&'a str> {
    canonical
        .iter()
        .rev()
        .find(|level| **level != CODEX_PERSISTENT_EFFORT)
        .copied()
        .or_else(|| canonical.last().copied())
}

/// Apply a per-model reasoning-level override onto a catalog entry. Returns
/// true when the override was applied. `template_default` is the base entry's
/// `default_reasoning_level` (from the neutral template or an official vendor
/// entry) used as the fallback when the user did not declare one explicitly.
fn apply_codex_reasoning_level_override(
    entry_obj: &mut serde_json::Map<String, Value>,
    template_default: Option<&str>,
    spec: &CodexCatalogModelSpec,
) -> bool {
    let Some(levels) = spec.reasoning_levels.as_deref() else {
        return false;
    };
    let canonical = codex_canonical_efforts(levels);
    if canonical.is_empty() {
        return false;
    }
    let supported = codex_supported_reasoning_levels(levels);
    entry_obj.insert("supported_reasoning_levels".to_string(), supported);

    // Default: explicit user value wins; otherwise keep the template default
    // when it is still supported; otherwise fall back to the highest supported
    // depth (skipping `persistent`, which is a mode rather than a depth tier).
    // All candidates are validated against the canonical set so the default
    // can never reference a dropped effort.
    let default_level = spec
        .default_reasoning_level
        .as_deref()
        .filter(|level| canonical.contains(level))
        .or_else(|| template_default.filter(|level| canonical.contains(level)))
        .or_else(|| codex_implicit_default_reasoning_level(&canonical));
    if let Some(default_level) = default_level {
        entry_obj.insert(
            "default_reasoning_level".to_string(),
            serde_json::json!(default_level),
        );
    }
    true
}

/// Whether Codex's official models.json offers Persistent Mode for this model.
///
/// Currently only `gpt-6.3-astra` (and its dated snapshots) does. The model id
/// is normalized like cc-switch: trim, drop a `[1M]`/`[1m]` suffix, keep the
/// segment after the last `/`, and compare case-insensitively.
fn codex_model_officially_offers_persistent(model: &str) -> bool {
    let trimmed = model.trim();
    let without_suffix = trimmed
        .strip_suffix("[1M]")
        .or_else(|| trimmed.strip_suffix("[1m]"))
        .unwrap_or(trimmed);
    let segment = without_suffix.rsplit('/').next().unwrap_or(without_suffix);
    let normalized = segment.to_ascii_lowercase();
    normalized == "gpt-6.3-astra" || normalized.starts_with("gpt-6.3-astra-")
}

/// Canonical `supported_reasoning_levels` entry for Persistent Mode.
fn codex_persistent_level_value() -> Value {
    serde_json::json!({
        "effort": CODEX_PERSISTENT_EFFORT,
        "description": CODEX_PERSISTENT_DESCRIPTION,
    })
}

fn codex_entry_lists_persistent_level(entry_obj: &serde_json::Map<String, Value>) -> bool {
    entry_obj
        .get("supported_reasoning_levels")
        .and_then(Value::as_array)
        .is_some_and(|levels| {
            levels.iter().any(|level| {
                level.get("effort").and_then(Value::as_str) == Some(CODEX_PERSISTENT_EFFORT)
            })
        })
}

/// `model_messages.persistent_turn_budget` as Codex's official gpt-6.3-astra
/// entry declares it (openai/codex rust-v0.177.4 models-manager/models.json),
/// copied verbatim from magpie's `withPersistentTurnBudget`.
fn codex_persistent_turn_budget_value() -> Value {
    serde_json::json!({
        "instructions": "# Instructions\n\nBe extremely persistent. Use your 24-hour time budget fully to produce the best answer you can. Keep improving and verifying your work before submitting your final answer.\n\nBefore ending your turn, ask yourself what you would do next if the user simply replied \u{201c}keep going.\u{201d} If that would meaningfully improve, complete, or verify the requested result and is within scope, do it now and reassess.\n\nYou will be given a deadline to complete your task. Make sure to be as thorough as possible within that time budget. You can use clock.curr_time to check current time after long periods of thinking.",
        "deadline_template": "The task deadline is {{ deadline }}.",
        "budget_seconds": 86400,
        "refresh_interval_seconds": 43200
    })
}

/// Add the catalog fields Codex pairs with the `persistent` level: the
/// `clock` experimental tool and `model_messages.persistent_turn_budget`.
/// Only entries that list `persistent` are touched; existing tool lists and
/// other `model_messages` fields are preserved, and an existing
/// `persistent_turn_budget` is kept as is. Returns whether the entry changed.
fn codex_apply_persistent_catalog_fields(
    entry_obj: &mut serde_json::Map<String, Value>,
) -> bool {
    if !codex_entry_lists_persistent_level(entry_obj) {
        return false;
    }
    let mut changed = false;

    match entry_obj.get_mut("experimental_supported_tools") {
        Some(Value::Array(tools)) => {
            if !tools.iter().any(|tool| tool.as_str() == Some("clock")) {
                tools.push(Value::String("clock".to_string()));
                changed = true;
            }
        }
        _ => {
            entry_obj.insert(
                "experimental_supported_tools".to_string(),
                serde_json::json!(["clock"]),
            );
            changed = true;
        }
    }

    match entry_obj.get_mut("model_messages") {
        Some(Value::Object(messages)) => {
            if !messages.contains_key("persistent_turn_budget") {
                messages.insert(
                    "persistent_turn_budget".to_string(),
                    codex_persistent_turn_budget_value(),
                );
                changed = true;
            }
        }
        _ => {
            entry_obj.insert(
                "model_messages".to_string(),
                serde_json::json!({
                    "persistent_turn_budget": codex_persistent_turn_budget_value(),
                }),
            );
            changed = true;
        }
    }

    changed
}

fn parse_codex_positive_u64(value: Option<&Value>) -> Option<u64> {
    match value {
        Some(Value::Number(number)) => number.as_u64().filter(|value| *value > 0),
        Some(Value::String(text)) => text.trim().parse::<u64>().ok().filter(|value| *value > 0),
        _ => None,
    }
}

/// Codex 内置模型目录（codex-rs/models-manager/models.json）中每条 entry
/// 统一使用 272000 作为上下文窗口。当 ai-toolbox 的 provider 设置中
/// 既没有显式填写模型 contextWindow、也没有在 config.toml 设置顶层
/// `model_context_window`、预设模型也查不到该 id 时，以此值兜底，避免用
/// 武断的 128k 把模型上下文窗口压缩到比 Codex 默认更小。来源：
/// codex-rs/models-manager/models.json。
const CODEX_DEFAULT_CONTEXT_WINDOW: u64 = 272_000;

fn extract_codex_top_level_u64(config_toml: &str, field: &str) -> Option<u64> {
    let document = config_toml.parse::<toml_edit::DocumentMut>().ok()?;
    document
        .get(field)
        .and_then(|item| item.as_integer())
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| *value > 0)
}

/// Context window resolved for one generated catalog entry.
struct CodexCatalogContextWindow {
    window: u64,
    /// Whether the value came from a real declaration: an explicit mapping row,
    /// the managed config's top-level `model_context_window`, or the bundled
    /// preset models. Only declared values are written as `max_context_window`.
    ///
    /// Codex clamps its own config-level `model_context_window` override to the
    /// catalog entry's `max_context_window` (`models-manager/src/model_info.rs`,
    /// `with_config_overrides`). Writing the neutral 272k fallback into the max
    /// field therefore pins every unknown model to 272k forever — editing
    /// `config.toml` appears to do nothing. Omitting the max for fallback
    /// entries keeps that escape hatch usable while explicit values still cap
    /// overrides at the declared window.
    declared: bool,
}

/// Resolve the context window for one catalog entry.
///
/// Precedence: explicit mapping row (`contextWindow`) → the config's top-level
/// `model_context_window` → the bundled preset models' `contextLimit` → Codex's
/// built-in 272k default.
fn resolve_codex_catalog_context_window(
    spec: &CodexCatalogModelSpec,
    configured_default: Option<u64>,
) -> CodexCatalogContextWindow {
    if let Some(window) = spec.context_window {
        return CodexCatalogContextWindow {
            window,
            declared: true,
        };
    }
    if let Some(window) = configured_default {
        return CodexCatalogContextWindow {
            window,
            declared: true,
        };
    }
    if let Some(window) = crate::coding::preset_models::context_limit_for_model_id(&spec.model) {
        return CodexCatalogContextWindow {
            window,
            declared: true,
        };
    }
    CodexCatalogContextWindow {
        window: CODEX_DEFAULT_CONTEXT_WINDOW,
        declared: false,
    }
}

fn codex_catalog_model_specs(
    provider_settings_config: &Value,
    config_toml: &str,
) -> Vec<CodexCatalogModelSpec> {
    let settings_object = provider_settings_config.as_object();
    let models = provider_settings_config
        .get("modelCatalog")
        .and_then(|catalog| catalog.get("models"))
        .and_then(|models| models.as_array());

    // Dedup user mapping rows by (model, displayName) so the same request
    // model can appear under multiple menu display names (e.g. "luna" and
    // "terra" both pointing at terra). Fully identical rows still collapse.
    let mut seen_keys = BTreeSet::new();
    // Track every model already present in specs (by model id, ignoring
    // display name) so the auto-review fallback below only seeds the default
    // model when it is genuinely absent from the user's mapping.
    let mut seen_models = BTreeSet::new();
    let mut specs = Vec::new();

    if let Some(models) = models {
        for item in models {
            let Some(model) = item
                .get("model")
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|model| !model.is_empty())
            else {
                continue;
            };

            let display_name = item
                .get("displayName")
                .or_else(|| item.get("display_name"))
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);

            let dedup_key = (model.to_string(), display_name.clone());
            if !seen_keys.insert(dedup_key) {
                continue;
            }
            seen_models.insert(model.to_string());

            let context_window = parse_codex_positive_u64(
                item.get("contextWindow")
                    .or_else(|| item.get("context_window")),
            );

            let reasoning_levels = item
                .get("reasoningLevels")
                .or_else(|| item.get("reasoning_levels"))
                .and_then(|value| value.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .map(str::trim)
                        .filter(|level| !level.is_empty())
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .filter(|levels| !levels.is_empty());
            let default_reasoning_level = item
                .get("defaultReasoningLevel")
                .or_else(|| item.get("default_reasoning_level"))
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|level| !level.is_empty())
                .map(str::to_string);

            let service_tiers = item
                .get("serviceTiers")
                .or_else(|| item.get("service_tiers"))
                .and_then(|value| value.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .map(str::trim)
                        .filter(|tier| !tier.is_empty())
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .filter(|tiers| !tiers.is_empty());

            let input_modalities = codex_catalog_input_modalities_override(
                item.get("modalities")
                    .and_then(|modalities| modalities.get("input")),
            );

            specs.push(CodexCatalogModelSpec {
                model: model.to_string(),
                display_name,
                context_window,
                auto_review_model_override: None,
                reasoning_levels,
                default_reasoning_level,
                service_tiers,
                input_modalities,
            });
        }
    }

    // A non-empty catalog is the source of truth for the provider's models: a
    // stale override left behind by a deleted or renamed model must not leak
    // into the generated catalog. Validate after collecting `seen_models` so
    // the check uses the exact model set the catalog publishes.
    let auto_review_model_override = settings_object.and_then(|object| {
        validate_codex_auto_review_model_override(
            resolve_codex_auto_review_model_override(object),
            &seen_models,
            config_toml,
        )
    });
    for spec in specs.iter_mut() {
        spec.auto_review_model_override = auto_review_model_override.clone();
    }

    // Auto-review override is provider-level and is read from the *current*
    // session model entry. Always ensure that model exists in the generated
    // catalog (seed when mapping is empty; append when default model is missing
    // from mapping) so Codex can resolve the override.
    if let Some(auto_review_model_override) = auto_review_model_override.as_ref() {
        let default_model = extract_codex_top_level_model(config_toml)
            .unwrap_or_else(|| auto_review_model_override.clone());
        if seen_models.insert(default_model.clone()) {
            specs.push(CodexCatalogModelSpec {
                model: default_model.clone(),
                display_name: None,
                context_window: None,
                auto_review_model_override: Some(auto_review_model_override.clone()),
                reasoning_levels: None,
                default_reasoning_level: None,
                service_tiers: None,
                input_modalities: None,
            });
        }
    }

    specs
}

/// Display name for one catalog entry: the user's explicit `displayName`, else the
/// preset-models name registered for that model id, else the raw id.
///
/// The middle step matters for models that only exist as an id — a provider's own
/// default model and mapping rows without a display name — because Codex's UIs
/// otherwise list `gpt-6-astra` even though a readable name exists.
fn codex_catalog_display_name(spec: &CodexCatalogModelSpec) -> String {
    spec.display_name
        .clone()
        .or_else(|| crate::coding::preset_models::display_name_for_model_id(&spec.model))
        .unwrap_or_else(|| spec.model.clone())
}

/// Which tool surface a generated catalog may advertise.
///
/// `Full` keeps the neutral template: Codex may emit its private tool types
/// (`custom` freeform apply_patch, `tool_search`, `namespace` multi-agent).
/// That is safe behind AI Toolbox's local gateway, which flattens them, and on
/// upstreams that implement the complete Codex Responses contract.
///
/// `NativeSafe` is for a provider Codex talks to directly when the upstream
/// validates `tools[].type` against a closed enum (Volcengine Ark, MiMo, …).
/// The catalog must not make Codex emit the private types, so only `function`
/// plus the widely supported `web_search` tool remain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CodexCatalogToolProfile {
    Full,
    NativeSafe,
}

fn codex_model_catalog_entry(
    spec: &CodexCatalogModelSpec,
    index: usize,
    configured_default_context_window: Option<u64>,
    tool_profile: CodexCatalogToolProfile,
) -> Value {
    let display_name = codex_catalog_display_name(spec);
    let context_window =
        resolve_codex_catalog_context_window(spec, configured_default_context_window);
    let context_window_value = context_window.window;
    let context_window_is_declared = context_window.declared;
    let mut entry = serde_json::json!({
        "slug": spec.model.as_str(),
        "display_name": display_name.as_str(),
        "description": display_name.as_str(),
        "default_reasoning_level": "medium",
        "supported_reasoning_levels": [
            { "effort": "low", "description": "Fast responses with lighter reasoning" },
            { "effort": "medium", "description": "Balances speed and reasoning depth for everyday tasks" },
            { "effort": "high", "description": "Greater reasoning depth for complex problems" },
            { "effort": "xhigh", "description": "Extra high reasoning depth for complex problems" },
            { "effort": "max", "description": "Maximum reasoning depth for the hardest problems" },
            { "effort": "ultra", "description": "Maximum reasoning with automatic task delegation" }
        ],
        "shell_type": "unified_exec",
        "visibility": "list",
        "supported_in_api": true,
        "priority": 1000 + index,
        "base_instructions": "You are Codex, a coding agent. Follow the user's instructions and use tools carefully.",
        "model_messages": {
            "instructions_template": "You are Codex, a coding agent. Follow the user's instructions and use tools carefully.",
            "instructions_variables": {
                "personality_default": "",
                "personality_friendly": "",
                "personality_pragmatic": ""
            }
        },
        "supports_reasoning_summaries": true,
        "default_reasoning_summary": "none",
        "support_verbosity": true,
        "default_verbosity": "low",
        "apply_patch_tool_type": "freeform",
        "web_search_tool_type": "text_and_image",
        "truncation_policy": {
            "mode": "tokens",
            "limit": 10000
        },
        "supports_parallel_tool_calls": true,
        "supports_image_detail_original": true,
        "context_window": context_window_value,
        "max_context_window": context_window_value,
        "effective_context_window_percent": 95,
        "experimental_supported_tools": [],
        "input_modalities": ["text", "image"],
        "supports_search_tool": true
    });

    if let Some(auto_review_model_override) = &spec.auto_review_model_override {
        entry["auto_review_model_override"] =
            serde_json::Value::String(auto_review_model_override.clone());
    }

    // Per-row modality override through the shared four-step chain; absent
    // per-row/preset declarations keep the neutral template's fail-open
    // text+image default.
    if let Some(entry_obj) = entry.as_object_mut() {
        if !context_window_is_declared {
            // No declared window (272k fallback): omit the max so Codex's own
            // top-level `model_context_window` override is not clamped back
            // down to 272k (models-manager::with_config_overrides).
            entry_obj.remove("max_context_window");
        }
        entry_obj.insert(
            "input_modalities".to_string(),
            serde_json::json!(codex_catalog_effective_input_modalities(spec, None)),
        );
        // Models Codex's official catalog offers Persistent Mode for get the
        // persistent level in the Full profile's base levels. NativeSafe keeps
        // the neutral levels (strict native providers may reject `clock`).
        let offers_official_persistent = tool_profile == CodexCatalogToolProfile::Full
            && codex_model_officially_offers_persistent(&spec.model);
        if offers_official_persistent {
            if let Some(levels) = entry_obj
                .get_mut("supported_reasoning_levels")
                .and_then(Value::as_array_mut)
            {
                levels.push(codex_persistent_level_value());
            }
        }
        let reasoning_overridden =
            apply_codex_reasoning_level_override(entry_obj, Some("medium"), spec);
        if offers_official_persistent
            && reasoning_overridden
            && !codex_entry_lists_persistent_level(entry_obj)
        {
            // A row that declares reasoningLevels replaces the whole table
            // (cc-switch keep_official_persistent_level): put the official
            // persistent level back without touching the computed default.
            if let Some(levels) = entry_obj
                .get_mut("supported_reasoning_levels")
                .and_then(Value::as_array_mut)
            {
                levels.push(codex_persistent_level_value());
            }
        }
        if tool_profile == CodexCatalogToolProfile::Full {
            codex_apply_persistent_catalog_fields(entry_obj);
        }
        // Per-model service (speed) tiers: when the spec declares tiers they
        // are emitted as full {id,name,description} objects; otherwise the
        // neutral template advertises no speed tier (empty array, matching
        // cc-switch's safe default so a third-party provider never falsely
        // claims a tier it does not honor).
        let service_tiers = spec
            .service_tiers
            .as_deref()
            .map(codex_service_tiers_value)
            .unwrap_or_else(|| serde_json::json!([]));
        entry_obj.insert("service_tiers".to_string(), service_tiers);

        if tool_profile == CodexCatalogToolProfile::NativeSafe {
            // Codex decides which private tool types to send from these fields:
            //   * `apply_patch_tool_type` -> a `custom` freeform tool
            //   * `supports_search_tool`  -> a `tool_search` tool
            //   * `multi_agent_version`   -> `namespace` tool wrappers
            // None of those exist in a third-party Responses gateway's ToolType
            // enum, and the request is rejected before the model runs. Drop
            // them and keep only `function` plus the widely supported
            // `web_search` tool (enabled by the user's config, not the catalog).
            entry_obj.remove("apply_patch_tool_type");
            entry_obj.remove("web_search_tool_type");
            entry_obj.remove("default_verbosity");
            entry_obj.insert("supports_search_tool".to_string(), serde_json::json!(false));
            entry_obj.insert(
                "multi_agent_version".to_string(),
                serde_json::Value::String("disabled".to_string()),
            );
            entry_obj.insert("support_verbosity".to_string(), serde_json::json!(false));
            entry_obj.insert(
                "supports_parallel_tool_calls".to_string(),
                serde_json::json!(false),
            );
            entry_obj.insert(
                "supports_image_detail_original".to_string(),
                serde_json::json!(false),
            );
        }
    }

    entry
}

fn codex_model_catalog_from_specs(
    specs: &[CodexCatalogModelSpec],
    configured_default_context_window: Option<u64>,
    tool_profile: CodexCatalogToolProfile,
) -> Value {
    let models: Vec<Value> = specs
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            codex_model_catalog_entry(spec, index, configured_default_context_window, tool_profile)
        })
        .collect();

    serde_json::json!({ "models": models })
}

/// Priority base of the rows aggregate mode promotes into Codex's picker.
///
/// Codex takes the five lowest-priority `visibility = "list"` entries as its
/// `spawn_agent` model hints, so the promoted bare names start here and the
/// per-site slugs follow them.
const PROMOTED_BARE_MODEL_PRIORITY_BASE: u64 = 1000;

/// Priority base of the hidden bare-name aliases.
///
/// They sit far after every visible row: hidden entries can never win a hint
/// slot (Codex filters on visibility first), and keeping them last also keeps
/// the publication order stable for `model_only` numbering.
const HIDDEN_ALIAS_PRIORITY_BASE: u64 = 9000;

/// One `(site, model)` entry for the aggregate-mode catalog.
#[derive(Debug)]
struct AggregateCatalogEntry {
    /// The configured aggregate slug — what Codex shows and sends back verbatim.
    slug: String,
    /// The real upstream model id behind `slug` (`entry.slug` carries the site
    /// prefix under `site_model` naming). Official catalog capabilities such as
    /// Persistent Mode are keyed on the upstream model, not the aggregate slug,
    /// so `aggregate_catalog_from_entries` reads them from this field.
    upstream_model: String,
    /// Site that owns this entry; `None` for the hidden bare-name aliases, which
    /// are addressable but advertise no auto-review override. Used while
    /// building the catalog to turn the provider-level bare auto-review model id
    /// into the exact aggregate slug the same site publishes for that model.
    site_id: Option<String>,
    /// `<site label> · <model>` for the model picker.
    display_name: String,
    /// Hidden entries are addressable but never listed: Codex's spawn_agent
    /// resolves exact slugs, while `visibility = "hide"` keeps them out of the
    /// picker and out of the first-5 model hint list.
    hidden: bool,
    /// Explicit catalog priority. Promoted bare names take the lowest values so
    /// they win Codex's first five `spawn_agent` model hints; every other entry
    /// follows in publication order.
    priority: u64,
    /// Explicit per-row mapping value, passed through to the catalog entry.
    context_window: Option<u64>,
    /// The site config's top-level `model_context_window`, used when the row
    /// itself declares no window. Carried per entry because aggregate mode
    /// publishes rows from several sites with different configs.
    configured_context_window: Option<u64>,
    reasoning_levels: Option<Vec<String>>,
    default_reasoning_level: Option<String>,
    service_tiers: Option<Vec<String>>,
    input_modalities: Option<Vec<String>>,
    auto_review_model_override: Option<String>,
}

/// Build the aggregate-mode catalog: one entry per `(site, upstream model)`
/// pair, with the site encoded into the slug so the gateway can route on it,
/// plus the bare names the user promoted into Codex's model picker.
///
/// Reuses `codex_model_catalog_entry` so every non-slug field (reasoning
/// levels, tool support, truncation policy, modality, …) stays identical to
/// the single-provider catalog, then overwrites `priority` from the entry
/// itself: Codex takes the five lowest-priority `visibility = "list"` entries
/// as its `spawn_agent` model hints, and the promoted bare names have to win
/// those slots over the per-site slugs.
fn aggregate_catalog_from_entries(entries: &[AggregateCatalogEntry]) -> Value {
    let models: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let spec = CodexCatalogModelSpec {
                model: entry.slug.clone(),
                display_name: Some(entry.display_name.clone()),
                context_window: entry.context_window,
                auto_review_model_override: entry.auto_review_model_override.clone(),
                reasoning_levels: entry.reasoning_levels.clone(),
                default_reasoning_level: entry.default_reasoning_level.clone(),
                service_tiers: entry.service_tiers.clone(),
                input_modalities: entry.input_modalities.clone(),
            };
            let mut value = codex_model_catalog_entry(
                &spec,
                index,
                entry.configured_context_window,
                CodexCatalogToolProfile::Full,
            );
            if let Some(object) = value.as_object_mut() {
                // `spec.model` is the aggregate slug, which under `site_model`
                // naming carries a site prefix (`site-a.gpt-6.3-astra`). Judge
                // Persistent Mode against the real upstream model instead so
                // the visible site row gets the official persistent level and
                // its clock/turn-budget fields, exactly like a single-provider
                // catalog. Non-official rows keep whatever the template or an
                // explicit row override already produced.
                if codex_model_officially_offers_persistent(&entry.upstream_model) {
                    if !codex_entry_lists_persistent_level(object) {
                        if let Some(levels) = object
                            .get_mut("supported_reasoning_levels")
                            .and_then(Value::as_array_mut)
                        {
                            levels.push(codex_persistent_level_value());
                        }
                    }
                    codex_apply_persistent_catalog_fields(object);
                }
                if entry.hidden {
                    object.insert(
                        "visibility".to_string(),
                        serde_json::Value::String("hide".to_string()),
                    );
                }
                object.insert("priority".to_string(), serde_json::json!(entry.priority));
            }
            value
        })
        .collect();

    serde_json::json!({ "models": models })
}

/// Model specs one aggregate site contributes to the catalog.
///
/// Reuses the single-provider spec builder so a site publishes the same models
/// in aggregate mode as it does when applied alone: its `modelCatalog` mapping
/// rows, plus the default model its own `config` points at.
///
/// The site's own default model is added unconditionally, not only through the
/// auto-review seeding inside `codex_catalog_model_specs`: single-provider mode
/// sends that model verbatim, so aggregate mode must not hide it just because the
/// site declares no auto-review override.
fn aggregate_site_model_specs(settings_config: &Value) -> Vec<CodexCatalogModelSpec> {
    let site_config_toml = settings_config
        .get("config")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut specs = codex_catalog_model_specs(settings_config, site_config_toml);
    if let Some(default_model) = extract_codex_top_level_model(site_config_toml) {
        if !specs.iter().any(|spec| spec.model == default_model) {
            specs.push(CodexCatalogModelSpec {
                model: default_model,
                display_name: None,
                context_window: None,
                auto_review_model_override: None,
                reasoning_levels: None,
                default_reasoning_level: None,
                service_tiers: None,
                input_modalities: None,
            });
        }
    }
    specs
}

/// Return the bare model universe the selected sites actually declare.
///
/// This reuses `aggregate_site_model_specs`, the same source used by the
/// generated catalog, so a persisted exposure list cannot retain a name that
/// the catalog cannot publish or the router cannot resolve.
pub(crate) fn codex_aggregate_declared_bare_models(
    sites: &[(String, String, Value)],
) -> Vec<String> {
    let mut models = Vec::new();
    for (_, _, settings_config) in sites {
        for model in codex_declared_models_from_settings(settings_config) {
            if !models.iter().any(|existing| existing == &model) {
                models.push(model);
            }
        }
    }
    models
}

/// Return the exact bare model ids published for one Codex provider in both
/// single-provider and aggregate catalogs.
///
/// Keep this extraction next to `aggregate_site_model_specs`: runtime routing
/// must not grow a second interpretation of `modelCatalog`, auto-review, or the
/// config default. In particular, legacy root-level `models` are not part of
/// the generated Codex catalog and therefore are not declared here.
pub(crate) fn codex_declared_models_from_settings(settings_config: &Value) -> Vec<String> {
    aggregate_site_model_specs(settings_config)
        .into_iter()
        .map(|spec| spec.model)
        .fold(Vec::new(), |mut models, model| {
            if !models.iter().any(|existing| existing == &model) {
                models.push(model);
            }
            models
        })
}

/// Collect one aggregate entry per `(site, model)` pair across `sites`.
///
/// `sites` is `(site_id, site_label, settings_config)` in the user's display
/// order; the order of the produced entries follows it, so the Codex model list
/// mirrors the order the user arranged in the settings panel.
///
/// The models of one site are exactly the ones its single-provider catalog would
/// publish (`aggregate_site_model_specs`): the `modelCatalog` mapping rows plus
/// the site's own default model. Selecting a site in aggregate mode therefore
/// never hides a model the user can pick when that provider is applied alone.
///
/// Also returns the `(site, upstream model) -> slug` table that was allocated
/// alongside the catalog. The caller persists it in the manifest so request-time
/// routing replays this exact table instead of rebuilding one that could
/// renumber `model_only` `#N` slugs.
///
/// Visible rows also carry the site's `auto_review_model_override`, translated
/// from the provider-level bare id into that same site's published slug; rows
/// whose site does not publish the configured review model stay `None` rather
/// than borrowing another site's slug.
///
/// Every bare upstream name a selected site declares stays addressable. A name
/// the user ticked is additionally promoted to `visibility = "list"` with
/// priority `1000 + tick order`, so it wins one of Codex's five `spawn_agent`
/// model hints. An unticked name keeps its hidden alias (`visibility = "hide"`,
/// priority >= 9000): still callable by its exact bare name, never listed in
/// the hints. Tick nothing and nothing is promoted, which is exactly the
/// behavior before this feature existed. Bare-name rows never enter the slug
/// table: they are not a `(site, upstream model)` pair.
fn codex_aggregate_catalog_entries(
    sites: &[(String, String, Value)],
    naming: &crate::coding::proxy_gateway::aggregate_naming::AggregateNamingConfig,
) -> Result<(Vec<AggregateCatalogEntry>, Vec<AggregateSlugEntry>), String> {
    codex_aggregate_catalog_entries_with_failover(sites, naming, true)
}

fn codex_aggregate_catalog_entries_with_failover(
    sites: &[(String, String, Value)],
    naming: &crate::coding::proxy_gateway::aggregate_naming::AggregateNamingConfig,
    cross_site_failover: bool,
) -> Result<(Vec<AggregateCatalogEntry>, Vec<AggregateSlugEntry>), String> {
    use crate::coding::proxy_gateway::aggregate_naming::AggregateSlugAllocator;

    let mut entries = Vec::new();
    let mut slug_table = Vec::new();
    let mut allocator = AggregateSlugAllocator::default();
    // Bare upstream model names in first-appearance order. Aggregate mode
    // replaces the single-provider catalog, so every bare name that used to
    // resolve (`gpt-5.6-luna`, `gpt-5.6-terra`, …) must stay addressable —
    // Codex's `spawn_agent`, `[agents] default_subagent_model`, auto-review and
    // memory extraction all send bare names. They are published as hidden
    // entries so they never consume one of the five visible model hints.
    let mut bare_models: Vec<String> = Vec::new();
    // First declared window per bare upstream model. Bare-name aliases mirror a
    // site row, so they must carry the same context metadata instead of falling
    // back to the neutral 272k (or a preset) on their own.
    let mut bare_context_windows: BTreeMap<String, (Option<u64>, Option<u64>)> = BTreeMap::new();

    for (site_id, site_label, settings_config) in sites {
        if site_id.trim().is_empty() {
            continue;
        }

        // The site's own `config.toml` default applies to every row it
        // publishes without an explicit mapping value, exactly as it does when
        // that provider is applied alone.
        let site_config_toml = settings_config
            .get("config")
            .and_then(Value::as_str)
            .unwrap_or("");
        let site_configured_context_window =
            extract_codex_top_level_u64(site_config_toml, "model_context_window");

        // Reuse the single-provider spec builder so the aggregate list exposes
        // everything that site can actually serve — the mapping rows plus the
        // default model its own config points at — instead of only the mapping.
        for spec in aggregate_site_model_specs(settings_config) {
            let Some(slug) = naming.allocate(&mut allocator, site_id, &spec.model)? else {
                continue;
            };
            slug_table.push(AggregateSlugEntry {
                site_id: site_id.clone(),
                upstream_model: spec.model.clone(),
                slug: slug.clone(),
            });

            let model_display_name = codex_catalog_display_name(&spec);

            bare_context_windows
                .entry(spec.model.clone())
                .or_insert((spec.context_window, site_configured_context_window));

            entries.push(AggregateCatalogEntry {
                slug,
                upstream_model: spec.model.clone(),
                site_id: Some(site_id.clone()),
                hidden: false,
                // Rewritten once the promoted rows are known: the site slugs
                // start after them so a ticked bare name always outranks them.
                priority: PROMOTED_BARE_MODEL_PRIORITY_BASE,
                display_name: format!("{site_label} · {model_display_name}"),
                context_window: spec.context_window,
                configured_context_window: site_configured_context_window,
                reasoning_levels: spec.reasoning_levels,
                default_reasoning_level: spec.default_reasoning_level,
                service_tiers: spec.service_tiers,
                input_modalities: spec.input_modalities,
                // Still the provider-level bare upstream id here; rewritten to
                // this site's exact aggregate slug once every slug is allocated.
                auto_review_model_override: spec.auto_review_model_override,
            });

            if !bare_models.iter().any(|existing| existing == &spec.model) {
                bare_models.push(spec.model.clone());
            }
        }
    }

    let visible_slugs = slug_table
        .iter()
        .map(|entry| (entry.slug.as_str(), entry.upstream_model.as_str()))
        .collect::<std::collections::BTreeMap<_, _>>();
    if !cross_site_failover {
        let mut sites_by_model = BTreeMap::<String, BTreeSet<String>>::new();
        for entry in &slug_table {
            sites_by_model
                .entry(entry.upstream_model.clone())
                .or_default()
                .insert(entry.site_id.clone());
        }
        let ambiguous_models = sites_by_model
            .iter()
            .filter_map(|(model, model_sites)| (model_sites.len() > 1).then_some(model.as_str()))
            .collect::<BTreeSet<_>>();
        let ambiguous_exposure = naming.subagent_exposed_models.iter().find(|model| {
            ambiguous_models.contains(model.as_str())
                && !visible_slugs
                    .get(model.as_str())
                    .is_some_and(|upstream_model| *upstream_model == model.as_str())
        });
        if let Some(model) = ambiguous_exposure {
            return Err(format!(
                "Cannot expose bare aggregate model '{model}' to subagents while cross-site failover is disabled because multiple selected sites declare it; use a site-qualified model instead"
            ));
        }

        // A repeated bare name is not routable with failover disabled. Keep it
        // only when the persisted slug table already assigns that exact name to
        // its upstream model (for example, the first `model_only` slug).
        bare_models.retain(|model| {
            !ambiguous_models.contains(model.as_str())
                || visible_slugs
                    .get(model.as_str())
                    .is_some_and(|upstream_model| *upstream_model == model.as_str())
        });
    }

    // Single-provider catalogs advertise the provider-level
    // `auto_review_model_override` on every model row, so a request that starts
    // from any row keeps its review/guardian calls pinned to the configured
    // model. Aggregate mode used to drop the field entirely, which sent those
    // background requests back to Codex's built-in review model — a name old
    // aggregate catalogs did not publish at all, so guardian and session-summary
    // generation could not start.
    //
    // The override is a bare upstream id, but aggregate mode addresses a model
    // only through the slug its own site publishes, so advertise that exact
    // slug: `<site>` must stay the site that declared the override. A bare name
    // that another site's hidden alias happens to serve would silently move the
    // request to that other site.
    let slug_by_pair = slug_table
        .iter()
        .map(|entry| {
            (
                (entry.site_id.as_str(), entry.upstream_model.as_str()),
                entry.slug.as_str(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    for entry in &mut entries {
        let Some(raw_override) = entry.auto_review_model_override.clone() else {
            continue;
        };
        let Some(site_id) = entry.site_id.as_deref() else {
            continue;
        };
        // No fallback on purpose: if this site does not publish the configured
        // review model, there is no slug that may serve it. Leave the row empty
        // so Codex keeps its built-in review model instead of advertising a
        // model the gateway would 404 or route to a different site.
        entry.auto_review_model_override = slug_by_pair
            .get(&(site_id, raw_override.as_str()))
            .map(|slug| (*slug).to_string());
    }

    // Bare-name rows go *after* the whole visible table: the order is part of
    // the contract (`model_only` numbering, the five visible spawn hints and the
    // aggregate preview all depend on it).
    //
    // Every bare name a selected site declares stays addressable here. Ticking a
    // name promotes it: it is published as a second, visible entry with the
    // lowest priority (`1000 + tick order`) so it wins one of Codex's five
    // `spawn_agent` model hints. Codex filters `visibility = "list"` before it
    // takes five, so a hidden row can never win a slot no matter how low its
    // priority is — promotion has to flip the visibility, not just the number.
    // An unticked name keeps its hidden alias: `visibility = "hide"` with a
    // priority past every visible row, so it stays callable by its exact bare
    // name but never shows up in the hints. Ticking nothing promotes nothing,
    // which is exactly the behavior before this feature existed.
    let site_row_count = entries.len();
    // Tick order is priority order: the first ticked name wins the lowest slot.
    // Only names the selected sites declare can be published. A bare name may
    // already be a visible slug (most often with `model_only`); in that case
    // promote the existing site row instead of adding a duplicate row.
    let mut promoted = Vec::new();
    for model in naming
        .subagent_exposed_models
        .iter()
        .filter(|model| bare_models.iter().any(|candidate| candidate == *model))
    {
        if promoted
            .iter()
            .any(|already_promoted| already_promoted == model)
        {
            continue;
        }

        match visible_slugs.get(model.as_str()) {
            Some(upstream_model) if *upstream_model == model.as_str() => {}
            Some(upstream_model) => {
                return Err(format!(
                    "Aggregate model name '{model}' collides with the slug generated for upstream model '{upstream_model}'; rename the site alias or change the naming template"
                ));
            }
            None => {}
        }
        promoted.push(model.clone());
    }

    // Keep ordinary site rows after the selected tick slots, then move any
    // promoted names that already have a site slug into their exact tick slot.
    for (index, entry) in entries.iter_mut().take(site_row_count).enumerate() {
        entry.priority = PROMOTED_BARE_MODEL_PRIORITY_BASE + promoted.len() as u64 + index as u64;
    }
    for (offset, model) in promoted.iter().enumerate() {
        let priority = PROMOTED_BARE_MODEL_PRIORITY_BASE + offset as u64;
        if visible_slugs
            .get(model.as_str())
            .is_some_and(|upstream_model| *upstream_model == model.as_str())
        {
            let Some(entry) = entries
                .iter_mut()
                .take(site_row_count)
                .find(|entry| entry.slug == *model)
            else {
                return Err(format!(
                    "Aggregate catalog slug '{model}' has no matching site entry"
                ));
            };
            entry.priority = priority;
            continue;
        }

        let (context_window, configured_context_window) = bare_context_windows
            .get(model)
            .copied()
            .unwrap_or((None, None));
        entries.push(AggregateCatalogEntry {
            slug: model.clone(),
            upstream_model: model.clone(),
            site_id: None,
            hidden: false,
            priority,
            display_name: model.clone(),
            context_window,
            configured_context_window,
            reasoning_levels: None,
            default_reasoning_level: None,
            service_tiers: None,
            input_modalities: None,
            // Promoted rows keep the same "addressable, no override" contract as
            // the hidden aliases: the bare name must not move auto-review to
            // whichever site its entry happens to name (there is none).
            auto_review_model_override: None,
        });
    }
    // Every bare name that was not promoted stays a hidden alias
    // (`visibility = "hide"`, priority >= 9000): still addressable by its exact
    // bare name, but never listed in Codex's model hints. Site slugs keep their
    // publication order but start after the promoted rows, so a promoted name
    // always outranks them.
    let mut hidden_offset = 0u64;
    for model in bare_models {
        // Promoted names already own a visible row.
        if promoted.contains(&model) {
            continue;
        }
        match visible_slugs.get(model.as_str()) {
            // `model_only` (or a user alias) already publishes this exact slug
            // for the same upstream model, so the bare name is already
            // addressable and a second catalog entry would be a duplicate.
            Some(upstream_model) if *upstream_model == model.as_str() => continue,
            // A generated slug that coincidentally spells a *different* model
            // name would make the bare name unreachable/ambiguous. Never
            // silently mis-route: surface an actionable conflict instead.
            Some(upstream_model) => {
                return Err(format!(
                    "Aggregate model name '{model}' collides with the slug generated for upstream model '{upstream_model}'; rename the site alias or change the naming template"
                ));
            }
            None => {}
        }
        let (context_window, configured_context_window) = bare_context_windows
            .get(&model)
            .copied()
            .unwrap_or((None, None));
        entries.push(AggregateCatalogEntry {
            slug: model.clone(),
            upstream_model: model.clone(),
            site_id: None,
            hidden: true,
            priority: HIDDEN_ALIAS_PRIORITY_BASE + hidden_offset,
            display_name: model,
            context_window,
            configured_context_window,
            reasoning_levels: None,
            default_reasoning_level: None,
            service_tiers: None,
            input_modalities: None,
            // Bare-name aliases exist so Codex's bare spawn/subagent/review
            // names stay addressable; they advertise no override, exactly as
            // before this change.
            auto_review_model_override: None,
        });
        hidden_offset += 1;
    }

    Ok((entries, slug_table))
}

/// Slug table the aggregate catalog publishes, without writing the catalog.
///
/// Used by the CLI takeover path to persist the table in the manifest *before*
/// the runtime files are patched, so the manifest and the catalog it points at
/// always describe the same slugs.
pub(crate) fn codex_aggregate_slug_table(
    providers: &[(String, String, Value)],
    naming: &crate::coding::proxy_gateway::aggregate_naming::AggregateNamingConfig,
) -> Result<Vec<crate::coding::proxy_gateway::aggregate_naming::AggregateSlugEntry>, String> {
    Ok(codex_aggregate_catalog_entries(providers, naming)?.1)
}

/// Read the aggregate routing config (selected sites + separator) from the
/// Codex gateway manifest.
///
/// Returns `None` unless the manifest is enabled and in aggregate mode, so the
/// single/failover catalog paths stay untouched.
#[cfg(test)]
pub(crate) fn read_codex_aggregate_selection(config_dir: &Path) -> Option<(Vec<String>, String)> {
    use crate::coding::proxy_gateway::cli_proxy::manifest::{
        AggregateManifestConfig, CliProxyManifest, AGGREGATE_DEFAULT_SEPARATOR,
    };
    use crate::coding::proxy_gateway::types::{GatewayCliKey, GatewayProxyMode};

    let manifest_path = crate::coding::proxy_gateway::paths::ProxyGatewayPaths::new(config_dir)
        .manifest_path(GatewayCliKey::Codex);
    let content = fs::read_to_string(&manifest_path).ok()?;
    let manifest: CliProxyManifest = serde_json::from_str(&content).ok()?;
    if !manifest.enabled || manifest.mode != GatewayProxyMode::Aggregate {
        return None;
    }
    let AggregateManifestConfig {
        provider_ids,
        separator,
        ..
    } = manifest.aggregate.unwrap_or_default();
    let separator = if separator.is_empty() {
        AGGREGATE_DEFAULT_SEPARATOR.to_string()
    } else {
        separator
    };
    Some((provider_ids, separator))
}

/// Write the aggregate-mode catalog file for the Codex gateway takeover.
///
/// Called by the CLI takeover path (not by the single-provider `apply` path),
/// because aggregate routing only exists while the gateway is engaged.
/// `providers` is `(site_id, site_label, settings_config)` in display order.
///
/// Returns `Ok(true)` when an aggregate catalog was written.
pub(crate) fn write_codex_aggregate_catalog(
    config_dir: &Path,
    providers: &[(String, String, Value)],
    naming: &crate::coding::proxy_gateway::aggregate_naming::AggregateNamingConfig,
    cross_site_failover: bool,
) -> Result<bool, String> {
    let entries =
        codex_aggregate_catalog_entries_with_failover(providers, naming, cross_site_failover)?.0;
    if entries.is_empty() {
        return Ok(false);
    }
    let catalog = aggregate_catalog_from_entries(&entries);
    let catalog_path = config_dir.join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
    write_codex_catalog_file_atomic(&catalog_path, &catalog)?;
    Ok(true)
}

/// Point Codex at the AI Toolbox-managed catalog file.
///
/// The aggregate takeover owns the catalog file while it is engaged, so it must
/// own the pointer too: leaving aggregate removes `model_catalog_json`, and
/// every provider save while engaged runs a restore-direct → re-engage round
/// trip (`saveProviderWithGatewayReengage`). Without re-asserting the pointer
/// here, that round trip would leave Codex reading no catalog at all and the
/// aggregated model list would silently disappear.
pub(crate) fn ensure_codex_model_catalog_pointer(config_dir: &Path) -> Result<(), String> {
    let config_path = config_dir.join("config.toml");
    if !config_path.exists() {
        return Ok(());
    }
    let config_toml = fs::read_to_string(&config_path)
        .map_err(|error| format!("Failed to read config.toml: {error}"))?;
    let updated = set_codex_model_catalog_json_field(&config_toml, true)?;
    if updated != config_toml {
        fs::write(&config_path, updated)
            .map_err(|error| format!("Failed to write config.toml: {error}"))?;
    }
    Ok(())
}

/// Retire the aggregate catalog when leaving aggregate mode.
///
/// The file is shared with the single-provider path, so only the
/// `model_catalog_json` pointer decides whether Codex reads it. Leaving
/// aggregate mode therefore only needs to remove the stale pointer; the file
/// itself is rewritten by the next single-provider `apply`.
pub(crate) fn remove_codex_aggregate_catalog(config_dir: &Path) -> Result<(), String> {
    let config_path = config_dir.join("config.toml");
    if !config_path.exists() {
        return Ok(());
    }
    let config_toml = fs::read_to_string(&config_path)
        .map_err(|error| format!("Failed to read config.toml: {error}"))?;
    let updated = set_codex_model_catalog_json_field(&config_toml, false)?;
    if updated != config_toml {
        fs::write(&config_path, updated)
            .map_err(|error| format!("Failed to write config.toml: {error}"))?;
    }
    Ok(())
}

/// Capture the Codex catalog state an aggregate takeover is about to overwrite.
///
/// Aggregate mode rewrites both config.toml's `model_catalog_json` pointer and
/// the AI Toolbox-managed catalog file that pointer names. The manifest stores
/// this snapshot so every path that leaves aggregate mode can replay it instead
/// of merely dropping our own pointer; without it a user's single-site
/// mappings or self-owned external pointer would silently disappear.
pub(crate) fn capture_codex_pre_aggregate_catalog(
    config_dir: &Path,
) -> Result<crate::coding::proxy_gateway::cli_proxy::manifest::PreAggregateCodexCatalog, String> {
    let pointer = read_codex_model_catalog_pointer(config_dir)?;
    let catalog_path = config_dir.join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
    let file_content = if catalog_path.exists() {
        Some(fs::read_to_string(&catalog_path).map_err(|error| {
            format!(
                "Failed to read Codex model catalog before aggregate takeover {}: {}",
                catalog_path.display(),
                error
            )
        })?)
    } else {
        None
    };
    Ok(
        crate::coding::proxy_gateway::cli_proxy::manifest::PreAggregateCodexCatalog {
            pointer,
            file_content,
        },
    )
}

fn read_codex_model_catalog_pointer(config_dir: &Path) -> Result<Option<String>, String> {
    let config_path = config_dir.join("config.toml");
    if !config_path.exists() {
        return Ok(None);
    }
    let config_toml = fs::read_to_string(&config_path)
        .map_err(|error| format!("Failed to read config.toml: {error}"))?;
    let document = parse_toml_document(&config_toml, "managed config")?;
    Ok(document
        .get("model_catalog_json")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string))
}

/// Restore the pointer and catalog file captured by
/// `capture_codex_pre_aggregate_catalog`.
///
/// A snapshot without a pointer removes only our own pointer (the legacy
/// behavior); a snapshot without file content removes the file aggregate mode
/// created. Both `None` cases restore the exact pre-takeover state.
pub(crate) fn restore_codex_pre_aggregate_catalog(
    config_dir: &Path,
    snapshot: &crate::coding::proxy_gateway::cli_proxy::manifest::PreAggregateCodexCatalog,
) -> Result<(), String> {
    match snapshot.pointer.as_deref() {
        Some(pointer) => write_codex_model_catalog_pointer(config_dir, pointer)?,
        None => remove_codex_aggregate_catalog(config_dir)?,
    }

    let catalog_path = config_dir.join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
    match snapshot.file_content.as_deref() {
        Some(content) => fs::write(&catalog_path, content).map_err(|error| {
            format!(
                "Failed to restore Codex model catalog {}: {}",
                catalog_path.display(),
                error
            )
        })?,
        None => {
            if catalog_path.exists() {
                fs::remove_file(&catalog_path).map_err(|error| {
                    format!(
                        "Failed to remove aggregate Codex model catalog {}: {}",
                        catalog_path.display(),
                        error
                    )
                })?;
            }
        }
    }
    Ok(())
}

fn write_codex_model_catalog_pointer(config_dir: &Path, pointer: &str) -> Result<(), String> {
    let config_path = config_dir.join("config.toml");
    if !config_path.exists() {
        return Ok(());
    }
    let config_toml = fs::read_to_string(&config_path)
        .map_err(|error| format!("Failed to read config.toml: {error}"))?;
    let mut document = parse_toml_document(&config_toml, "managed config")?;
    document["model_catalog_json"] = toml_edit::value(pointer);
    let updated = document.to_string();
    if updated != config_toml {
        fs::write(&config_path, updated)
            .map_err(|error| format!("Failed to write config.toml: {error}"))?;
    }
    Ok(())
}

/// Hosts whose native `/responses` gateway publishes an OFFICIAL Codex model
/// catalog (models.json) that AI Toolbox mirrors verbatim. Matched against
/// the parsed `base_url` host ONLY — deliberately NOT by model brand: official
/// entries GRANT capabilities (freeform `apply_patch`, vendor harness), and an
/// aggregator merely hosting the same model may not honor them. The safe
/// failure direction for aggregators is the neutral template (degraded but
/// working).
const CODEX_DEEPSEEK_OFFICIAL_CATALOG_HOST: &str = "deepseek.com";

fn codex_deepseek_official_host(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    url.host_str()
        .map(|host| {
            let host = host.to_ascii_lowercase();
            host == CODEX_DEEPSEEK_OFFICIAL_CATALOG_HOST
                || host.ends_with(&format!(".{CODEX_DEEPSEEK_OFFICIAL_CATALOG_HOST}"))
        })
        .unwrap_or(false)
}

/// Bundled copy of DeepSeek's official Codex models.json — the exact file
/// their one-click integration script writes (api-docs.deepseek.com →
/// quick_start/agent_integrations/codex): freeform apply_patch, GPT-5 harness
/// base_instructions, low/high/max reasoning levels, web_search supported,
/// 1m context.
fn load_codex_deepseek_official_catalog_models() -> Vec<Value> {
    let text = include_str!("../../../resources/codex_deepseek_catalog_template.json");
    let catalog: Value =
        serde_json::from_str(text).expect("bundled DeepSeek official catalog must be valid JSON");
    catalog
        .get("models")
        .and_then(|models| models.as_array())
        .cloned()
        .unwrap_or_default()
}

/// Official vendor catalog entries for the provider in `config_toml`, if its
/// gateway ships one. Only the native Responses provider qualifies: the
/// neutral template still powers ProxyChat/Anthropic targets. Host-driven like
/// the web_search blacklist, so existing providers pick it up on their next
/// switch without a re-save.
///
/// Reuses the same TOML semantics as the Gateway runtime
/// (`provider_protocol::codex_wire_api_from_config` /
/// `codex_base_url_from_config`), so the catalog decision cannot diverge from
/// whether the runtime actually proxies a native Responses provider.
fn codex_official_vendor_catalog_models(config_toml: &str) -> Option<Vec<Value>> {
    // Only native `/responses` providers qualify (wire_api/api_format =
    // "responses"); ProxyChat/Anthropic targets keep the neutral template.
    let uses_native_responses = provider_protocol::codex_wire_api_from_config(config_toml)
        .is_some_and(|wire_api| wire_api.eq_ignore_ascii_case("responses"));
    if !uses_native_responses {
        return None;
    }

    let base_url = provider_protocol::codex_base_url_from_config(config_toml)?;
    if !codex_deepseek_official_host(&base_url) {
        return None;
    }

    let models = load_codex_deepseek_official_catalog_models();
    if models.is_empty() {
        return None;
    }
    Some(models)
}

/// Build one catalog entry from an official vendor catalog: match the user's
/// model id against the vendor entries by slug; an unknown id clones the
/// vendor's first (flagship) entry so it keeps the gateway's capability
/// profile without impersonating the flagship. The official entry is
/// authoritative — no tool-profile stripping — but explicit per-row user
/// overrides still win.
fn codex_vendor_catalog_model_entry(
    vendor_models: &[Value],
    spec: &CodexCatalogModelSpec,
    priority: usize,
) -> Value {
    let matched = vendor_models.iter().find(|entry| {
        entry
            .get("slug")
            .and_then(|slug| slug.as_str())
            .is_some_and(|slug| slug.eq_ignore_ascii_case(&spec.model))
    });
    let mut entry = match matched {
        Some(found) => found.clone(),
        None => vendor_models
            .first()
            .cloned()
            .unwrap_or_else(|| serde_json::json!({})),
    };
    let Some(entry_obj) = entry.as_object_mut() else {
        return serde_json::json!({});
    };

    if matched.is_none() && spec.display_name.is_none() {
        // Unknown model id clones the flagship entry for its capability
        // profile, but must NOT impersonate the flagship's display name /
        // description: show the user's own model id instead. An explicit user
        // displayName (handled below) still wins.
        entry_obj.insert("slug".to_string(), serde_json::json!(spec.model));
        entry_obj.insert("display_name".to_string(), serde_json::json!(spec.model));
        entry_obj.insert("description".to_string(), serde_json::json!(spec.model));
    } else if matched.is_none() {
        entry_obj.insert("slug".to_string(), serde_json::json!(spec.model));
    }
    if matched.is_none() {
        entry_obj.insert("priority".to_string(), serde_json::json!(1000 + priority));
        // Unknown model: the flagship's `input_modalities` are NOT inherited —
        // `codex_catalog_effective_input_modalities` receives no vendor
        // declaration for unmatched ids, so presets and the fail-open default
        // decide instead (a vision-capable id the vendor catalog doesn't know
        // yet, e.g. a renamed flagship, must not be declared text-only merely
        // because the stale flagship entry is).
    }

    // Explicit user overrides win over the official entry; absent values keep
    // the vendor's declarations (context window, modalities, harness, ...).
    if let Some(display_name) = spec.display_name.as_deref() {
        entry_obj.insert("display_name".to_string(), serde_json::json!(display_name));
        entry_obj.insert("description".to_string(), serde_json::json!(display_name));
    }
    if let Some(context_window) = spec.context_window {
        entry_obj.insert(
            "context_window".to_string(),
            serde_json::json!(context_window),
        );
        entry_obj.insert(
            "max_context_window".to_string(),
            serde_json::json!(context_window),
        );
    }
    // Input modalities resolve through the shared four-step chain: explicit
    // per-row declaration > image-capable source > known text-only source >
    // fail-open default. Unmatched ids pass no vendor declaration so a stale
    // flagship entry cannot drag them to text-only.
    let vendor_input_modalities = matched
        .and_then(|entry| entry.get("input_modalities"))
        .cloned();
    entry_obj.insert(
        "input_modalities".to_string(),
        serde_json::json!(codex_catalog_effective_input_modalities(
            spec,
            vendor_input_modalities.as_ref(),
        )),
    );
    if let Some(auto_review_model_override) = spec.auto_review_model_override.as_deref() {
        entry_obj.insert(
            "auto_review_model_override".to_string(),
            serde_json::json!(auto_review_model_override),
        );
    }

    // Per-model reasoning-level override: when the spec declares levels they
    // replace the vendor's declared set (e.g. DeepSeek low/high/max); absent
    // override keeps the official entry verbatim.
    let template_default = entry_obj
        .get("default_reasoning_level")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let reasoning_overridden =
        apply_codex_reasoning_level_override(entry_obj, template_default.as_deref(), spec);
    if reasoning_overridden {
        // Good neighbor to cc-switch's keep_official_persistent_level: a
        // row-level reasoningLevels override replaces the whole table, so
        // restore the official persistent level when the matched vendor entry
        // lists it (preserving the vendor's description). An unknown model
        // clones the first vendor entry, so that flagship is its official
        // source too.
        let official_source = matched.or_else(|| vendor_models.first());
        let official_persistent_level = official_source.and_then(|found| {
            found
                .get("supported_reasoning_levels")
                .and_then(Value::as_array)
                .and_then(|levels| {
                    levels.iter().find(|level| {
                        level.get("effort").and_then(Value::as_str)
                            == Some(CODEX_PERSISTENT_EFFORT)
                    })
                })
                .cloned()
        });
        if let Some(official_persistent_level) = official_persistent_level {
            if !codex_entry_lists_persistent_level(entry_obj) {
                if let Some(levels) = entry_obj
                    .get_mut("supported_reasoning_levels")
                    .and_then(Value::as_array_mut)
                {
                    levels.push(official_persistent_level);
                }
            }
        }
    }
    // Entries listing `persistent` get the `clock` tool and the turn budget
    // (DeepSeek's official entries list no persistent level, so they stay
    // untouched; an unknown model cloning a persistent flagship inherits both).
    codex_apply_persistent_catalog_fields(entry_obj);

    // Per-model service (speed) tiers override: when the spec declares tiers
    // they replace the vendor's declared set; absent override keeps the
    // official entry verbatim (DeepSeek entries carry no `service_tiers`
    // array, so codex sees no fast mode unless the user opts in here).
    if let Some(tiers) = spec.service_tiers.as_deref() {
        entry_obj.insert(
            "service_tiers".to_string(),
            codex_service_tiers_value(tiers),
        );
    }

    // Defensive: if a future codex parser requires a field the vendor file
    // predates, backfill only whitelisted parser-required keys.
    fill_template_fields_from_static(&mut entry);
    entry
}

fn codex_vendor_catalog_from_specs(
    specs: &[CodexCatalogModelSpec],
    vendor_models: &[Value],
) -> Value {
    let models: Vec<Value> = specs
        .iter()
        .enumerate()
        .map(|(index, spec)| codex_vendor_catalog_model_entry(vendor_models, spec, index))
        .collect();

    serde_json::json!({ "models": models })
}

/// Fields Codex's external-catalog parser REQUIRES (no serde default): when
/// one is missing Codex rejects the whole catalog file at startup ("missing
/// field ..."). The neutral template and the official vendor entries both
/// carry them; this backfill is a defensive net for vendor files that predate
/// a newer parser.
fn fill_template_fields_from_static(entry: &mut serde_json::Value) {
    let Some(entry_obj) = entry.as_object_mut() else {
        return;
    };
    if !entry_obj.contains_key("shell_type") {
        entry_obj.insert("shell_type".to_string(), serde_json::json!("unified_exec"));
    }
    if !entry_obj.contains_key("visibility") {
        entry_obj.insert("visibility".to_string(), serde_json::json!("list"));
    }
    if !entry_obj.contains_key("supported_in_api") {
        entry_obj.insert("supported_in_api".to_string(), serde_json::json!(true));
    }
}

fn set_codex_model_catalog_json_field(
    config_toml: &str,
    should_write_catalog: bool,
) -> Result<String, String> {
    let mut document = parse_toml_document(config_toml, "managed config")?;

    if should_write_catalog {
        document["model_catalog_json"] = toml_edit::value(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
    } else {
        let should_remove = document
            .get("model_catalog_json")
            .and_then(|item| item.as_str())
            .map(is_codex_ai_toolbox_model_catalog_pointer)
            .unwrap_or(false);
        if should_remove {
            document.as_table_mut().remove("model_catalog_json");
        }
    }

    Ok(document.to_string())
}

/// Test convenience: the existing catalog tests all describe the neutral
/// gateway template, so they keep calling the three-argument form.
#[cfg(test)]
fn prepare_codex_config_with_model_catalog(
    config_dir: &Path,
    provider_settings_config: Option<&Value>,
    config_toml: &str,
) -> Result<String, String> {
    prepare_codex_config_with_model_catalog_for_profile(
        config_dir,
        provider_settings_config,
        config_toml,
        CodexCatalogToolProfile::Full,
    )
}

fn prepare_codex_config_with_model_catalog_for_profile(
    config_dir: &Path,
    provider_settings_config: Option<&Value>,
    config_toml: &str,
    tool_profile: CodexCatalogToolProfile,
) -> Result<String, String> {
    // Model discovery enabled: Codex queries the provider's own `/models`
    // endpoint instead of a static AI Toolbox catalog. Skip writing the
    // catalog file and drop only AI Toolbox's own pointer; a user-supplied
    // external `model_catalog_json` stays untouched.
    if provider_settings_config
        .map(extract_codex_model_discovery_enabled)
        .unwrap_or(false)
    {
        return set_codex_model_catalog_json_field(config_toml, false);
    }

    let specs = provider_settings_config
        .map(|settings| codex_catalog_model_specs(settings, config_toml))
        .unwrap_or_default();

    if specs.is_empty() {
        return set_codex_model_catalog_json_field(config_toml, false);
    }

    let catalog = codex_catalog_for_specs(&specs, config_toml, tool_profile);
    let catalog_path = config_dir.join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
    write_codex_catalog_file_atomic(&catalog_path, &catalog)?;

    set_codex_model_catalog_json_field(config_toml, true)
}

fn codex_tool_profile_from_value(value: &str) -> Option<CodexCatalogToolProfile> {
    match value.trim().to_ascii_lowercase().as_str() {
        "safe" | "native_safe" | "native-safe" => Some(CodexCatalogToolProfile::NativeSafe),
        "full" | "native" => Some(CodexCatalogToolProfile::Full),
        _ => None,
    }
}

/// User override stored on the provider: `meta.codexResponsesToolProfile`.
fn codex_tool_profile_override(meta: Option<&Value>) -> Option<CodexCatalogToolProfile> {
    let meta = meta?;
    ["codexResponsesToolProfile", "codex_responses_tool_profile"]
        .iter()
        .find_map(|key| meta.get(*key).and_then(Value::as_str))
        .and_then(codex_tool_profile_from_value)
}

/// Preset default declared by the selected built-in endpoint.
///
/// Resolution goes through `meta.gatewayProfile` (the stable preset reference),
/// never through the Base URL: the form lets users edit a preset endpoint's URL
/// while keeping its API format, so URL matching would misclassify custom
/// deployments. A preset can declare `codexResponsesToolProfile` on its Codex
/// endpoint; anything undeclared keeps the full template.
fn codex_tool_profile_from_preset_value(
    meta: Option<&Value>,
    catalog: &Value,
) -> Option<CodexCatalogToolProfile> {
    let meta = meta?;
    let reference = meta
        .get("gatewayProfile")
        .or_else(|| meta.get("gateway_profile"))?;
    let profile_id = ["profileId", "profile_id"]
        .iter()
        .find_map(|key| reference.get(*key).and_then(Value::as_str))?
        .trim();
    let endpoint_id = ["endpointId", "endpoint_id"]
        .iter()
        .find_map(|key| reference.get(*key).and_then(Value::as_str))?
        .trim();
    if profile_id.is_empty() || endpoint_id.is_empty() {
        return None;
    }
    if let Some(tool) = reference.get("tool").and_then(Value::as_str) {
        if !tool.eq_ignore_ascii_case("codex") {
            return None;
        }
    }
    let (_profile, endpoint) = provider_profiles::find_gateway_profile_endpoint(
        catalog, "codex", profile_id, endpoint_id,
    )?;
    ["codexResponsesToolProfile", "codex_responses_tool_profile"]
        .iter()
        .find_map(|key| endpoint.get(*key).and_then(Value::as_str))
        .and_then(codex_tool_profile_from_value)
}

fn codex_tool_profile_from_preset(meta: Option<&Value>) -> Option<CodexCatalogToolProfile> {
    meta?;
    // The runtime catalog may be an older remote cache written before this
    // preset field existed. The bundled catalog is the shipped baseline, so a
    // missing declaration falls through to it; an explicit value in the cache
    // (including `full`) still wins.
    provider_profiles::load_gateway_provider_profiles_for_runtime()
        .and_then(|catalog| codex_tool_profile_from_preset_value(meta, &catalog))
        .or_else(|| {
            provider_profiles::get_bundled_gateway_provider_profiles()
                .and_then(|catalog| codex_tool_profile_from_preset_value(meta, &catalog))
        })
}

/// Catalog tool profile for one provider.
///
/// Resolution order:
/// 1. Official/local providers keep the full template.
/// 2. Providers that need the gateway keep it too: the transformer flattens
///    the private tool types before they reach the upstream.
/// 3. A direct native Responses provider uses the user's explicit override.
/// 4. Otherwise it uses the selected preset's declared default.
/// 5. A custom provider with no declaration keeps the full template.
fn codex_catalog_tool_profile_for_provider(
    provider: &CodexProvider,
    gateway_addrs: &[std::net::SocketAddr],
) -> CodexCatalogToolProfile {
    if provider.category.eq_ignore_ascii_case("official") || provider.id == CODEX_LOCAL_PROVIDER_ID
    {
        return CodexCatalogToolProfile::Full;
    }
    if provider_protocol::provider_needs_gateway_proxy_with_addrs(
        GatewayCliKey::Codex,
        &provider.category,
        provider.meta.as_ref(),
        &provider.settings_config,
        gateway_addrs,
    ) {
        return CodexCatalogToolProfile::Full;
    }
    codex_tool_profile_override(provider.meta.as_ref())
        .or_else(|| codex_tool_profile_from_preset(provider.meta.as_ref()))
        .unwrap_or(CodexCatalogToolProfile::Full)
}

/// Codex goal mode renders its injected objective as a standalone named
/// `function_call_output` without a `call_id` (openai/codex#62665). Strict
/// native Responses upstreams such as Volcengine Ark reject the request with
/// `tool_call_id is not found`, and direct mode has no gateway history repair
/// in front of it. Providers on the safe native Responses profile get Codex's
/// official opt-out written into their managed config, so the objective travels
/// as a normal message instead of a tool output.
const CODEX_UNTRUSTED_AS_TOOL_OUTPUT_FEATURE: &str = "untrusted_as_tool_output";

pub(crate) fn codex_feature_overrides_for_tool_profile(
    tool_profile: CodexCatalogToolProfile,
) -> &'static [(&'static str, bool)] {
    if tool_profile == CodexCatalogToolProfile::NativeSafe {
        &[(CODEX_UNTRUSTED_AS_TOOL_OUTPUT_FEATURE, false)]
    } else {
        &[]
    }
}

/// Build the catalog JSON for one provider's model specs.
///
/// DeepSeek publishes an OFFICIAL Codex models.json for its native
/// `/responses` gateway (freeform apply_patch, GPT-5 harness, 1m context,
/// low/high/max reasoning). Mirror it verbatim instead of the neutral
/// template: the harness tells the model to use apply_patch, so stripping the
/// tool while keeping the harness would be self-inconsistent.
fn codex_catalog_for_specs(
    specs: &[CodexCatalogModelSpec],
    config_toml: &str,
    tool_profile: CodexCatalogToolProfile,
) -> Value {
    let configured_default_context_window =
        extract_codex_top_level_u64(config_toml, "model_context_window");
    // An explicit compatibility override wins over a vendor mirror: the user
    // asked to strip private tool types, so the vendor catalog's freeform
    // apply_patch / tool_search entries must not be reintroduced. The normal
    // (Full) path keeps the vendor catalog verbatim.
    if tool_profile == CodexCatalogToolProfile::NativeSafe {
        return codex_model_catalog_from_specs(
            specs,
            configured_default_context_window,
            CodexCatalogToolProfile::NativeSafe,
        );
    }
    codex_official_vendor_catalog_models(config_toml)
        .map(|vendor_models| codex_vendor_catalog_from_specs(specs, &vendor_models))
        .unwrap_or_else(|| {
            codex_model_catalog_from_specs(specs, configured_default_context_window, tool_profile)
        })
}

/// Build a model catalog for a temporary CLI-launch profile.
///
/// The launch profile is layered on top of the base `config.toml`, so without
/// its own `model_catalog_json` Codex inherits the *applied* provider's catalog
/// (or the built-in official one). That makes `/model` list the wrong models
/// and hides the models the launched provider actually serves.
///
/// The provider's mapping rows seed the catalog. The profile's own `model` is
/// always included so Codex can resolve the session model's metadata even when
/// the mapping is empty or does not mention it.
pub(crate) fn build_codex_launch_catalog(
    provider_settings_config: &Value,
    config_toml: &str,
    tool_profile: CodexCatalogToolProfile,
) -> Option<Value> {
    let mut specs = codex_catalog_model_specs(provider_settings_config, config_toml);

    if let Some(default_model) = extract_codex_top_level_model(config_toml) {
        if !specs.iter().any(|spec| spec.model == default_model) {
            specs.push(CodexCatalogModelSpec {
                model: default_model,
                display_name: None,
                context_window: None,
                auto_review_model_override: None,
                reasoning_levels: None,
                default_reasoning_level: None,
                service_tiers: None,
                input_modalities: None,
            });
        }
    }

    if specs.is_empty() {
        return None;
    }

    // The launch command rejects providers that need the gateway, so this is
    // always a direct connection; the caller decides whether the upstream
    // tolerates Codex's private tool types.
    Some(codex_catalog_for_specs(&specs, config_toml, tool_profile))
}

/// Write a Codex model catalog atomically.
///
/// The catalog is a single JSON file that Codex reads on startup, and both the
/// single-provider and aggregate paths rewrite it in place. A plain `fs::write`
/// truncates first, so a crash or a full disk mid-write leaves Codex parsing a
/// half-written file. Write to a sibling temp file, re-parse it to prove the
/// payload is intact, then replace the target in one step.
fn write_codex_catalog_file_atomic(catalog_path: &Path, catalog: &Value) -> Result<(), String> {
    let catalog_content = serde_json::to_string_pretty(catalog)
        .map_err(|e| format!("Failed to serialize Codex model catalog: {}", e))?;
    // Parse-back guard: serialization already produced this string, so a
    // failure here means the value itself is not valid JSON (NaN, etc.).
    serde_json::from_str::<Value>(&catalog_content)
        .map_err(|e| format!("Refusing to write an invalid Codex model catalog: {}", e))?;

    let temp_path = catalog_path.with_extension("json.tmp");
    fs::write(&temp_path, catalog_content)
        .map_err(|e| format!("Failed to write Codex model catalog: {}", e))?;
    fs::rename(&temp_path, catalog_path).map_err(|e| {
        // Leave no temp file behind when the replacement itself failed.
        let _ = fs::remove_file(&temp_path);
        format!("Failed to replace Codex model catalog: {}", e)
    })
}

async fn get_managed_codex_config_for_provider(
    db: &crate::db::SqliteDbState,
    provider: &CodexProvider,
) -> Result<String, String> {
    let common_toml = get_codex_common_toml(db).await?;
    let gateway_addrs =
        self_loop::configured_and_active_gateway_addrs::<crate::host::DefaultRuntime>(db, None);
    build_managed_codex_config(
        &provider.settings_config,
        common_toml.as_deref(),
        codex_feature_overrides_for_tool_profile(codex_catalog_tool_profile_for_provider(
            provider,
            &gateway_addrs,
        )),
    )
}

async fn get_managed_codex_config_for_provider_cleanup(
    db: &crate::db::SqliteDbState,
    provider: &CodexProvider,
) -> Result<String, String> {
    let provider_config = parse_codex_settings_config(&provider.settings_config)?;
    let auth = provider_config
        .get("auth")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let managed_config = get_managed_codex_config_for_provider(db, provider).await?;
    // Mirror the apply path's projection: the cleanup diff removes exactly the
    // fields that were written to disk, so previous_managed must be projected
    // with the same preserve flag (and the same requires_openai_auth rule) as
    // the apply that wrote it. Using a hardcoded `true` here left stale
    // `requires_openai_auth` (and bearer-token) fields on disk after switching.
    let preserve_official_auth =
        should_preserve_codex_official_auth(provider, load_codex_auth_preservation_enabled(db)?);
    let requires_openai_auth_mode = provider_config
        .as_object()
        .map(resolve_codex_requires_openai_auth_mode)
        .unwrap_or(RequiresOpenaiAuthMode::Auto);
    let model_discovery_enabled = provider.category != "official"
        && extract_codex_model_discovery_enabled(&provider_config);
    let projected_config = project_codex_auth_to_runtime_config_with_mode(
        &managed_config,
        &auth,
        preserve_official_auth,
        &provider.category,
        requires_openai_auth_mode,
        model_discovery_enabled,
    )?;
    if provider.category == "official" && load_codex_unified_session_history_enabled(db)? {
        unified_history::inject_unified_session_history_config(&projected_config)
    } else {
        Ok(projected_config)
    }
}

async fn get_managed_codex_config_for_provider_cleanup_with_unified_history(
    db: &crate::db::SqliteDbState,
    provider: &CodexProvider,
    unified_history_enabled: bool,
) -> Result<String, String> {
    let provider_config = parse_codex_settings_config(&provider.settings_config)?;
    let auth = provider_config
        .get("auth")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let managed_config = get_managed_codex_config_for_provider(db, provider).await?;
    let preserve_official_auth =
        should_preserve_codex_official_auth(provider, load_codex_auth_preservation_enabled(db)?);
    let requires_openai_auth_mode = provider_config
        .as_object()
        .map(resolve_codex_requires_openai_auth_mode)
        .unwrap_or(RequiresOpenaiAuthMode::Auto);
    let model_discovery_enabled = provider.category != "official"
        && extract_codex_model_discovery_enabled(&provider_config);
    let projected_config = project_codex_auth_to_runtime_config_with_mode(
        &managed_config,
        &auth,
        preserve_official_auth,
        &provider.category,
        requires_openai_auth_mode,
        model_discovery_enabled,
    )?;
    if provider.category == "official" && unified_history_enabled {
        unified_history::inject_unified_session_history_config(&projected_config)
    } else {
        Ok(projected_config)
    }
}

async fn get_current_applied_managed_codex_config(
    db: &crate::db::SqliteDbState,
) -> Result<Option<String>, String> {
    let Some(applied_provider) = get_applied_codex_provider(db).await? else {
        return Ok(None);
    };

    Ok(Some(
        get_managed_codex_config_for_provider_cleanup(db, &applied_provider).await?,
    ))
}

/// 修复损坏的 Codex provider 数据
/// 删除所有 provider 记录，需要重新创建
#[ai_toolbox_rpc_macros::command]
pub async fn repair_codex_providers(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<String, String> {
    let db = state.db();
    db.with_conn(|conn| db_delete_all(conn, DbTable::CliProvider(Cli::Codex)).map(|_| ()))?;

    Ok("All Codex providers have been deleted. Please recreate them.".to_string())
}

/// Create a new Codex provider
#[ai_toolbox_rpc_macros::command]
pub async fn create_codex_provider(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider: CodexProviderInput,
) -> Result<CodexProvider, String> {
    create_codex_provider_inner(&state, &app, provider).await
}

/// Pure async core of `create_codex_provider`, callable in-process (e.g. from
/// the deep-link import path) without a `crate::host::State` wrapper.
pub async fn create_codex_provider_inner<R: crate::host::Runtime>(
    state: &SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider: CodexProviderInput,
) -> Result<CodexProvider, String> {
    let db = state.db();
    let normalized_settings_config = normalize_provider_settings_for_storage(
        &db,
        &provider.settings_config,
        None,
        Some(&provider.category),
    )
    .await?;
    crate::coding::proxy_gateway::self_loop::ensure_cli_provider_not_gateway_self_loop(
        state,
        Some(app),
        crate::coding::proxy_gateway::types::GatewayCliKey::Codex,
        &provider.category,
        &normalized_settings_config,
        provider.meta.as_ref(),
    )?;

    let now = Local::now().to_rfc3339();
    let content = CodexProviderContent {
        name: provider.name,
        category: provider.category,
        settings_config: normalized_settings_config,
        source_provider_id: provider.source_provider_id,
        website_url: provider.website_url,
        notes: provider.notes,
        icon: provider.icon,
        icon_color: provider.icon_color,
        sort_index: provider.sort_index,
        meta: provider.meta,
        is_applied: false,
        is_disabled: provider.is_disabled.unwrap_or(false),
        created_at: now.clone(),
        updated_at: now,
    };

    let provider_id = db_new_id();
    put_codex_provider_to_sqlite(db, &provider_id, &content)?;

    // Notify to refresh tray menu
    let _ = app.emit("config-changed", "window");

    Ok(CodexProvider {
        id: provider_id,
        name: content.name,
        category: content.category,
        settings_config: content.settings_config,
        source_provider_id: content.source_provider_id,
        website_url: content.website_url,
        notes: content.notes,
        icon: content.icon,
        icon_color: content.icon_color,
        sort_index: content.sort_index,
        meta: content.meta,
        is_applied: content.is_applied,
        is_disabled: content.is_disabled,
        created_at: content.created_at,
        updated_at: content.updated_at,
    })
}

/// Update an existing Codex provider
#[ai_toolbox_rpc_macros::command]
pub async fn update_codex_provider(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider: CodexProvider,
) -> Result<CodexProvider, String> {
    let db = state.db();
    let normalized_settings_config = normalize_provider_settings_for_storage(
        &db,
        &provider.settings_config,
        None,
        Some(&provider.category),
    )
    .await?;
    crate::coding::proxy_gateway::self_loop::ensure_cli_provider_not_gateway_self_loop(
        &state,
        Some(&app),
        crate::coding::proxy_gateway::types::GatewayCliKey::Codex,
        &provider.category,
        &normalized_settings_config,
        provider.meta.as_ref(),
    )?;

    // Use the id from frontend (pure string id without table prefix)
    let id = provider.id.clone();
    let now = Local::now().to_rfc3339();

    // Get existing record to preserve created_at
    let existing_provider = get_codex_provider_from_sqlite(db, &id)?
        .ok_or_else(|| format!("Codex provider with ID '{}' not found", id))?;
    if provider.category != "official" && codex_provider_has_official_accounts(&db, &id).await? {
        return Err(
            "This provider still has official accounts. Delete them before switching the provider away from official mode"
                .to_string(),
        );
    }

    // Get created_at and is_disabled from existing record
    let (created_at, existing_is_disabled) = if !provider.created_at.is_empty() {
        (provider.created_at.clone(), existing_provider.is_disabled)
    } else {
        (
            existing_provider.created_at.clone(),
            existing_provider.is_disabled,
        )
    };

    let previous_managed_config_toml = if provider.is_applied {
        Some(get_managed_codex_config_for_provider_cleanup(&db, &existing_provider).await?)
    } else {
        None
    };

    let content = CodexProviderContent {
        name: provider.name,
        category: provider.category,
        settings_config: normalized_settings_config,
        source_provider_id: provider.source_provider_id,
        website_url: provider.website_url,
        notes: provider.notes,
        icon: provider.icon,
        icon_color: provider.icon_color,
        sort_index: provider.sort_index,
        meta: provider.meta,
        is_applied: provider.is_applied,
        is_disabled: existing_is_disabled,
        created_at,
        updated_at: now,
    };

    put_codex_provider_to_sqlite(db, &id, &content)?;

    // If this provider is applied, re-apply to config file
    if content.is_applied {
        if let Err(e) = apply_config_to_file_with_previous_managed_config(
            &db,
            &id,
            previous_managed_config_toml,
        )
        .await
        {
            eprintln!("Failed to auto-apply updated config: {}", e);
        } else {
            // Model edits on the applied provider must reach Paseo too; this
            // update path rewrites the live config without going through
            // `apply_config_internal_with_events`.
            sync_paseo_models_after_apply(&db, &id).await;
            #[cfg(target_os = "windows")]
            let _ = app.emit("wsl-sync-request-codex", ());
        }
    }

    // Notify frontend and tray to refresh
    let _ = app.emit("config-changed", "window");

    Ok(CodexProvider {
        id,
        name: content.name,
        category: content.category,
        settings_config: content.settings_config,
        source_provider_id: content.source_provider_id,
        website_url: content.website_url,
        notes: content.notes,
        icon: content.icon,
        icon_color: content.icon_color,
        sort_index: content.sort_index,
        meta: content.meta,
        is_applied: content.is_applied,
        is_disabled: content.is_disabled,
        created_at: content.created_at,
        updated_at: content.updated_at,
    })
}

/// Delete a Codex provider
#[ai_toolbox_rpc_macros::command]
pub async fn delete_codex_provider(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    if id == CODEX_LOCAL_PROVIDER_ID {
        return Err("Local Codex provider must be saved before it can be deleted".to_string());
    }
    let db = state.db();
    ensure_codex_provider_has_no_official_accounts(&db, &id).await?;

    delete_codex_provider_from_sqlite(db, &id)?;

    let _ = app.emit("config-changed", "window");
    Ok(())
}

/// Reorder Codex providers
#[ai_toolbox_rpc_macros::command]
pub async fn reorder_codex_providers(
    state: crate::host::State<'_, SqliteDbState>,
    ids: Vec<String>,
) -> Result<(), String> {
    if ids.iter().any(|id| id == CODEX_LOCAL_PROVIDER_ID) {
        return Err("Local Codex provider must be saved before it can be reordered".to_string());
    }
    let db = state.db();
    let now = Local::now().to_rfc3339();

    for (index, id) in ids.iter().enumerate() {
        db.with_conn(|conn| {
            db_patch_fields(
                conn,
                DbTable::CliProvider(Cli::Codex),
                id,
                &[
                    (
                        "sort_index",
                        serde_json::Value::Number((index as i64).into()),
                    ),
                    ("updated_at", serde_json::Value::String(now.clone())),
                ],
            )
            .map(|_| ())
        })?;
    }

    Ok(())
}

/// Select a Codex provider and mark it as applied in SQLite.
#[ai_toolbox_rpc_macros::command]
pub async fn select_codex_provider(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    if id == CODEX_LOCAL_PROVIDER_ID {
        return Err("Local Codex provider must be saved before it can be selected".to_string());
    }
    if codex_gateway_takeover_active(&app) {
        return Err(
            "当前 Codex 已由网关接管，请通过网关代理切换入口切换渠道，或先恢复直连".to_string(),
        );
    }
    let db = state.db();
    apply_config_internal(&db, &app, &id, false).await?;
    Ok(())
}

/// Internal function: update is_applied status
async fn update_is_applied_status(
    db: &crate::db::SqliteDbState,
    target_id: &str,
) -> Result<(), String> {
    let now = Local::now().to_rfc3339();
    let target_id = target_id.to_string(); // Clone for bind

    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, DbTable::CliProvider(Cli::Codex), Some(&target_id), &now)
    })?;

    Ok(())
}

// ============================================================================
// Codex Config File Commands
// ============================================================================

/// Internal function: apply provider config to files
async fn apply_config_to_file(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<(), String> {
    apply_config_to_file_with_previous_managed_config(db, provider_id, None).await
}

/// Public version for tray module
pub async fn apply_config_to_file_public(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<(), String> {
    apply_config_to_file_with_previous_managed_config(db, provider_id, None).await
}

/// Protect the live official `auth.json` login before a third-party provider
/// rewrites it. Managed rotations are recycled into SQLite; when login
/// preservation is off, an unmanaged local login is copied to the local stash
/// first. A corrupt stash aborts before `auth.json` changes.
async fn protect_live_codex_official_auth_for_switch(
    db: &crate::db::SqliteDbState,
    preserve_official_auth: bool,
) -> Result<(), String> {
    let config_dir = get_codex_config_dir_from_db_async(db).await?;
    let auth_path = config_dir.join("auth.json");
    if !auth_path.exists() {
        return Ok(());
    }
    let existing_auth_content = fs::read_to_string(&auth_path)
        .map_err(|error| format!("Failed to read auth.json: {error}"))?;
    let existing_auth: Value = serde_json::from_str(&existing_auth_content)
        .map_err(|error| format!("Failed to parse auth.json: {error}"))?;
    if !auth_has_official_runtime(&existing_auth) {
        return Ok(());
    }
    protect_live_official_auth_before_overwrite(
        db,
        &codex_login_stash_path(),
        &existing_auth,
        !preserve_official_auth,
    )
    .await
}

async fn apply_config_to_file_with_previous_managed_config(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
    previous_managed_config_toml: Option<String>,
) -> Result<(), String> {
    let previous_managed_config_toml = match previous_managed_config_toml {
        Some(config) => Some(config),
        None => get_current_applied_managed_codex_config(db).await?,
    };

    let provider = query_codex_provider_by_id(db, provider_id).await?;
    let gateway_addrs =
        self_loop::configured_and_active_gateway_addrs::<crate::host::DefaultRuntime>(db, None);

    // Check if provider is disabled
    if provider.is_disabled {
        return Err(format!(
            "Provider '{}' is disabled and cannot be applied",
            provider_id
        ));
    }

    // Parse provider settings_config
    let provider_config = parse_codex_settings_config(&provider.settings_config)?;

    let common_toml = get_codex_common_toml(db).await?;

    // Extract auth and config
    let auth = provider_config
        .get("auth")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let auth_preservation_enabled = load_codex_auth_preservation_enabled(db)?;
    let preserve_official_auth =
        should_preserve_codex_official_auth(&provider, auth_preservation_enabled);
    let managed_config = build_managed_codex_config(
        &provider.settings_config,
        common_toml.as_deref(),
        codex_feature_overrides_for_tool_profile(codex_catalog_tool_profile_for_provider(
            &provider,
            &gateway_addrs,
        )),
    )?;
    let requires_openai_auth_mode = provider_config
        .as_object()
        .map(resolve_codex_requires_openai_auth_mode)
        .unwrap_or(RequiresOpenaiAuthMode::Auto);
    let model_discovery_enabled = provider.category != "official"
        && extract_codex_model_discovery_enabled(&provider_config);
    let mut final_config = project_codex_auth_to_runtime_config_with_mode(
        &managed_config,
        &auth,
        preserve_official_auth,
        &provider.category,
        requires_openai_auth_mode,
        model_discovery_enabled,
    )?;
    if provider.category == "official" && load_codex_unified_session_history_enabled(db)? {
        final_config = unified_history::inject_unified_session_history_config(&final_config)?;
    }

    if provider.category != "official" {
        protect_live_codex_official_auth_for_switch(db, preserve_official_auth).await?;
    }

    write_codex_config_files(
        Some(db),
        &auth,
        previous_managed_config_toml.as_deref(),
        &final_config,
        Some(&provider_config),
        codex_catalog_tool_profile_for_provider(&provider, &gateway_addrs),
        preserve_official_auth,
        // Same predicate the projection used to strip `env_key` from
        // `final_config`; the live file still needs its own clear for a line
        // that only exists on disk (hand-added, or written by an older version).
        codex_projection_manages_provider_credential(&provider.category, &auth),
        model_discovery_enabled,
    )
    .await?;
    Ok(())
}

/// Merge common defaults with provider config while preserving explicit provider overrides.
fn append_toml_configs(provider: &str, common: &str) -> Result<String, String> {
    let provider_content = provider.trim();
    let common_content = common.trim();

    if provider_content.is_empty() {
        return Ok(common_content.to_string());
    }
    if common_content.is_empty() {
        return Ok(provider_content.to_string());
    }

    let provider_doc = parse_toml_document(provider_content, "provider config")?;
    let mut common_doc = parse_toml_document(common_content, "common config")?;

    merge_toml_tables(common_doc.as_table_mut(), provider_doc.as_table());
    Ok(common_doc.to_string())
}

/// Write auth.json and config.toml files
///
/// `manages_provider_credential` is [`codex_projection_manages_provider_credential`]
/// for the provider being applied: the same decision the projection already made
/// on `next_managed_config_toml`, passed through so the live file cleanup can act
/// on it too.
async fn write_codex_config_files(
    db: Option<&crate::db::SqliteDbState>,
    managed_auth: &serde_json::Value,
    previous_managed_config_toml: Option<&str>,
    next_managed_config_toml: &str,
    model_catalog_settings: Option<&serde_json::Value>,
    catalog_tool_profile: CodexCatalogToolProfile,
    preserve_official_auth: bool,
    manages_provider_credential: bool,
    model_discovery_enabled: bool,
) -> Result<(), String> {
    let config_dir = if let Some(db) = db {
        get_codex_config_dir_from_db_async(db).await?
    } else {
        get_codex_config_dir()?
    };

    // Ensure directory exists
    if !config_dir.exists() {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create .codex directory: {}", e))?;
    }

    // Replace only AI Toolbox-managed auth fields and keep runtime-owned OAuth data.
    let auth_path = config_dir.join("auth.json");
    let existing_auth = if auth_path.exists() {
        let existing_auth_content = fs::read_to_string(&auth_path)
            .map_err(|e| format!("Failed to read auth.json: {}", e))?;
        serde_json::from_str(&existing_auth_content)
            .map_err(|e| format!("Failed to parse auth.json: {}", e))?
    } else {
        serde_json::json!({})
    };
    let empty_auth = serde_json::json!({});
    let auth_to_write = if preserve_official_auth {
        &empty_auth
    } else {
        managed_auth
    };
    let merged_auth = merge_codex_auth_json(&existing_auth, auth_to_write);
    let auth_content = serde_json::to_string_pretty(&merged_auth)
        .map_err(|e| format!("Failed to serialize auth: {}", e))?;
    fs::write(&auth_path, auth_content).map_err(|e| format!("Failed to write auth.json: {}", e))?;

    // Replace previous AI Toolbox managed config while preserving runtime-owned sections.
    let config_path = config_dir.join("config.toml");
    let existing_config_toml = if config_path.exists() {
        fs::read_to_string(&config_path)
            .map_err(|e| format!("Failed to read config.toml: {}", e))?
    } else {
        String::new()
    };
    let existing_config_toml =
        unified_history::strip_unified_session_history_config(&existing_config_toml)?;
    let has_model_catalog = !model_discovery_enabled
        && model_catalog_settings
            .map(|settings| !codex_catalog_model_specs(settings, next_managed_config_toml).is_empty())
            .unwrap_or(false);
    let catalog_settings = if model_discovery_enabled {
        None
    } else {
        model_catalog_settings
    };
    let next_managed_config_toml = prepare_codex_config_with_model_catalog_for_profile(
        &config_dir,
        catalog_settings,
        next_managed_config_toml,
        catalog_tool_profile,
    )?;
    let mut final_content = build_written_codex_config_toml(
        &existing_config_toml,
        previous_managed_config_toml,
        &next_managed_config_toml,
        manages_provider_credential,
    )?;
    if !has_model_catalog {
        final_content = set_codex_model_catalog_json_field(&final_content, false)?;
    }
    fs::write(config_path, final_content)
        .map_err(|e| format!("Failed to write config.toml: {}", e))?;

    Ok(())
}

/// Apply Codex config to files
#[ai_toolbox_rpc_macros::command]
pub async fn apply_codex_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
) -> Result<(), String> {
    if provider_id == CODEX_LOCAL_PROVIDER_ID {
        return Err("Local Codex provider must be saved before it can be applied".to_string());
    }
    if codex_gateway_takeover_active(&app) {
        return Err(
            "当前 Codex 已由网关接管，请通过网关代理切换入口切换渠道，或先恢复直连".to_string(),
        );
    }
    let db = state.db();
    ensure_codex_provider_native_for_direct(&db, Some(&app), &provider_id)?;
    apply_config_internal(&db, &app, &provider_id, false).await
}

/// Toggle is_disabled status for a provider
#[ai_toolbox_rpc_macros::command]
pub async fn toggle_codex_provider_disabled(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
    is_disabled: bool,
) -> Result<(), String> {
    if provider_id == CODEX_LOCAL_PROVIDER_ID {
        return Err("Local Codex provider must be saved before it can be changed".to_string());
    }
    let db = state.db();

    // Update is_disabled field in database
    let now = Local::now().to_rfc3339();
    db.with_conn(|conn| {
        db_patch_fields(
            conn,
            DbTable::CliProvider(Cli::Codex),
            &provider_id,
            &[
                ("is_disabled", serde_json::Value::Bool(is_disabled)),
                ("updated_at", serde_json::Value::String(now.clone())),
            ],
        )
        .map(|_| ())
    })?;

    // If this provider is applied and now disabled, re-apply config to update files
    let provider = query_codex_provider_by_id(&db, &provider_id).await.ok();

    if let Some(provider_value) = provider {
        if provider_value.is_applied {
            // Re-apply config to update files (will check is_disabled internally)
            apply_config_internal(&db, &app, &provider_id, false).await?;
        }
    }

    Ok(())
}

/// Internal function to apply config
pub async fn apply_config_internal<R: crate::host::Runtime>(
    db: &crate::db::SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider_id: &str,
    from_tray: bool,
) -> Result<(), String> {
    apply_config_internal_with_sync(db, app, provider_id, from_tray, true).await
}

pub async fn apply_config_internal_with_sync<R: crate::host::Runtime>(
    db: &crate::db::SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider_id: &str,
    from_tray: bool,
    emit_sync_request: bool,
) -> Result<(), String> {
    apply_config_internal_with_events(db, app, provider_id, from_tray, true, emit_sync_request)
        .await
}

pub async fn apply_config_internal_without_events<R: crate::host::Runtime>(
    db: &crate::db::SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider_id: &str,
) -> Result<(), String> {
    apply_config_internal_with_events(db, app, provider_id, false, false, false).await
}

async fn apply_config_internal_with_events<R: crate::host::Runtime>(
    db: &crate::db::SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider_id: &str,
    from_tray: bool,
    emit_config_changed: bool,
    emit_sync_request: bool,
) -> Result<(), String> {
    if provider_id == CODEX_LOCAL_PROVIDER_ID {
        return Err("Local Codex provider must be saved before it can be applied".to_string());
    }
    // Apply config to files
    apply_config_to_file(db, provider_id).await?;

    // Best-effort mirror into Paseo. A failure here must never fail the
    // provider apply itself; the setting only controls the side copy.
    sync_paseo_models_after_apply(db, provider_id).await;

    // Update is_applied status in SQLite.
    update_is_applied_status(db, provider_id).await?;
    // Keep official account markers consistent no matter which path applied
    // the provider (page, tray, gateway switch): only an official runtime may
    // own account "applied" tags.
    let provider = query_codex_provider_by_id(db, provider_id).await?;
    if provider.category == "official" {
        sync_codex_official_account_apply_status(db, provider_id).await?;
    } else {
        clear_all_codex_official_account_apply_status(db).await?;
    }

    if emit_config_changed {
        let payload = if from_tray { "tray" } else { "window" };
        let _ = app.emit("config-changed", payload);
    }

    // Trigger WSL sync via event (Windows only)
    if emit_sync_request {
        #[cfg(target_os = "windows")]
        let _ = app.emit("wsl-sync-request-codex", ());
    }

    record_last_used_best_effort(db, "codex", provider_id);

    Ok(())
}

/// Mirror the applied provider's Codex model catalog into Paseo when the user
/// enabled the setting. Best-effort: the provider apply already succeeded.
async fn sync_paseo_models_after_apply(db: &crate::db::SqliteDbState, provider_id: &str) {
    let settings = match crate::settings::store::load_settings_from_sqlite_state(db) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!("Failed to read settings for Paseo model sync: {error}");
            return;
        }
    };
    if !settings.sync_codex_models_to_paseo {
        return;
    }

    let provider = match get_codex_provider_from_sqlite(db, provider_id) {
        Ok(Some(provider)) => provider,
        Ok(None) => return,
        Err(error) => {
            log::warn!("Failed to load Codex provider for Paseo model sync: {error}");
            return;
        }
    };

    match crate::coding::paseo::sync_local_models(
        crate::coding::paseo::PaseoProvider::Codex,
        &provider.settings_config,
    )
    .await
    {
        Ok(crate::coding::paseo::PaseoLocalSyncOutcome::Synced) => {
            log::info!("Synced Codex model list to Paseo");
        }
        Ok(outcome) => {
            log::debug!("Paseo Codex model sync skipped: {outcome:?}");
        }
        Err(error) => {
            log::warn!("Paseo Codex model sync failed: {error}");
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexPaseoModelSyncToggleInput {
    pub enabled: bool,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexPaseoModelSyncToggleResult {
    pub enabled: bool,
    /// Stable warning code when the setting was saved but the immediate local
    /// sync could not run. `None` means the sync succeeded or was not needed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_warning: Option<String>,
}

/// Persist the "sync Codex models to Paseo" switch and, when switching on,
/// immediately mirror the currently applied provider into the local Paseo
/// config. WSL/SSH copies follow on their next sync.
#[ai_toolbox_rpc_macros::command]
pub async fn set_codex_paseo_model_sync_enabled(
    state: crate::host::State<'_, SqliteDbState>,
    input: CodexPaseoModelSyncToggleInput,
) -> Result<CodexPaseoModelSyncToggleResult, String> {
    let db = state.db();
    let mut settings = crate::settings::store::load_settings_from_sqlite_state(&db)?;
    if settings.sync_codex_models_to_paseo != input.enabled {
        settings.sync_codex_models_to_paseo = input.enabled;
        crate::settings::store::save_settings_to_sqlite_state(&db, &settings)?;
    }

    let mut sync_warning = None;
    if input.enabled {
        match list_codex_providers_from_sqlite(&db) {
            Ok(providers) => match providers.into_iter().find(|provider| provider.is_applied) {
                Some(provider) => {
                    match crate::coding::paseo::sync_local_models(
                        crate::coding::paseo::PaseoProvider::Codex,
                        &provider.settings_config,
                    )
                    .await
                    {
                        Ok(crate::coding::paseo::PaseoLocalSyncOutcome::Synced) => {}
                        Ok(crate::coding::paseo::PaseoLocalSyncOutcome::ConfigMissing) => {
                            sync_warning = Some("paseo_config_missing".to_string());
                        }
                        Ok(crate::coding::paseo::PaseoLocalSyncOutcome::NoModels) => {
                            sync_warning = Some("no_models".to_string());
                        }
                        Err(error) => {
                            log::warn!("Immediate Paseo Codex model sync failed: {error}");
                            sync_warning = Some("sync_failed".to_string());
                        }
                    }
                }
                None => sync_warning = Some("no_applied_provider".to_string()),
            },
            Err(error) => {
                log::warn!("Failed to list Codex providers for Paseo sync: {error}");
                sync_warning = Some("sync_failed".to_string());
            }
        }
    }

    Ok(CodexPaseoModelSyncToggleResult {
        enabled: input.enabled,
        sync_warning,
    })
}

/// Best-effort "recently used" marker for provider list sorting. Failures must
/// never break the provider apply flow itself.
fn record_last_used_best_effort(db: &crate::db::SqliteDbState, module: &str, provider_id: &str) {
    if let Err(error) =
        crate::settings::provider_list_state::record_provider_last_used_in_sqlite_state(
            db,
            module,
            provider_id,
        )
    {
        log::warn!("Failed to record provider last-used for {module}:{provider_id}: {error}");
    }
}

// ============================================================================
// Codex Prompt Config Commands
// ============================================================================

#[ai_toolbox_rpc_macros::command]
pub async fn list_codex_prompt_configs(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<CodexPromptConfig>, String> {
    let db = state.db();

    let prompts = list_codex_prompts_from_sqlite(db)?;
    if prompts.is_empty() {
        if let Some(local_config) = get_local_prompt_config(Some(db)).await? {
            return Ok(vec![local_config]);
        }
    }
    Ok(prompts)
}

#[ai_toolbox_rpc_macros::command]
pub async fn create_codex_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPromptConfigInput,
) -> Result<CodexPromptConfig, String> {
    let db = state.db();
    let now = Local::now().to_rfc3339();

    let next_sort_index = db.with_conn(|conn| {
        Ok(db_max_i64(
            conn,
            DbTable::CliConfig(Cli::Codex, CliConfigKind::Prompt),
            &JsonFieldPath::new("sort_index")?,
        )?
        .map(|value| value as i32 + 1)
        .unwrap_or(0))
    })?;

    let content = CodexPromptConfigContent {
        name: input.name,
        content: input.content,
        is_applied: false,
        sort_index: Some(next_sort_index),
        created_at: now.clone(),
        updated_at: now,
    };

    let prompt_id = db_new_id();
    put_codex_prompt_to_sqlite(db, &prompt_id, &content)?;

    let created_config = CodexPromptConfig {
        id: prompt_id,
        name: content.name,
        content: content.content,
        is_applied: content.is_applied,
        sort_index: content.sort_index,
        created_at: Some(content.created_at),
        updated_at: Some(content.updated_at),
    };

    let _ = app.emit("config-changed", "window");

    Ok(created_config)
}

#[ai_toolbox_rpc_macros::command]
pub async fn update_codex_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPromptConfigInput,
) -> Result<CodexPromptConfig, String> {
    let config_id = input
        .id
        .ok_or_else(|| "ID is required for update".to_string())?;
    let db = state.db();
    let existing_prompt = get_codex_prompt_from_sqlite(db, &config_id)?
        .ok_or_else(|| format!("Prompt config '{}' not found", config_id))?;

    let (created_at, is_applied, sort_index) = {
        let prompt = existing_prompt;
        (
            prompt
                .created_at
                .unwrap_or_else(|| Local::now().to_rfc3339()),
            prompt.is_applied,
            prompt.sort_index,
        )
    };

    let now = Local::now().to_rfc3339();
    let content = CodexPromptConfigContent {
        name: input.name,
        content: input.content.clone(),
        is_applied,
        sort_index,
        created_at,
        updated_at: now.clone(),
    };
    put_codex_prompt_to_sqlite(db, &config_id, &content)?;

    if is_applied {
        write_prompt_content_to_file(Some(&db), Some(input.content.as_str())).await?;
        emit_prompt_sync_requests(&app);
    }

    let _ = app.emit("config-changed", "window");

    Ok(CodexPromptConfig {
        id: config_id,
        name: content.name,
        content: content.content,
        is_applied,
        sort_index,
        created_at: Some(content.created_at),
        updated_at: Some(now),
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn delete_codex_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    // Only delete the DB prompt record.
    // Keep the live AGENTS.md / prompt file on disk so deleting a saved prompt
    // never wipes the local runtime file. Matches Claude Code / OpenCode.
    let db = state.db();
    delete_codex_prompt_from_sqlite(db, &id)?;

    let _ = app.emit("config-changed", "window");
    Ok(())
}

pub async fn apply_prompt_config_internal<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: &crate::host::AppHandle<R>,
    config_id: &str,
    from_tray: bool,
) -> Result<(), String> {
    apply_prompt_config_internal_with_events(state, app, config_id, from_tray, true).await
}

pub async fn apply_prompt_config_internal_without_events<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: &crate::host::AppHandle<R>,
    config_id: &str,
) -> Result<(), String> {
    apply_prompt_config_internal_with_events(state, app, config_id, false, false).await
}

async fn apply_prompt_config_internal_with_events<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: &crate::host::AppHandle<R>,
    config_id: &str,
    from_tray: bool,
    emit_events: bool,
) -> Result<(), String> {
    if config_id == CODEX_LOCAL_PROVIDER_ID {
        let db = state.db();
        let local_prompt = get_local_prompt_config(Some(&db))
            .await?
            .ok_or_else(|| "Local default prompt not found".to_string())?;
        write_prompt_content_to_file(Some(&db), Some(local_prompt.content.as_str())).await?;

        if emit_events {
            let payload = if from_tray { "tray" } else { "window" };
            let _ = app.emit("config-changed", payload);
            emit_prompt_sync_requests(app);
        }

        return Ok(());
    }

    let db = state.db();
    let prompt_config = get_codex_prompt_from_sqlite(db, config_id)?
        .ok_or_else(|| format!("Prompt config '{}' not found", config_id))?;

    let now = Local::now().to_rfc3339();

    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, DbTable::CliConfig(Cli::Codex, CliConfigKind::Prompt), Some(config_id), &now)
    })?;
    write_prompt_content_to_file(Some(&db), Some(prompt_config.content.as_str())).await?;

    if emit_events {
        let payload = if from_tray { "tray" } else { "window" };
        let _ = app.emit("config-changed", payload);
        emit_prompt_sync_requests(app);
    }

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn apply_codex_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    config_id: String,
) -> Result<(), String> {
    apply_prompt_config_internal(state, &app, &config_id, false).await
}

fn disable_prompt_config_at_root(
    db: &SqliteDbState,
    config_id: &str,
    root: &Path,
) -> Result<(), String> {
    get_codex_prompt_from_sqlite(db, config_id)?
        .ok_or_else(|| format!("Prompt config '{}' not found", config_id))?;

    for file_name in runtime_location::CODEX_PROMPT_FILE_NAMES {
        let prompt_path = root.join(file_name);
        if prompt_path.try_exists().map_err(|error| {
            format!(
                "Failed to inspect Codex prompt file ({}): {error}",
                prompt_path.display()
            )
        })? {
            write_prompt_content_file(&prompt_path, Some(""), "Codex")?;
        }
    }

    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| db_update_applied_status(conn, DbTable::CliConfig(Cli::Codex, CliConfigKind::Prompt), None, &now))
}

#[ai_toolbox_rpc_macros::command]
pub async fn disable_codex_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    config_id: String,
) -> Result<(), String> {
    let db = state.db();
    let root = get_codex_config_dir_from_db_async(db).await?;
    disable_prompt_config_at_root(db, &config_id, &root)?;

    let _ = app.emit("config-changed", "window");
    emit_prompt_sync_requests(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn reorder_codex_prompt_configs(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    ids: Vec<String>,
) -> Result<(), String> {
    let db = state.db();

    for (index, id) in ids.iter().enumerate() {
        db.with_conn(|conn| {
            db_patch_fields(
                conn,
                DbTable::CliConfig(Cli::Codex, CliConfigKind::Prompt),
                id,
                &[(
                    "sort_index",
                    serde_json::Value::Number((index as i64).into()),
                )],
            )
            .map(|_| ())
        })?;
    }

    let _ = db;
    let _ = app.emit("config-changed", "window");

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn save_codex_local_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexPromptConfigInput,
) -> Result<CodexPromptConfig, String> {
    let prompt_content = if input.content.trim().is_empty() {
        let db = state.db();
        get_local_prompt_config(Some(&db))
            .await?
            .map(|config| config.content)
            .unwrap_or_default()
    } else {
        input.content
    };

    let created = create_codex_prompt_config(
        state.clone(),
        app.clone(),
        CodexPromptConfigInput {
            id: None,
            name: input.name,
            content: prompt_content,
        },
    )
    .await?;

    apply_prompt_config_internal(state.clone(), &app, &created.id, false).await?;

    let db = state.db();
    Ok(get_codex_prompt_from_sqlite(db, &created.id)?.unwrap_or(created))
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_codex_all_api_hub_providers(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<CodexAllApiHubProvidersResult, String> {
    let _ = state;
    let discovery = all_api_hub::list_provider_candidates()?;

    let providers = discovery
        .providers
        .iter()
        .map(|candidate| CodexAllApiHubProvider {
            provider_id: candidate.provider_id.clone(),
            name: candidate.name.clone(),
            npm: Some(candidate.npm.clone()),
            base_url: candidate.base_url.clone(),
            requires_browser_open: candidate
                .auth_type
                .as_deref()
                .map(|value| value.trim().eq_ignore_ascii_case("cookie"))
                .unwrap_or(false),
            is_disabled: candidate.is_disabled,
            has_api_key: candidate
                .api_key
                .as_ref()
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            api_key_preview: candidate
                .api_key
                .as_ref()
                .map(|value| all_api_hub::mask_api_key_preview(value)),
            balance_usd: candidate.balance_usd,
            balance_cny: candidate.balance_cny,
            site_name: candidate.site_name.clone(),
            site_type: candidate.site_type.clone(),
            account_label: candidate.account_label.clone(),
            source_profile_name: candidate.source_profile_name.clone(),
            source_extension_id: candidate.source_extension_id.clone(),
            provider_config: serde_json::to_value(all_api_hub::candidate_to_opencode_provider(
                candidate,
            ))
            .unwrap_or_else(|_| serde_json::json!({})),
        })
        .collect();

    Ok(CodexAllApiHubProvidersResult {
        found: discovery.found,
        profiles: discovery.profiles,
        providers,
        message: discovery.message,
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn resolve_codex_all_api_hub_providers(
    state: crate::host::State<'_, SqliteDbState>,
    request: ResolveCodexAllApiHubProvidersRequest,
) -> Result<Vec<CodexAllApiHubProvider>, String> {
    let providers =
        all_api_hub::resolve_provider_candidates_with_keys(&state, &request.provider_ids).await?;

    Ok(providers
        .iter()
        .map(|candidate| CodexAllApiHubProvider {
            provider_id: candidate.provider_id.clone(),
            name: candidate.name.clone(),
            npm: Some(candidate.npm.clone()),
            base_url: candidate.base_url.clone(),
            requires_browser_open: candidate
                .auth_type
                .as_deref()
                .map(|value| value.trim().eq_ignore_ascii_case("cookie"))
                .unwrap_or(false),
            is_disabled: candidate.is_disabled,
            has_api_key: candidate
                .api_key
                .as_ref()
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            api_key_preview: candidate
                .api_key
                .as_ref()
                .map(|value| all_api_hub::mask_api_key_preview(value)),
            balance_usd: candidate.balance_usd,
            balance_cny: candidate.balance_cny,
            site_name: candidate.site_name.clone(),
            site_type: candidate.site_type.clone(),
            account_label: candidate.account_label.clone(),
            source_profile_name: candidate.source_profile_name.clone(),
            source_extension_id: candidate.source_extension_id.clone(),
            provider_config: serde_json::to_value(all_api_hub::candidate_to_opencode_provider(
                candidate,
            ))
            .unwrap_or_else(|_| serde_json::json!({})),
        })
        .collect())
}

/// Read current Codex settings from files
#[ai_toolbox_rpc_macros::command]
pub async fn read_codex_settings(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<CodexSettings, String> {
    let db = state.db();
    read_codex_settings_from_disk(Some(&db)).await
}

#[cfg(test)]
mod tests {
    use super::{
        aggregate_catalog_from_entries, aggregate_site_model_specs, append_toml_configs,
        build_codex_launch_catalog, build_managed_codex_config, build_written_codex_config_toml,
        capture_codex_pre_aggregate_catalog,
        codex_aggregate_catalog_entries, codex_aggregate_catalog_entries_with_failover,
        codex_aggregate_slug_table, codex_apply_persistent_catalog_fields,
        codex_catalog_display_name, codex_catalog_effective_input_modalities,
        codex_catalog_model_specs, codex_catalog_tool_profile_for_provider,
        codex_feature_overrides_for_tool_profile, codex_model_catalog_entry,
        codex_model_officially_offers_persistent, codex_tool_profile_from_preset_value,
        codex_vendor_catalog_model_entry, derive_codex_model_catalog_url,
        ensure_codex_model_catalog_pointer, extract_codex_common_config_from_settings_toml,
        extract_provider_settings_for_storage, fill_template_fields_from_static,
        heal_dangling_codex_model_provider, infer_codex_provider_category_from_settings,
        merge_codex_auth_json, merge_remote_codex_official_models, normalize_codex_model_tier,
        normalize_codex_requires_openai_auth_mode, prepare_codex_config_with_model_catalog,
        prepare_codex_config_with_model_catalog_for_profile,
        project_codex_auth_to_runtime_config, project_codex_auth_to_runtime_config_with_mode,
        read_codex_aggregate_selection, read_codex_catalog_preview, remove_codex_aggregate_catalog,
        resolve_codex_requires_openai_auth_mode, resolve_local_provider_meta,
        restore_codex_pre_aggregate_catalog, sanitize_codex_catalog_input_modalities,
        static_codex_official_models, strip_codex_common_config_from_toml,
        write_codex_aggregate_catalog, AggregateCatalogEntry, CodexCatalogModelSpec,
        CodexCatalogToolProfile, CodexHistoryRuntimeSource, CodexHistorySourceCandidate,
        CodexHistorySourceMode,
        RemoteCodexModel, RequiresOpenaiAuthMode, AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME,
        CODEX_BUILTIN_IMAGE_MODEL_ID, CODEX_DEFAULT_CONTEXT_WINDOW,
        CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY, HIDDEN_ALIAS_PRIORITY_BASE,
    };
    use crate::coding::codex::types::{CodexProvider, CodexProviderInput};
    use crate::coding::codex::unified_history;
    use crate::coding::proxy_gateway::aggregate_naming::{
        AggregateNamingConfig, AggregateNamingMode,
    };
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use toml_edit::DocumentMut;

    fn history_source_candidate(
        root: &str,
        source: CodexHistoryRuntimeSource,
    ) -> CodexHistorySourceCandidate {
        CodexHistorySourceCandidate {
            root_dir: PathBuf::from(root),
            source,
            distro: (source == CodexHistoryRuntimeSource::Wsl).then(|| "Ubuntu".to_string()),
        }
    }

    #[test]
    fn disabling_prompt_clears_fallback_files_and_keeps_saved_content() {
        for file_names in [
            vec!["AGENTS.md"],
            vec!["AGENTS.override.md"],
            vec!["AGENTS.md", "AGENTS.override.md"],
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let database = crate::db::SqliteDbState::in_memory_for_test().unwrap();
            let saved = super::CodexPromptConfigContent {
                name: "Saved prompt".to_string(),
                content: "saved instructions".to_string(),
                is_applied: true,
                sort_index: Some(0),
                created_at: "2026-09-06T00:00:00Z".to_string(),
                updated_at: "2026-09-06T00:00:00Z".to_string(),
            };
            super::put_codex_prompt_to_sqlite(&database, "prompt", &saved).unwrap();
            for file_name in &file_names {
                std::fs::write(root.join(file_name), "runtime instructions").unwrap();
            }

            super::disable_prompt_config_at_root(&database, "prompt", root).unwrap();

            for file_name in &file_names {
                assert_eq!(std::fs::read_to_string(root.join(file_name)).unwrap(), "");
            }
            let active_path = super::runtime_location::resolve_codex_prompt_file_path(root);
            assert!(super::read_prompt_content_file(&active_path, "Codex")
                .unwrap()
                .is_none());
            let stored = super::get_codex_prompt_from_sqlite(&database, "prompt")
                .unwrap()
                .unwrap();
            assert!(!stored.is_applied);
            assert_eq!(stored.content, saved.content);
            super::write_prompt_content_file(&active_path, Some(&stored.content), "Codex").unwrap();
            assert_eq!(
                super::read_prompt_content_file(
                    &super::runtime_location::resolve_codex_prompt_file_path(root),
                    "Codex",
                )
                .unwrap(),
                Some(saved.content),
            );
        }
    }

    #[test]
    fn codex_history_source_all_prefers_local_when_available() {
        let candidates = vec![
            history_source_candidate("C:/Users/me/.codex", CodexHistoryRuntimeSource::Local),
            history_source_candidate(
                r"\\wsl.localhost\Ubuntu\home\me\.codex",
                CodexHistoryRuntimeSource::Wsl,
            ),
        ];

        let selected =
            super::select_codex_history_source_candidate(CodexHistorySourceMode::All, &candidates)
                .expect("selected source");

        assert_eq!(selected.source, CodexHistoryRuntimeSource::Local);
        assert_eq!(selected.root_dir, PathBuf::from("C:/Users/me/.codex"));
    }

    #[test]
    fn codex_history_source_all_uses_wsl_when_it_is_the_only_source() {
        let candidates = vec![history_source_candidate(
            r"\\wsl.localhost\Ubuntu\home\me\.codex",
            CodexHistoryRuntimeSource::Wsl,
        )];

        let selected =
            super::select_codex_history_source_candidate(CodexHistorySourceMode::All, &candidates)
                .expect("selected source");

        assert_eq!(selected.source, CodexHistoryRuntimeSource::Wsl);
    }

    #[test]
    fn codex_history_source_wsl_requires_available_wsl_source() {
        let candidates = vec![history_source_candidate(
            "C:/Users/me/.codex",
            CodexHistoryRuntimeSource::Local,
        )];

        let error =
            super::select_codex_history_source_candidate(CodexHistorySourceMode::Wsl, &candidates)
                .expect_err("wsl should be unavailable");

        assert!(error.contains("WSL source is unavailable"));
    }

    #[test]
    fn normalize_codex_model_tier_matches_cli_proxy_plan_mapping() {
        assert_eq!(normalize_codex_model_tier("free"), "free");
        assert_eq!(normalize_codex_model_tier("team"), "team");
        assert_eq!(normalize_codex_model_tier("business"), "team");
        assert_eq!(normalize_codex_model_tier("go"), "team");
        assert_eq!(normalize_codex_model_tier("plus"), "plus");
        assert_eq!(normalize_codex_model_tier("pro"), "pro");
        assert_eq!(normalize_codex_model_tier(""), "pro");
        assert_eq!(normalize_codex_model_tier("unknown"), "pro");
    }

    #[test]
    fn static_codex_official_models_adds_builtin_image_model() {
        let free_models = static_codex_official_models("free");
        let pro_models = static_codex_official_models("pro");

        assert!(free_models
            .iter()
            .any(|model| model.id == CODEX_BUILTIN_IMAGE_MODEL_ID));
        assert!(pro_models
            .iter()
            .any(|model| model.id == CODEX_BUILTIN_IMAGE_MODEL_ID));
        assert!(!free_models
            .iter()
            .any(|model| model.id == "gpt-5.3-codex-spark"));
        assert!(pro_models
            .iter()
            .any(|model| model.id == "gpt-5.3-codex-spark"));
    }

    #[test]
    fn merge_remote_codex_official_models_replaces_remote_builtin_with_local_definition() {
        let models = merge_remote_codex_official_models(vec![
            RemoteCodexModel {
                id: "gpt-5.3-codex".to_string(),
                display_name: Some("GPT 5.3 Codex".to_string()),
                owned_by: Some("openai".to_string()),
                created: None,
            },
            RemoteCodexModel {
                id: CODEX_BUILTIN_IMAGE_MODEL_ID.to_string(),
                display_name: Some("Remote Image".to_string()),
                owned_by: Some("remote".to_string()),
                created: None,
            },
        ]);

        let image_models: Vec<_> = models
            .iter()
            .filter(|model| model.id == CODEX_BUILTIN_IMAGE_MODEL_ID)
            .collect();
        assert_eq!(image_models.len(), 1);
        assert_eq!(image_models[0].name.as_deref(), Some("GPT Image 2"));
        assert_eq!(image_models[0].owned_by.as_deref(), Some("openai"));
    }

    #[test]
    fn append_toml_configs_keeps_common_root_keys_at_root() {
        let provider = r#"
model_provider = "custom"

[model_providers.custom]
name = "custom"
wire_api = "responses"
requires_openai_auth = true
"#;

        let common = r#"
approval_policy = "never"
sandbox_mode = "danger-full-access"
"#;

        let merged = append_toml_configs(provider, common).unwrap();
        let doc: DocumentMut = merged.parse().unwrap();

        assert_eq!(doc["approval_policy"].as_str(), Some("never"));
        assert_eq!(doc["sandbox_mode"].as_str(), Some("danger-full-access"));
        assert_eq!(
            doc["model_providers"]["custom"]["name"].as_str(),
            Some("custom")
        );
    }

    #[test]
    fn append_toml_configs_merges_common_tables_without_overwriting_provider_table() {
        let provider = r#"
[model_providers.custom]
name = "custom"
"#;

        let common = r#"
[model_providers.custom]
wire_api = "responses"
"#;

        let merged = append_toml_configs(provider, common).unwrap();
        let doc: DocumentMut = merged.parse().unwrap();

        assert_eq!(
            doc["model_providers"]["custom"]["name"].as_str(),
            Some("custom")
        );
        assert_eq!(
            doc["model_providers"]["custom"]["wire_api"].as_str(),
            Some("responses")
        );
    }

    #[test]
    fn append_toml_configs_keeps_explicit_provider_scalar_overrides() {
        let provider = r#"
model = "glm-5.2"
model_reasoning_effort = "high"
"#;
        let common = r#"
model = "gpt-5.4"
model_reasoning_effort = "medium"
approval_policy = "never"
"#;

        let merged = append_toml_configs(provider, common).unwrap();
        let doc: DocumentMut = merged.parse().unwrap();

        assert_eq!(doc["model"].as_str(), Some("glm-5.2"));
        assert_eq!(doc["model_reasoning_effort"].as_str(), Some("high"));
        assert_eq!(doc["approval_policy"].as_str(), Some("never"));
    }

    #[test]
    fn codex_model_catalog_dedupes_identical_rows_keeps_distinct_display_names() {
        let settings = json!({
            "autoReviewModelOverride": "gpt-5.5",
            "modelCatalog": {
                "models": [
                    {
                        "model": "deepseek-v4-flash",
                        "displayName": "DeepSeek Flash",
                        "contextWindow": "64000",
                        "reasoningLevels": ["low", "high", "max", "ultra"],
                        "defaultReasoningLevel": "max"
                    },
                    {
                        // Fully identical to the first row → collapsed.
                        "model": "deepseek-v4-flash",
                        "displayName": "DeepSeek Flash"
                    },
                    {
                        // Same model, different display name → kept, so the
                        // same upstream model can appear twice in the Codex
                        // model picker under different menu names.
                        "model": "deepseek-v4-flash",
                        "displayName": "Flash Alias"
                    },
                    {
                        "model": "kimi-k2"
                    }
                ]
            }
        });

        let specs = codex_catalog_model_specs(
            &settings,
            "model = \"gpt-5.5\"\nmodel_context_window = 256000",
        );

        // The default model is missing from the mapping, so the provider-level
        // override's model is seeded as a catalog entry to keep auto-review
        // resolvable.
        assert_eq!(specs.len(), 4);
        assert_eq!(specs[0].model, "deepseek-v4-flash");
        assert_eq!(specs[0].display_name.as_deref(), Some("DeepSeek Flash"));
        assert_eq!(specs[0].context_window, Some(64_000));
        assert_eq!(
            specs[0].auto_review_model_override.as_deref(),
            Some("gpt-5.5")
        );
        // Reasoning fields survive into the spec (canonical filtering happens
        // later at catalog-entry generation).
        assert_eq!(
            specs[0].reasoning_levels,
            Some(vec![
                "low".to_string(),
                "high".to_string(),
                "max".to_string(),
                "ultra".to_string()
            ])
        );
        assert_eq!(specs[0].default_reasoning_level.as_deref(), Some("max"));
        assert_eq!(specs[1].model, "deepseek-v4-flash");
        assert_eq!(specs[1].display_name.as_deref(), Some("Flash Alias"));
        assert_eq!(specs[1].context_window, None);
        assert_eq!(specs[1].reasoning_levels, None);
        assert_eq!(specs[1].default_reasoning_level, None);
        assert_eq!(
            specs[1].auto_review_model_override.as_deref(),
            Some("gpt-5.5")
        );
        assert_eq!(specs[2].model, "kimi-k2");
        assert_eq!(specs[2].display_name, None);
        assert_eq!(specs[2].context_window, None);
        assert_eq!(
            specs[2].auto_review_model_override.as_deref(),
            Some("gpt-5.5")
        );
        assert_eq!(specs[3].model, "gpt-5.5");
        assert_eq!(specs[3].context_window, None);
        assert_eq!(specs[3].reasoning_levels, None);
        assert_eq!(specs[3].default_reasoning_level, None);
        assert_eq!(
            specs[3].auto_review_model_override.as_deref(),
            Some("gpt-5.5")
        );
    }

    #[test]
    fn launch_catalog_publishes_provider_mapping() {
        let settings = json!({
            "modelCatalog": {
                "models": [
                    {
                        "model": "deepseek-v4.1-flash",
                        "displayName": "DeepSeek V4.1 Flash",
                        "contextWindow": 1000000
                    },
                    {
                        "model": "glm-5.3",
                        "displayName": "GLM-5.3"
                    }
                ]
            }
        });

        let catalog = build_codex_launch_catalog(
            &settings,
            "model = \"deepseek-v4.1-flash\"\n",
            CodexCatalogToolProfile::Full,
        )
        .unwrap();
        let models = catalog["models"].as_array().unwrap();

        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["slug"].as_str(), Some("deepseek-v4.1-flash"));
        assert_eq!(models[0]["context_window"].as_u64(), Some(1_000_000));
        assert_eq!(models[1]["slug"].as_str(), Some("glm-5.3"));
    }

    #[test]
    fn launch_catalog_seeds_session_model_when_mapping_is_empty() {
        let catalog = build_codex_launch_catalog(
            &json!({}),
            "model = \"deepseek-v4-1-flash-261017\"\n",
            CodexCatalogToolProfile::Full,
        )
        .unwrap();
        let models = catalog["models"].as_array().unwrap();

        assert_eq!(models.len(), 1);
        assert_eq!(
            models[0]["slug"].as_str(),
            Some("deepseek-v4-1-flash-261017")
        );
    }

    #[test]
    fn launch_catalog_appends_session_model_missing_from_mapping() {
        let settings = json!({
            "modelCatalog": {
                "models": [{ "model": "glm-5.3" }]
            }
        });

        let catalog = build_codex_launch_catalog(
            &settings,
            "model = \"deepseek-v4.1-flash\"\n",
            CodexCatalogToolProfile::Full,
        )
        .unwrap();
        let slugs: Vec<&str> = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|model| model["slug"].as_str())
            .collect();

        assert_eq!(slugs, vec!["glm-5.3", "deepseek-v4.1-flash"]);
    }

    #[test]
    fn launch_catalog_requires_at_least_one_model() {
        assert!(build_codex_launch_catalog(
            &json!({}),
            "",
            CodexCatalogToolProfile::NativeSafe
        )
        .is_none());
    }

    const ARK_RESPONSES_CONFIG: &str = r#"
model = "doubao-seed-2-1-pro"
model_provider = "custom"

[model_providers.custom]
name = "OpenAI"
base_url = "https://ark.cn-beijing.volces.com/api/v3"
wire_api = "responses"
"#;

    fn settings_config_with_toml(config_toml: &str) -> String {
        json!({ "config": config_toml }).to_string()
    }

    fn catalog_spec(model: &str) -> CodexCatalogModelSpec {
        CodexCatalogModelSpec {
            model: model.to_string(),
            display_name: None,
            context_window: None,
            auto_review_model_override: None,
            reasoning_levels: None,
            default_reasoning_level: None,
            service_tiers: None,
            input_modalities: None,
        }
    }

    fn supported_reasoning_efforts(entry: &Value) -> Vec<&str> {
        entry["supported_reasoning_levels"]
            .as_array()
            .expect("supported_reasoning_levels array")
            .iter()
            .filter_map(|level| level.get("effort").and_then(Value::as_str))
            .collect()
    }

    fn codex_provider_for_catalog_profile(
        category: &str,
        settings_config: &str,
        meta: Option<Value>,
    ) -> CodexProvider {
        CodexProvider {
            id: "test-provider".to_string(),
            name: "Test Provider".to_string(),
            category: category.to_string(),
            settings_config: settings_config.to_string(),
            source_provider_id: None,
            website_url: None,
            notes: None,
            icon: None,
            icon_color: None,
            sort_index: None,
            meta,
            is_applied: false,
            is_disabled: false,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn native_safe_catalog_entry_omits_private_tool_types() {
        let spec = catalog_spec("doubao-seed-2-1-pro");

        let full = codex_model_catalog_entry(&spec, 0, None, CodexCatalogToolProfile::Full);
        assert_eq!(full["apply_patch_tool_type"], json!("freeform"));
        assert_eq!(full["supports_search_tool"], json!(true));

        let safe = codex_model_catalog_entry(&spec, 0, None, CodexCatalogToolProfile::NativeSafe);
        assert!(safe.get("apply_patch_tool_type").is_none());
        assert!(safe.get("web_search_tool_type").is_none());
        assert!(safe.get("default_verbosity").is_none());
        assert_eq!(safe["supports_search_tool"], json!(false));
        assert_eq!(safe["multi_agent_version"], json!("disabled"));
        assert_eq!(safe["shell_type"], json!("unified_exec"));
        assert_eq!(safe["support_verbosity"], json!(false));
        assert_eq!(safe["supports_parallel_tool_calls"], json!(false));
        assert_eq!(safe["supports_image_detail_original"], json!(false));
        assert_eq!(safe["supports_reasoning_summaries"], json!(true));
        assert_eq!(safe["default_reasoning_summary"], json!("none"));
    }

    #[test]
    fn catalog_tool_profile_respects_provider_override() {
        let ark_settings = settings_config_with_toml(ARK_RESPONSES_CONFIG);
        let safe_provider = codex_provider_for_catalog_profile(
            "custom",
            &ark_settings,
            Some(json!({ "codexResponsesToolProfile": "safe" })),
        );
        assert_eq!(
            codex_catalog_tool_profile_for_provider(&safe_provider, &[]),
            CodexCatalogToolProfile::NativeSafe
        );

        let full_provider = codex_provider_for_catalog_profile(
            "custom",
            &ark_settings,
            Some(json!({ "codexResponsesToolProfile": "full" })),
        );
        assert_eq!(
            codex_catalog_tool_profile_for_provider(&full_provider, &[]),
            CodexCatalogToolProfile::Full
        );
    }

    #[test]
    fn managed_config_writes_untrusted_as_tool_output_message_for_safe_profile() {
        let ark_settings = settings_config_with_toml(ARK_RESPONSES_CONFIG);
        let safe_provider = codex_provider_for_catalog_profile(
            "custom",
            &ark_settings,
            Some(json!({ "codexResponsesToolProfile": "safe" })),
        );
        let safe_managed = build_managed_codex_config(
            &safe_provider.settings_config,
            None,
            codex_feature_overrides_for_tool_profile(codex_catalog_tool_profile_for_provider(
                &safe_provider,
                &[],
            )),
        )
        .unwrap();
        let safe_document: DocumentMut = safe_managed.parse().unwrap();
        assert_eq!(
            safe_document["features"]["untrusted_as_tool_output"].as_bool(),
            Some(false)
        );

        let full_provider = codex_provider_for_catalog_profile(
            "custom",
            &ark_settings,
            Some(json!({ "codexResponsesToolProfile": "full" })),
        );
        let full_managed = build_managed_codex_config(
            &full_provider.settings_config,
            None,
            codex_feature_overrides_for_tool_profile(codex_catalog_tool_profile_for_provider(
                &full_provider,
                &[],
            )),
        )
        .unwrap();
        let full_document: DocumentMut = full_managed.parse().unwrap();
        assert!(full_document
            .get("features")
            .and_then(|features| features.get("untrusted_as_tool_output"))
            .is_none());
    }

    #[test]
    fn managed_config_safe_profile_overrides_common_goal_context_feature() {
        let ark_settings = settings_config_with_toml(ARK_RESPONSES_CONFIG);
        let safe_provider = codex_provider_for_catalog_profile(
            "custom",
            &ark_settings,
            Some(json!({ "codexResponsesToolProfile": "safe" })),
        );
        let managed = build_managed_codex_config(
            &safe_provider.settings_config,
            Some("[features]\nuntrusted_as_tool_output = true\n"),
            codex_feature_overrides_for_tool_profile(codex_catalog_tool_profile_for_provider(
                &safe_provider,
                &[],
            )),
        )
        .unwrap();
        let document: DocumentMut = managed.parse().unwrap();
        assert_eq!(
            document["features"]["untrusted_as_tool_output"].as_bool(),
            Some(false)
        );
    }

    #[test]
    fn written_config_keeps_safe_profile_feature_and_runtime_plugins() {
        let ark_settings = settings_config_with_toml(ARK_RESPONSES_CONFIG);
        let safe_provider = codex_provider_for_catalog_profile(
            "custom",
            &ark_settings,
            Some(json!({ "codexResponsesToolProfile": "safe" })),
        );
        let managed = build_managed_codex_config(
            &safe_provider.settings_config,
            None,
            codex_feature_overrides_for_tool_profile(codex_catalog_tool_profile_for_provider(
                &safe_provider,
                &[],
            )),
        )
        .unwrap();

        let written = build_written_codex_config_toml(
            "model_provider = \"old\"\n\n[features]\nplugins = true\n",
            None,
            &managed,
            false,
        )
        .unwrap();
        let document: DocumentMut = written.parse().unwrap();
        assert_eq!(
            document["features"]["untrusted_as_tool_output"].as_bool(),
            Some(false)
        );
        assert_eq!(document["features"]["plugins"].as_bool(), Some(true));

        // Switching away removes the managed key but leaves the runtime-owned
        // feature switch alone.
        let switched = build_written_codex_config_toml(
            "[features]\nplugins = true\nuntrusted_as_tool_output = false\n",
            Some(&managed),
            "model_provider = \"next\"\n",
            false,
        )
        .unwrap();
        let switched_document: DocumentMut = switched.parse().unwrap();
        assert!(switched_document
            .get("features")
            .and_then(|features| features.get("untrusted_as_tool_output"))
            .is_none());
        assert_eq!(switched_document["features"]["plugins"].as_bool(), Some(true));
    }

    #[test]
    fn catalog_tool_profile_keeps_full_for_gateway_and_official_providers() {
        let gateway_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "OpenAI"
base_url = "https://relay.example/v1"
wire_api = "chat"
"#;
        let gateway_provider = codex_provider_for_catalog_profile(
            "custom",
            &settings_config_with_toml(gateway_config),
            Some(json!({ "codexResponsesToolProfile": "safe" })),
        );
        assert_eq!(
            codex_catalog_tool_profile_for_provider(&gateway_provider, &[]),
            CodexCatalogToolProfile::Full
        );

        let official_provider = codex_provider_for_catalog_profile(
            "official",
            &settings_config_with_toml(ARK_RESPONSES_CONFIG),
            Some(json!({ "codexResponsesToolProfile": "safe" })),
        );
        assert_eq!(
            codex_catalog_tool_profile_for_provider(&official_provider, &[]),
            CodexCatalogToolProfile::Full
        );
    }

    #[test]
    fn catalog_tool_profile_defaults_to_full_without_declaration() {
        let provider = codex_provider_for_catalog_profile(
            "custom",
            &settings_config_with_toml(ARK_RESPONSES_CONFIG),
            None,
        );
        assert_eq!(
            codex_catalog_tool_profile_for_provider(&provider, &[]),
            CodexCatalogToolProfile::Full
        );
    }

    #[test]
    fn catalog_tool_profile_reads_preset_endpoint_default() {
        let catalog = json!({
            "profiles": [{
                "id": "doubao",
                "tools": {
                    "codex": {
                        "endpoints": [
                            { "id": "openai_responses", "codexResponsesToolProfile": "safe" },
                            { "id": "anthropic" }
                        ]
                    }
                }
            }]
        });
        let safe_meta = json!({
            "gatewayProfile": {
                "tool": "codex",
                "profileId": "doubao",
                "endpointId": "openai_responses"
            }
        });
        assert_eq!(
            codex_tool_profile_from_preset_value(Some(&safe_meta), &catalog),
            Some(CodexCatalogToolProfile::NativeSafe)
        );

        let undeclared_meta = json!({
            "gatewayProfile": {
                "tool": "codex",
                "profileId": "doubao",
                "endpointId": "anthropic"
            }
        });
        assert_eq!(
            codex_tool_profile_from_preset_value(Some(&undeclared_meta), &catalog),
            None
        );
    }

    #[test]
    fn codex_model_catalog_applies_per_model_reasoning_override() {
        let settings = json!({
            "modelCatalog": {
                "models": [
                    {
                        "model": "mapped-a",
                        "displayName": "Mapped A",
                        "reasoningLevels": ["max", "ultra", "bogus"],
                        "defaultReasoningLevel": "max"
                    },
                    {
                        // No reasoning override → keeps the neutral template's
                        // 6-level default (low..ultra).
                        "model": "mapped-b"
                    },
                    {
                        // Reasoning levels declared but default points at a
                        // dropped/unknown value → falls back to highest declared.
                        "model": "mapped-c",
                        "displayName": "Mapped C",
                        "reasoningLevels": ["low", "high"],
                        "defaultReasoningLevel": "max"
                    },
                    {
                        // `persistent` is a mode, not a depth tier → the
                        // implicit default must land on the highest real level
                        // instead of sorting last.
                        "model": "mapped-d",
                        "displayName": "Mapped D",
                        "reasoningLevels": ["high", "persistent"]
                    },
                    {
                        // Only `persistent` declared, no explicit default →
                        // the implicit fallback still picks it because there
                        // is no other choice.
                        "model": "mapped-e",
                        "displayName": "Mapped E",
                        "reasoningLevels": ["persistent"]
                    }
                ]
            }
        });

        let temp_dir = tempfile::tempdir().expect("tempdir");
        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model_provider = \"custom\"",
        )
        .expect("catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        // Row 0: user override wins; unknown "bogus" dropped; canonical order;
        // explicit default "max" preserved.
        let entry_a = &catalog["models"][0];
        let efforts_a: Vec<&str> = entry_a["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|level| level.get("effort").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(efforts_a, vec!["max", "ultra"]);
        assert_eq!(
            entry_a
                .get("default_reasoning_level")
                .and_then(|v| v.as_str()),
            Some("max")
        );

        // Row 1: no override → neutral 6-level default survives untouched.
        let entry_b = &catalog["models"][1];
        let efforts_b: Vec<&str> = entry_b["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|level| level.get("effort").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(
            efforts_b,
            vec!["low", "medium", "high", "xhigh", "max", "ultra"]
        );
        assert_eq!(
            entry_b
                .get("default_reasoning_level")
                .and_then(|v| v.as_str()),
            Some("medium")
        );

        // Row 2: default "max" not in declared set → falls back to highest
        // declared ("high").
        let entry_c = &catalog["models"][2];
        let efforts_c: Vec<&str> = entry_c["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|level| level.get("effort").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(efforts_c, vec!["low", "high"]);
        assert_eq!(
            entry_c
                .get("default_reasoning_level")
                .and_then(|v| v.as_str()),
            Some("high")
        );

        // Row 3: `persistent` is declared but never wins the implicit default;
        // the highest real level ("high") does.
        let entry_d = &catalog["models"][3];
        let efforts_d: Vec<&str> = entry_d["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|level| level.get("effort").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(efforts_d, vec!["high", "persistent"]);
        assert_eq!(
            entry_d
                .get("default_reasoning_level")
                .and_then(|v| v.as_str()),
            Some("high")
        );

        // Row 4: the sole declared level is `persistent`, so it is also the
        // only possible default.
        let entry_e = &catalog["models"][4];
        let efforts_e: Vec<&str> = entry_e["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|level| level.get("effort").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(efforts_e, vec!["persistent"]);
        assert_eq!(
            entry_e
                .get("default_reasoning_level")
                .and_then(|v| v.as_str()),
            Some("persistent")
        );
    }

    #[test]
    fn gpt_6_3_astra_full_catalog_adds_official_persistent_mode() {
        let entry = codex_model_catalog_entry(
            &catalog_spec("gpt-6.3-astra"),
            0,
            None,
            CodexCatalogToolProfile::Full,
        );

        assert_eq!(
            supported_reasoning_efforts(&entry),
            vec!["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]
        );
        let persistent = entry["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(persistent["effort"], json!("persistent"));
        assert_eq!(
            persistent["description"],
            json!("Keep working on long-running tasks")
        );
        assert_eq!(entry["default_reasoning_level"], json!("medium"));
        assert_eq!(entry["experimental_supported_tools"], json!(["clock"]));

        let messages = &entry["model_messages"];
        assert!(messages["instructions_template"].is_string());
        let budget = &messages["persistent_turn_budget"];
        assert!(
            budget["instructions"]
                .as_str()
                .is_some_and(|instructions| instructions.contains("Be extremely persistent"))
        );
        assert_eq!(
            budget["deadline_template"],
            json!("The task deadline is {{ deadline }}.")
        );
        assert_eq!(budget["budget_seconds"], json!(86400));
        assert_eq!(budget["refresh_interval_seconds"], json!(43200));
    }

    #[test]
    fn official_persistent_model_matching_normalizes_model_ids() {
        assert!(codex_model_officially_offers_persistent("gpt-6.3-astra"));
        assert!(codex_model_officially_offers_persistent(" GPT-6.3-Astra "));
        assert!(codex_model_officially_offers_persistent(
            "openrouter/openai/gpt-6.3-astra-2026-12-11"
        ));
        assert!(codex_model_officially_offers_persistent("gpt-6.3-astra[1M]"));
        assert!(codex_model_officially_offers_persistent("gpt-6.3-astra[1m]"));
        assert!(!codex_model_officially_offers_persistent("gpt-6.3-astra2"));
        assert!(!codex_model_officially_offers_persistent("gpt-6-astra"));
        assert!(!codex_model_officially_offers_persistent(
            "deepseek-v4-flash"
        ));
    }

    #[test]
    fn gpt_6_3_astra_full_reasoning_override_restores_official_persistent_mode() {
        let mut spec = catalog_spec("gpt-6.3-astra");
        spec.reasoning_levels = Some(vec![
            "low".to_string(),
            "high".to_string(),
            "max".to_string(),
        ]);

        // No explicit default: the implicit fallback picks the highest real
        // level, never the restored persistent mode.
        let entry = codex_model_catalog_entry(&spec, 0, None, CodexCatalogToolProfile::Full);
        assert_eq!(
            supported_reasoning_efforts(&entry),
            vec!["low", "high", "max", "persistent"]
        );
        assert_eq!(entry["default_reasoning_level"], json!("max"));
        let persistent = entry["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(
            persistent["description"],
            json!("Keep working on long-running tasks")
        );
        assert_eq!(entry["experimental_supported_tools"], json!(["clock"]));
        assert!(entry["model_messages"]["persistent_turn_budget"].is_object());

        // Explicit default wins and the restored persistent entry leaves it
        // untouched.
        let mut explicit_default = spec.clone();
        explicit_default.default_reasoning_level = Some("high".to_string());
        let entry = codex_model_catalog_entry(
            &explicit_default,
            1,
            None,
            CodexCatalogToolProfile::Full,
        );
        assert_eq!(
            supported_reasoning_efforts(&entry),
            vec!["low", "high", "max", "persistent"]
        );
        assert_eq!(entry["default_reasoning_level"], json!("high"));

        // A declaration that already lists persistent does not duplicate it.
        let mut declared_persistent = spec.clone();
        declared_persistent.reasoning_levels = Some(vec![
            "low".to_string(),
            "high".to_string(),
            "persistent".to_string(),
        ]);
        let entry = codex_model_catalog_entry(
            &declared_persistent,
            2,
            None,
            CodexCatalogToolProfile::Full,
        );
        assert_eq!(
            supported_reasoning_efforts(&entry),
            vec!["low", "high", "persistent"]
        );
        assert_eq!(entry["default_reasoning_level"], json!("high"));
    }

    #[test]
    fn non_persistent_model_full_catalog_stays_clean() {
        let neutral = codex_model_catalog_entry(
            &catalog_spec("gpt-5.5"),
            0,
            None,
            CodexCatalogToolProfile::Full,
        );
        assert!(!supported_reasoning_efforts(&neutral).contains(&"persistent"));
        assert_eq!(neutral["experimental_supported_tools"], json!([]));
        assert!(neutral["model_messages"]
            .get("persistent_turn_budget")
            .is_none());

        let mut spec = catalog_spec("gpt-5.5");
        spec.reasoning_levels = Some(vec!["low".to_string(), "high".to_string()]);
        let entry = codex_model_catalog_entry(&spec, 1, None, CodexCatalogToolProfile::Full);
        assert_eq!(supported_reasoning_efforts(&entry), vec!["low", "high"]);
        assert_eq!(entry["experimental_supported_tools"], json!([]));
        assert!(entry["model_messages"]
            .get("persistent_turn_budget")
            .is_none());
    }

    #[test]
    fn explicit_persistent_level_on_any_full_model_adds_catalog_fields() {
        let mut spec = catalog_spec("gpt-5.5");
        spec.reasoning_levels = Some(vec![
            "low".to_string(),
            "high".to_string(),
            "persistent".to_string(),
        ]);
        let entry = codex_model_catalog_entry(&spec, 0, None, CodexCatalogToolProfile::Full);
        assert_eq!(
            supported_reasoning_efforts(&entry),
            vec!["low", "high", "persistent"]
        );
        assert_eq!(entry["default_reasoning_level"], json!("high"));
        assert_eq!(entry["experimental_supported_tools"], json!(["clock"]));
        assert!(entry["model_messages"]["persistent_turn_budget"].is_object());
    }

    #[test]
    fn gpt_6_3_astra_native_safe_catalog_omits_persistent_mode() {
        let entry = codex_model_catalog_entry(
            &catalog_spec("gpt-6.3-astra"),
            0,
            None,
            CodexCatalogToolProfile::NativeSafe,
        );
        assert_eq!(
            supported_reasoning_efforts(&entry),
            vec!["low", "medium", "high", "xhigh", "max", "ultra"]
        );
        assert_eq!(entry["experimental_supported_tools"], json!([]));
        assert!(entry["model_messages"]
            .get("persistent_turn_budget")
            .is_none());

        // Even an explicit persistent declaration on NativeSafe only keeps the
        // user's levels; it never adds the official clock/budget fields.
        let mut explicit = catalog_spec("gpt-6.3-astra");
        explicit.reasoning_levels = Some(vec!["low".to_string(), "persistent".to_string()]);
        let entry =
            codex_model_catalog_entry(&explicit, 1, None, CodexCatalogToolProfile::NativeSafe);
        assert_eq!(
            supported_reasoning_efforts(&entry),
            vec!["low", "persistent"]
        );
        assert_eq!(entry["experimental_supported_tools"], json!([]));
        assert!(entry["model_messages"]
            .get("persistent_turn_budget")
            .is_none());
    }

    #[test]
    fn persistent_catalog_fields_preserve_existing_tools_and_turn_budget() {
        let mut entry = json!({
            "supported_reasoning_levels": [
                { "effort": "high", "description": "Greater reasoning depth for complex problems" },
                { "effort": "persistent", "description": "Keep working on long-running tasks" }
            ],
            "experimental_supported_tools": ["web_search", "clock"],
            "model_messages": {
                "instructions_template": "existing template",
                "persistent_turn_budget": { "budget_seconds": 1 }
            }
        });
        let entry_obj = entry.as_object_mut().expect("entry object");
        assert!(!codex_apply_persistent_catalog_fields(entry_obj));
        assert_eq!(
            entry["experimental_supported_tools"],
            json!(["web_search", "clock"])
        );
        assert_eq!(
            entry["model_messages"]["persistent_turn_budget"]["budget_seconds"],
            json!(1)
        );
        assert_eq!(
            entry["model_messages"]["instructions_template"],
            json!("existing template")
        );

        // Missing tools/model_messages fields are created on an entry that
        // lists persistent; an entry without persistent is a no-op.
        let mut missing = json!({
            "supported_reasoning_levels": [
                { "effort": "persistent", "description": "Keep working on long-running tasks" }
            ]
        });
        let missing_obj = missing.as_object_mut().expect("entry object");
        assert!(codex_apply_persistent_catalog_fields(missing_obj));
        assert_eq!(missing["experimental_supported_tools"], json!(["clock"]));
        assert!(missing["model_messages"]["persistent_turn_budget"].is_object());

        let mut without_persistent = json!({
            "supported_reasoning_levels": [
                { "effort": "high", "description": "Greater reasoning depth for complex problems" }
            ],
            "experimental_supported_tools": [],
            "model_messages": {}
        });
        let without_obj = without_persistent
            .as_object_mut()
            .expect("entry object");
        assert!(!codex_apply_persistent_catalog_fields(without_obj));
        assert_eq!(
            without_persistent["experimental_supported_tools"],
            json!([])
        );
        assert!(without_persistent["model_messages"]
            .get("persistent_turn_budget")
            .is_none());
    }

    #[test]
    fn vendor_catalog_keeps_persistent_level_and_fields_across_reasoning_override() {
        let vendor_models = vec![json!({
            "slug": "vendor-flagship",
            "display_name": "Vendor Flagship",
            "default_reasoning_level": "medium",
            "supported_reasoning_levels": [
                { "effort": "low", "description": "Fast" },
                { "effort": "medium", "description": "Balanced" },
                { "effort": "high", "description": "Deep" },
                { "effort": "persistent", "description": "Keep working on long-running tasks" }
            ],
            "experimental_supported_tools": ["existing_tool"],
            "model_messages": {
                "instructions_template": "vendor template"
            }
        })];

        let mut overridden = catalog_spec("vendor-flagship");
        overridden.reasoning_levels = Some(vec!["low".to_string(), "high".to_string()]);
        let entry = codex_vendor_catalog_model_entry(&vendor_models, &overridden, 0);
        assert_eq!(
            supported_reasoning_efforts(&entry),
            vec!["low", "high", "persistent"]
        );
        let persistent = entry["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(
            persistent["description"],
            json!("Keep working on long-running tasks")
        );
        assert_eq!(entry["default_reasoning_level"], json!("high"));
        assert_eq!(
            entry["experimental_supported_tools"],
            json!(["existing_tool", "clock"])
        );
        assert!(entry["model_messages"]["persistent_turn_budget"].is_object());
        assert_eq!(
            entry["model_messages"]["instructions_template"],
            json!("vendor template")
        );

        // An unknown model cloning a persistent flagship inherits the
        // persistent level and its paired catalog fields.
        let cloned =
            codex_vendor_catalog_model_entry(&vendor_models, &catalog_spec("vendor-unknown"), 1);
        assert_eq!(cloned["slug"], json!("vendor-unknown"));
        assert_eq!(
            supported_reasoning_efforts(&cloned),
            vec!["low", "medium", "high", "persistent"]
        );
        assert_eq!(
            cloned["experimental_supported_tools"],
            json!(["existing_tool", "clock"])
        );
        assert!(cloned["model_messages"]["persistent_turn_budget"].is_object());

        // An unknown model cloning a persistent flagship also restores the
        // official persistent level when its row overrides the levels.
        let mut cloned_override = catalog_spec("vendor-unknown-overridden");
        cloned_override.reasoning_levels = Some(vec!["low".to_string(), "high".to_string()]);
        let cloned_override =
            codex_vendor_catalog_model_entry(&vendor_models, &cloned_override, 2);
        assert_eq!(
            supported_reasoning_efforts(&cloned_override),
            vec!["low", "high", "persistent"]
        );
        assert_eq!(cloned_override["default_reasoning_level"], json!("high"));
        assert_eq!(
            cloned_override["experimental_supported_tools"],
            json!(["existing_tool", "clock"])
        );
        assert!(cloned_override["model_messages"]["persistent_turn_budget"].is_object());
    }

    #[test]
    fn aggregate_catalog_gpt_6_3_astra_includes_persistent_catalog_fields() {
        let sites = vec![aggregate_site(
            "site-a",
            "Site A",
            json!([{ "model": "gpt-6.3-astra" }]),
        )];
        let model_only = AggregateNamingConfig {
            naming: AggregateNamingMode::ModelOnly,
            ..AggregateNamingConfig::default()
        };
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &model_only).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let model = &catalog["models"][0];
        assert_eq!(model["slug"], json!("gpt-6.3-astra"));
        assert_eq!(
            supported_reasoning_efforts(model),
            vec!["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]
        );
        assert_eq!(model["default_reasoning_level"], json!("medium"));
        assert_eq!(model["experimental_supported_tools"], json!(["clock"]));
        assert!(model["model_messages"]["persistent_turn_budget"].is_object());

        // With the default site-prefixed naming, the visible site row carries
        // the prefixed slug (`site-a.gpt-6.3-astra`) but is still matched by
        // its real upstream model and gets the official persistent fields.
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let site_row = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["slug"] == json!("site-a.gpt-6.3-astra"))
            .expect("site row entry");
        assert_eq!(
            supported_reasoning_efforts(site_row),
            vec!["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]
        );
        assert_eq!(site_row["default_reasoning_level"], json!("medium"));
        assert_eq!(site_row["experimental_supported_tools"], json!(["clock"]));
        assert!(site_row["model_messages"]["persistent_turn_budget"].is_object());

        // The bare-name alias row carries the same official fields.
        let bare_alias = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["slug"] == json!("gpt-6.3-astra"))
            .expect("bare alias entry");
        assert_eq!(
            supported_reasoning_efforts(bare_alias),
            vec!["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]
        );
        assert_eq!(bare_alias["default_reasoning_level"], json!("medium"));
        assert_eq!(bare_alias["experimental_supported_tools"], json!(["clock"]));
        assert!(bare_alias["model_messages"]["persistent_turn_budget"].is_object());
    }

    #[test]
    fn aggregate_catalog_site_row_restores_persistent_after_reasoning_override() {
        let sites = vec![aggregate_site(
            "site-a",
            "Site A",
            json!([{
                "model": "gpt-6.3-astra",
                "reasoningLevels": ["low", "high", "max"]
            }]),
        )];
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let site_row = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["slug"] == json!("site-a.gpt-6.3-astra"))
            .expect("site row entry");
        assert_eq!(
            supported_reasoning_efforts(site_row),
            vec!["low", "high", "max", "persistent"]
        );
        assert_eq!(site_row["default_reasoning_level"], json!("max"));
        let persistent = site_row["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(
            persistent["description"],
            json!("Keep working on long-running tasks")
        );
        assert_eq!(site_row["experimental_supported_tools"], json!(["clock"]));
        assert!(site_row["model_messages"]["persistent_turn_budget"].is_object());

        // A non-official aggregate model keeps its overridden levels only.
        let sites = vec![aggregate_site(
            "site-a",
            "Site A",
            json!([{
                "model": "gpt-5.5",
                "reasoningLevels": ["low", "high"]
            }]),
        )];
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let site_row = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["slug"] == json!("site-a.gpt-5.5"))
            .expect("site row entry");
        assert_eq!(supported_reasoning_efforts(site_row), vec!["low", "high"]);
        assert_eq!(site_row["experimental_supported_tools"], json!([]));
        assert!(site_row["model_messages"]
            .get("persistent_turn_budget")
            .is_none());
    }

    #[test]
    fn launch_catalog_gpt_6_3_astra_full_includes_persistent_catalog_fields() {
        let catalog = build_codex_launch_catalog(
            &json!({}),
            "model = \"gpt-6.3-astra\"\n",
            CodexCatalogToolProfile::Full,
        )
        .expect("launch catalog");
        let model = &catalog["models"][0];
        assert_eq!(model["slug"], json!("gpt-6.3-astra"));
        assert_eq!(
            supported_reasoning_efforts(model),
            vec!["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]
        );
        assert_eq!(model["experimental_supported_tools"], json!(["clock"]));
        assert!(model["model_messages"]["persistent_turn_budget"].is_object());
    }

    #[test]
    fn codex_model_catalog_applies_per_model_service_tiers() {
        let settings = json!({
            "modelCatalog": {
                "models": [
                    {
                        "model": "mapped-a",
                        "displayName": "Mapped A",
                        // Declaration order is ignored; unknown "bogus" dropped;
                        // canonical order (Fast before Ultrafast) is restored.
                        "serviceTiers": ["ultrafast", "priority", "bogus"]
                    },
                    {
                        // No service_tiers declared → neutral template writes
                        // an empty array (no speed tier advertised, matching
                        // cc-switch's safe default for third-party providers).
                        "model": "mapped-b"
                    }
                ]
            }
        });

        let temp_dir = tempfile::tempdir().expect("tempdir");
        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model_provider = \"custom\"",
        )
        .expect("catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        // Row 0: user override wins; each tier expands to a full
        // {id,name,description} object in canonical order.
        let entry_a = &catalog["models"][0];
        let tiers_a: Vec<&str> = entry_a["service_tiers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tier| tier.get("id").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(tiers_a, vec!["priority", "ultrafast"]);
        let first = &entry_a["service_tiers"].as_array().unwrap()[0];
        assert_eq!(first["name"].as_str(), Some("Fast"));
        assert_eq!(
            first["description"].as_str(),
            Some("1.5x speed, increased usage")
        );

        // Row 1: no override → empty array (safe default).
        let entry_b = &catalog["models"][1];
        assert!(entry_b["service_tiers"].is_array());
        assert!(entry_b["service_tiers"].as_array().unwrap().is_empty());
    }

    #[test]
    fn codex_model_catalog_shell_type_uses_unified_exec() {
        // Codex #39757 removed the standalone `shell_command` runtime; the
        // value is now only a legacy alias of `unified_exec`. The neutral
        // template must declare the canonical `unified_exec` value the
        // official models.json uses for all current models.
        let settings = json!({
            "modelCatalog": {
                "models": [
                    { "model": "mapped-a", "displayName": "Mapped A" },
                    { "model": "mapped-b" }
                ]
            }
        });

        let temp_dir = tempfile::tempdir().expect("tempdir");
        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model_provider = \"custom\"",
        )
        .expect("catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        for entry in catalog["models"].as_array().unwrap() {
            assert_eq!(
                entry.get("shell_type").and_then(|v| v.as_str()),
                Some("unified_exec")
            );
        }
    }

    #[test]
    fn fill_template_fields_backfills_unified_exec_and_preserves_declared_shell_type() {
        // Missing shell_type is backfilled with the canonical `unified_exec`;
        // an already-declared value (e.g. a vendor file still using the
        // legacy alias) must survive untouched.
        let mut missing = json!({ "slug": "vendor-model" });
        fill_template_fields_from_static(&mut missing);
        assert_eq!(
            missing.get("shell_type").and_then(|v| v.as_str()),
            Some("unified_exec")
        );

        let mut declared = json!({ "slug": "vendor-model", "shell_type": "shell_command" });
        fill_template_fields_from_static(&mut declared);
        assert_eq!(
            declared.get("shell_type").and_then(|v| v.as_str()),
            Some("shell_command")
        );
    }

    #[test]
    fn catalog_display_name_falls_back_to_preset_models_then_raw_id() {
        let spec = |model: &str, display_name: Option<&str>| CodexCatalogModelSpec {
            model: model.to_string(),
            display_name: display_name.map(str::to_string),
            context_window: None,
            auto_review_model_override: None,
            reasoning_levels: None,
            default_reasoning_level: None,
            service_tiers: None,
            input_modalities: None,
        };

        // An explicit user value always wins over the preset name.
        assert_eq!(
            codex_catalog_display_name(&spec("gpt-6-astra", Some("6 Astra"))),
            "6 Astra"
        );
        // A bare id picks up the preset-models name ...
        assert_eq!(
            codex_catalog_display_name(&spec("gpt-6-astra", None)),
            "GPT-6 Astra"
        );
        // ... and an id the bundled presets do not know keeps the raw id.
        assert_eq!(
            codex_catalog_display_name(&spec("my-relay-model", None)),
            "my-relay-model"
        );
    }

    #[test]
    fn single_provider_catalog_uses_preset_display_name_for_a_bare_model_id() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": { "models": [{ "model": "gpt-6-astra" }] }
        });

        prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model = \"gpt-6-astra\"\n",
        )
        .expect("catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        assert_eq!(
            catalog["models"][0]["display_name"].as_str(),
            Some("GPT-6 Astra")
        );
        assert_eq!(
            catalog["models"][0]["description"].as_str(),
            Some("GPT-6 Astra")
        );
        assert_eq!(catalog["models"][0]["slug"].as_str(), Some("gpt-6-astra"));
    }

    #[test]
    fn codex_model_catalog_seeds_default_model_when_only_auto_review_override_is_set() {
        let settings = json!({
            "autoReviewModelOverride": "gpt-5.5"
        });

        let specs = codex_catalog_model_specs(&settings, "model = \"gpt-5.5\"");

        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].model, "gpt-5.5");
        assert_eq!(
            specs[0].auto_review_model_override.as_deref(),
            Some("gpt-5.5")
        );
    }

    #[test]
    fn codex_model_catalog_appends_default_model_when_missing_from_mapping() {
        let settings = json!({
            "autoReviewModelOverride": "mapped-a",
            "modelCatalog": {
                "models": [
                    {
                        "model": "mapped-a",
                        "displayName": "Mapped A"
                    },
                    {
                        "model": "mapped-b"
                    }
                ]
            }
        });

        let specs = codex_catalog_model_specs(
            &settings,
            "model = \"default-main\"\nmodel_context_window = 200000",
        );

        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].model, "mapped-a");
        assert_eq!(
            specs[0].auto_review_model_override.as_deref(),
            Some("mapped-a")
        );
        assert_eq!(specs[1].model, "mapped-b");
        assert_eq!(
            specs[1].auto_review_model_override.as_deref(),
            Some("mapped-a")
        );
        assert_eq!(specs[2].model, "default-main");
        assert_eq!(specs[2].display_name, None);
        assert_eq!(specs[2].context_window, None);
        assert_eq!(
            specs[2].auto_review_model_override.as_deref(),
            Some("mapped-a")
        );
    }

    #[test]
    fn codex_model_catalog_does_not_duplicate_default_model_already_in_mapping() {
        let settings = json!({
            "autoReviewModelOverride": "mapped-b",
            "modelCatalog": {
                "models": [
                    {
                        "model": "default-main",
                        "displayName": "Default Main",
                        "contextWindow": 64000
                    },
                    {
                        "model": "mapped-b"
                    }
                ]
            }
        });

        let specs = codex_catalog_model_specs(&settings, "model = \"default-main\"");

        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].model, "default-main");
        assert_eq!(specs[0].display_name.as_deref(), Some("Default Main"));
        assert_eq!(specs[0].context_window, Some(64_000));
        assert_eq!(
            specs[0].auto_review_model_override.as_deref(),
            Some("mapped-b")
        );
        assert_eq!(specs[1].model, "mapped-b");
    }

    #[test]
    fn codex_model_catalog_drops_stale_auto_review_override_for_non_empty_catalog() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "autoReviewModelOverride": "deleted-review-model",
            "modelCatalog": {
                "models": [
                    {
                        "model": "mapped-a",
                        "displayName": "Mapped A"
                    }
                ]
            }
        });
        let config_toml = "model = \"default-main\"\nmodel_provider = \"custom\"";

        let specs = codex_catalog_model_specs(&settings, config_toml);

        // A stale override must neither leak into existing rows nor seed an
        // extra entry for the default model.
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].model, "mapped-a");
        assert_eq!(specs[0].auto_review_model_override, None);

        let rendered =
            prepare_codex_config_with_model_catalog(temp_dir.path(), Some(&settings), config_toml)
                .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();
        assert_eq!(
            doc["model_catalog_json"].as_str(),
            Some(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME)
        );
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: Value = serde_json::from_str(&catalog_text).unwrap();
        let models = catalog["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["slug"].as_str(), Some("mapped-a"));
        assert!(models[0].get("auto_review_model_override").is_none());
    }

    #[test]
    fn codex_model_catalog_keeps_auto_review_override_matching_default_model() {
        let settings = json!({
            "autoReviewModelOverride": "default-main",
            "modelCatalog": {
                "models": [
                    {
                        "model": "mapped-a",
                        "displayName": "Mapped A"
                    }
                ]
            }
        });

        let specs = codex_catalog_model_specs(&settings, "model = \"default-main\"");

        // The default model is not listed in the catalog but still resolves the
        // override, so it is kept and seeded into the generated catalog.
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].model, "mapped-a");
        assert_eq!(
            specs[0].auto_review_model_override.as_deref(),
            Some("default-main")
        );
        assert_eq!(specs[1].model, "default-main");
        assert_eq!(
            specs[1].auto_review_model_override.as_deref(),
            Some("default-main")
        );
    }

    /// Build a `(site_id, label, settings_config)` triple for aggregate tests.
    fn aggregate_site(id: &str, label: &str, models: serde_json::Value) -> (String, String, Value) {
        (
            id.to_string(),
            label.to_string(),
            json!({ "modelCatalog": { "models": models } }),
        )
    }

    fn aggregate_naming(separator: &str) -> AggregateNamingConfig {
        AggregateNamingConfig {
            separator: separator.to_string(),
            ..AggregateNamingConfig::default()
        }
    }

    /// Entries Codex actually lists in its model picker. Hidden bare-name
    /// aliases are addressable but must never appear here.
    fn visible_entries(entries: &[AggregateCatalogEntry]) -> Vec<&AggregateCatalogEntry> {
        entries.iter().filter(|entry| !entry.hidden).collect()
    }

    #[test]
    fn aggregate_catalog_names_models_with_site_prefix() {
        let sites = vec![
            aggregate_site(
                "unsee",
                "sub.unsee.you",
                json!([{ "model": "deepseek-v4-flash", "displayName": "DS Flash" }]),
            ),
            aggregate_site(
                "nexfaro",
                "ai.nexfaro.com",
                json!([{ "model": "gpt-5.6-sol", "contextWindow": 400000 }]),
            ),
        ];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        let slugs: Vec<&str> = visible_entries(&entries)
            .iter()
            .map(|e| e.slug.as_str())
            .collect();
        assert_eq!(
            slugs,
            vec!["unsee.deepseek-v4-flash", "nexfaro.gpt-5.6-sol"]
        );
        assert_eq!(entries[0].display_name, "sub.unsee.you · DS Flash");
        assert_eq!(entries[1].context_window, Some(400000));
    }

    #[test]
    fn aggregate_catalog_keeps_same_model_on_different_sites() {
        let sites = vec![
            aggregate_site("site1", "Site 1", json!([{ "model": "gpt-5.6-sol" }])),
            aggregate_site("site2", "Site 2", json!([{ "model": "gpt-5.6-sol" }])),
        ];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        // Both sites keep their own entry so the user can pick either one.
        assert_eq!(visible_entries(&entries).len(), 2);
        assert_eq!(entries[0].slug, "site1.gpt-5.6-sol");
        assert_eq!(entries[1].slug, "site2.gpt-5.6-sol");
    }

    #[test]
    fn aggregate_catalog_supports_custom_separator() {
        let sites = vec![aggregate_site(
            "site1",
            "Site 1",
            json!([{ "model": "m1" }]),
        )];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming("/")).unwrap();

        assert_eq!(entries[0].slug, "site1/m1");
    }

    #[test]
    fn aggregate_catalog_skips_sites_without_models() {
        let sites = vec![
            aggregate_site("empty", "Empty", json!([])),
            ("nodecl".to_string(), "No Catalog".to_string(), json!({})),
            aggregate_site("ok", "OK", json!([{ "model": "m1" }])),
        ];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        assert_eq!(visible_entries(&entries).len(), 1);
        assert_eq!(entries[0].slug, "ok.m1");
    }

    #[test]
    fn aggregate_catalog_dedupes_repeated_slug() {
        let sites = vec![aggregate_site(
            "site1",
            "Site 1",
            json!([{ "model": "m1" }, { "model": "m1" }]),
        )];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        assert_eq!(visible_entries(&entries).len(), 1);
    }

    #[test]
    fn aggregate_catalog_includes_each_sites_own_default_model() {
        let sites = vec![
            (
                "site-a".to_string(),
                "Relay One".to_string(),
                json!({
                    "config": "model = \"gpt-6-astra\"\nmodel_provider = \"custom\"\n",
                    "modelCatalog": {
                        "models": [
                            { "model": "deepseek-v4.1-flash", "displayName": "DeepSeek V4.1 Flash" }
                        ]
                    },
                    "autoReviewModelOverride": "deepseek-v4.1-flash"
                }),
            ),
            (
                "site-b".to_string(),
                "Relay Two".to_string(),
                json!({
                    "config": "model = \"gpt-5.6-sol\"\n",
                    "modelCatalog": {
                        "models": [{ "model": "kimi-k3", "displayName": "Kimi K3" }]
                    }
                }),
            ),
        ];

        let (entries, slug_table) =
            codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        let visible = visible_entries(&entries);
        let slugs: Vec<&str> = visible.iter().map(|entry| entry.slug.as_str()).collect();
        assert_eq!(
            slugs,
            vec![
                "site-a.deepseek-v4.1-flash",
                "site-a.gpt-6-astra",
                "site-b.kimi-k3",
                "site-b.gpt-5.6-sol",
            ]
        );
        // The site's own model keeps its raw id as display name, like the
        // single-provider catalog does for the seeded default model.
        assert_eq!(visible[1].display_name, "Relay One · GPT-6 Astra");
        // Site b declares no auto-review override; its own model is still listed.
        assert_eq!(visible[3].display_name, "Relay Two · GPT-5.6 Sol");
        // Every listed model also keeps its bare upstream name addressable: Codex
        // sends bare names for `spawn_agent`, `[agents]` defaults, auto-review and
        // memory extraction, so those entries are published as hidden aliases
        // after the whole visible table.
        let hidden: Vec<&str> = entries
            .iter()
            .filter(|entry| entry.hidden)
            .map(|entry| entry.slug.as_str())
            .collect();
        assert_eq!(
            hidden,
            vec![
                "deepseek-v4.1-flash",
                "gpt-6-astra",
                "kimi-k3",
                "gpt-5.6-sol"
            ]
        );
        // Catalog and slug table come from the same allocation pass.
        assert_eq!(slug_table.len(), visible.len());
        assert_eq!(slug_table[1].site_id, "site-a");
        assert_eq!(slug_table[1].upstream_model, "gpt-6-astra");
    }

    #[test]
    fn aggregate_catalog_models_match_the_single_provider_catalog() {
        // Parity invariant: picking a provider on its own and picking it as an
        // aggregate site must offer the same upstream models. `gpt-6-astra` is
        // the provider's own default (`config.model`), which single-provider mode
        // seeds into its catalog and aggregate mode now mirrors.
        let config_toml = "model = \"gpt-6-astra\"\nmodel_provider = \"custom\"\n";
        let settings = json!({
            "config": config_toml,
            "modelCatalog": {
                "models": [
                    { "model": "deepseek-v4.1-flash", "displayName": "DeepSeek V4.1 Flash" }
                ]
            },
            "autoReviewModelOverride": "deepseek-v4.1-flash"
        });
        let sites = vec![(
            "site-a".to_string(),
            "Relay One".to_string(),
            settings.clone(),
        )];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let aggregate_models: Vec<&str> = visible_entries(&entries)
            .iter()
            .map(|entry| entry.slug.trim_start_matches("site-a."))
            .collect();
        let single_specs = codex_catalog_model_specs(&settings, config_toml);
        let single_models: Vec<&str> = single_specs
            .iter()
            .map(|spec| spec.model.as_str())
            .collect();

        assert_eq!(aggregate_models, single_models);
        assert!(single_models.contains(&"gpt-6-astra"));
    }

    #[test]
    fn aggregate_catalog_does_not_duplicate_default_model_without_display_name() {
        // Same as above but the mapping row carries no display name: the row's
        // entry (raw model id as display name) must still be the only one.
        let sites = vec![(
            "site-a".to_string(),
            "Site A".to_string(),
            json!({
                "config": "model = \"gpt-6-astra\"\n",
                "modelCatalog": { "models": [{ "model": "gpt-6-astra" }] }
            }),
        )];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        // The mapping row is the only *visible* entry: the default model is
        // already declared there, so nothing is appended.
        let visible = visible_entries(&entries);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].slug, "site-a.gpt-6-astra");
        assert_eq!(visible[0].display_name, "Site A · GPT-6 Astra");
    }

    #[test]
    fn aggregate_catalog_lists_default_model_without_any_mapping() {
        let sites = vec![(
            "site-a".to_string(),
            "Site A".to_string(),
            json!({ "config": "model = \"gpt-6-astra\"\n" }),
        )];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        let visible = visible_entries(&entries);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].slug, "site-a.gpt-6-astra");
    }

    #[test]
    fn aggregate_catalog_keeps_mapping_row_metadata_for_the_default_model() {
        // When the mapping already declares the default model, the mapping row
        // (display name and context window) wins and no duplicate is appended.
        let sites = vec![(
            "site-a".to_string(),
            "Site A".to_string(),
            json!({
                "config": "model = \"gpt-6-astra\"\n",
                "modelCatalog": {
                    "models": [
                        { "model": "gpt-6-astra", "displayName": "6 Astra", "contextWindow": 300000 }
                    ]
                }
            }),
        )];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        let visible = visible_entries(&entries);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].display_name, "Site A · 6 Astra");
        assert_eq!(visible[0].context_window, Some(300_000));
    }

    #[test]
    fn aggregate_catalog_entry_reuses_neutral_template_fields() {
        let sites = vec![aggregate_site(
            "site1",
            "Site 1",
            json!([{
                "model": "m1",
                "reasoningLevels": ["high", "max"],
                "defaultReasoningLevel": "high"
            }]),
        )];
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();

        let catalog = aggregate_catalog_from_entries(&entries);
        let model = &catalog["models"][0];

        assert_eq!(model["slug"], "site1.m1");
        assert_eq!(model["context_window"], CODEX_DEFAULT_CONTEXT_WINDOW);
        // Unknown id: the neutral fallback must not become a max cap, otherwise
        // Codex's `model_context_window` override could never exceed 272k.
        assert!(model.get("max_context_window").is_none());
        let levels: Vec<&str> = model["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|level| level["effort"].as_str())
            .collect();
        assert_eq!(levels, vec!["high", "max"]);
        assert_eq!(model["default_reasoning_level"], "high");
        // Same neutral template fields the single-provider catalog emits.
        assert_eq!(model["visibility"], "list");
        assert_eq!(model["shell_type"], "unified_exec");
    }

    #[test]
    fn write_aggregate_catalog_skips_empty_selection() {
        let temp_dir = tempfile::tempdir().expect("tempdir");

        let written = write_codex_aggregate_catalog(
            &temp_dir.path(),
            &[],
            &aggregate_naming("."),
            true,
        )
        .unwrap();

        assert!(!written);
        assert!(!temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME)
            .exists());
    }

    #[test]
    fn write_aggregate_catalog_writes_file_and_returns_true() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let sites = vec![aggregate_site(
            "site1",
            "Site 1",
            json!([{ "model": "m1" }]),
        )];

        let written = write_codex_aggregate_catalog(
            &temp_dir.path(),
            &sites,
            &aggregate_naming("."),
            true,
        )
        .unwrap();

        assert!(written);
        let catalog_path = temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        let catalog: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(catalog_path).unwrap()).unwrap();
        assert_eq!(catalog["models"][0]["slug"], "site1.m1");
    }

    #[test]
    fn aggregate_catalog_applies_alias_and_naming_template() {
        let sites = vec![aggregate_site(
            "76a6ef74",
            "Unsee Relay",
            json!([{ "model": "deepseek-v4-flash" }]),
        )];
        let mut aliases = std::collections::BTreeMap::new();
        aliases.insert("76a6ef74".to_string(), "unsee".to_string());
        let naming = AggregateNamingConfig {
            separator: "@".to_string(),
            aliases,
            naming: AggregateNamingMode::ModelAtSite,
            ..AggregateNamingConfig::default()
        };

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();

        assert_eq!(entries[0].slug, "deepseek-v4-flash@unsee");
        assert_eq!(entries[0].display_name, "Unsee Relay · DeepSeek V4 Flash");
    }

    #[test]
    fn aggregate_catalog_publishes_hidden_bare_name_aliases() {
        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "gpt-5.6-terra" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "gpt-5.6-luna" }])),
        ];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();

        // Visible table first, in site/model order.
        let visible: Vec<&str> = models
            .iter()
            .filter(|model| model["visibility"] == "list")
            .filter_map(|model| model["slug"].as_str())
            .collect();
        assert_eq!(
            visible,
            vec![
                "site1.gpt-5.6-luna",
                "site1.gpt-5.6-terra",
                "site2.gpt-5.6-luna"
            ]
        );

        // Hidden bare-name aliases follow the visible table, deduplicated, and
        // are addressable by exact name (Codex resolves spawn_agent by slug).
        let hidden: Vec<&str> = models
            .iter()
            .filter(|model| model["visibility"] == "hide")
            .filter_map(|model| model["slug"].as_str())
            .collect();
        assert_eq!(hidden, vec!["gpt-5.6-luna", "gpt-5.6-terra"]);

        for alias in &hidden {
            let entry = models
                .iter()
                .find(|model| model["slug"].as_str() == Some(alias))
                .expect("hidden alias entry");
            // `supported_in_api` must stay true: Codex filters entries with
            // `supported_in_api = false` out of API-key mode entirely.
            assert_eq!(entry["supported_in_api"], true);
            // Hidden entries must never occupy a visible picker/hint slot.
            assert!(entry["priority"].as_u64().unwrap() >= 9000);
        }
    }

    #[test]
    fn aggregate_catalog_hides_ambiguous_bare_names_when_cross_site_failover_is_disabled() {
        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-terra" }, { "model": "gpt-5.6-luna" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "gpt-5.6-terra" }])),
        ];

        let (entries, table) =
            codex_aggregate_catalog_entries_with_failover(&sites, &aggregate_naming("."), false)
                .unwrap();
        let slugs: Vec<&str> = entries.iter().map(|entry| entry.slug.as_str()).collect();

        // Both exact site routes stay published and persisted; only the
        // unqualified name that would be ambiguous is omitted.
        assert!(slugs.contains(&"site1.gpt-5.6-terra"));
        assert!(slugs.contains(&"site2.gpt-5.6-terra"));
        assert!(slugs.contains(&"gpt-5.6-luna"));
        assert!(!slugs.contains(&"gpt-5.6-terra"));
        assert_eq!(table.len(), 3);
    }

    #[test]
    fn aggregate_catalog_rejects_ambiguous_subagent_bare_name_without_failover() {
        let sites = vec![
            aggregate_site("site1", "Site 1", json!([{ "model": "gpt-5.6-terra" }])),
            aggregate_site("site2", "Site 2", json!([{ "model": "gpt-5.6-terra" }])),
        ];

        let error = codex_aggregate_catalog_entries_with_failover(
            &sites,
            &aggregate_naming_with_exposed(&["gpt-5.6-terra"]),
            false,
        )
        .unwrap_err();

        assert!(error.contains("gpt-5.6-terra"));
        assert!(error.contains("multiple selected sites"));
        assert!(error.contains("site-qualified model"));
    }

    #[test]
    fn aggregate_catalog_keeps_unique_subagent_bare_name_without_failover() {
        let sites = vec![aggregate_site(
            "思辰888-pro",
            "思辰888-pro",
            json!([{ "model": "gpt-5.6-terra" }]),
        )];

        let (entries, _) = codex_aggregate_catalog_entries_with_failover(
            &sites,
            &aggregate_naming_with_exposed(&["gpt-5.6-terra"]),
            false,
        )
        .unwrap();
        let promoted = entries
            .iter()
            .find(|entry| entry.slug == "gpt-5.6-terra")
            .expect("unique bare model remains exposed to subagents");

        assert!(!promoted.hidden);
        assert!(entries
            .iter()
            .any(|entry| entry.slug == "思辰888-pro.gpt-5.6-terra"));
    }

    #[test]
    fn aggregate_model_only_slug_remains_addressable_when_bare_name_is_shared() {
        let sites = vec![
            aggregate_site("site1", "Site 1", json!([{ "model": "model-x" }])),
            aggregate_site("site2", "Site 2", json!([{ "model": "model-x" }])),
        ];
        let naming = AggregateNamingConfig {
            naming: crate::coding::proxy_gateway::aggregate_naming::AggregateNamingMode::ModelOnly,
            ..aggregate_naming(".")
        };

        let (entries, table) =
            codex_aggregate_catalog_entries_with_failover(&sites, &naming, false).unwrap();
        assert_eq!(table[0].slug, "model-x");
        assert_eq!(table[1].slug, "model-x#2");
        assert!(entries.iter().any(|entry| entry.slug == "model-x"));
        assert!(!entries
            .iter()
            .any(|entry| entry.hidden && entry.slug == "model-x"));
    }

    #[test]
    fn aggregate_catalog_preserves_auto_review_as_an_exact_same_site_slug() {
        let sites = vec![
            (
                "site-a".to_string(),
                "Site A".to_string(),
                json!({
                    "autoReviewModelOverride": "codex-auto-review",
                    "modelCatalog": {
                        "models": [
                            { "model": "gpt-5.6-luna" },
                            { "model": "codex-auto-review" }
                        ]
                    }
                }),
            ),
            aggregate_site(
                "site-b",
                "Site B",
                json!([
                    { "model": "gpt-5.6-luna" },
                    { "model": "codex-auto-review" }
                ]),
            ),
        ];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();

        // Every visible row of the declaring site points at that site's own
        // published slug for the review model.
        let site_a_main = models
            .iter()
            .find(|model| model["slug"] == "site-a.gpt-5.6-luna")
            .unwrap();
        assert_eq!(
            site_a_main["auto_review_model_override"].as_str(),
            Some("site-a.codex-auto-review")
        );
        let site_a_review = models
            .iter()
            .find(|model| model["slug"] == "site-a.codex-auto-review")
            .unwrap();
        assert_eq!(
            site_a_review["auto_review_model_override"].as_str(),
            Some("site-a.codex-auto-review")
        );

        // Site B declares the same review model but configures no override, so it
        // must not inherit site A's — neither as site A's slug nor as a bare name.
        let site_b_main = models
            .iter()
            .find(|model| model["slug"] == "site-b.gpt-5.6-luna")
            .unwrap();
        assert!(site_b_main.get("auto_review_model_override").is_none());

        // Hidden bare-name aliases keep advertising no override: they exist for
        // spawning, not for review routing.
        for slug in ["gpt-5.6-luna", "codex-auto-review"] {
            let bare = models.iter().find(|model| model["slug"] == slug).unwrap();
            assert_eq!(bare["visibility"], "hide");
            assert!(bare.get("auto_review_model_override").is_none());
        }
    }

    #[test]
    fn aggregate_catalog_never_borrows_another_sites_auto_review_slug() {
        // Site B is the only site that publishes `codex-auto-review`, but site A
        // is the site whose config asks for it. Site A has no slug that serves
        // that model, so its rows must stay empty instead of drifting to B.
        let sites = vec![
            (
                "site-a".to_string(),
                "Site A".to_string(),
                json!({
                    "config": "model = \"gpt-5.6-luna\"",
                    "autoReviewModelOverride": "codex-auto-review",
                    "modelCatalog": { "models": [{ "model": "gpt-5.6-luna" }] }
                }),
            ),
            aggregate_site(
                "site-b",
                "Site B",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "codex-auto-review" }]),
            ),
        ];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();

        let site_a_main = models
            .iter()
            .find(|model| model["slug"] == "site-a.gpt-5.6-luna")
            .unwrap();
        assert!(site_a_main.get("auto_review_model_override").is_none());

        // Site B's own rows are untouched: it configures no override.
        let site_b_review = models
            .iter()
            .find(|model| model["slug"] == "site-b.codex-auto-review")
            .unwrap();
        assert!(site_b_review.get("auto_review_model_override").is_none());
    }

    #[test]
    fn aggregate_catalog_omits_an_auto_review_model_no_site_declares() {
        let sites = vec![(
            "site-a".to_string(),
            "Site A".to_string(),
            json!({
                "config": "model = \"gpt-5.6-luna\"",
                "autoReviewModelOverride": "missing-review-model",
                "modelCatalog": {
                    "models": [{ "model": "gpt-5.6-luna" }]
                }
            }),
        )];

        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();

        assert!(models
            .iter()
            .all(|model| model.get("auto_review_model_override").is_none()));
    }

    #[test]
    fn aggregate_catalog_normalises_cjk_site_names_into_usable_prefixes() {
        let sites = vec![aggregate_site(
            "76a6ef74af6c4151812787cc519b534b",
            "思源888 pro",
            json!([{ "model": "gpt-5.6-luna" }]),
        )];
        let mut aliases = std::collections::BTreeMap::new();
        aliases.insert(
            "76a6ef74af6c4151812787cc519b534b".to_string(),
            "思源888-pro".to_string(),
        );
        let naming = AggregateNamingConfig {
            separator: ".".to_string(),
            aliases,
            naming: AggregateNamingMode::SiteModel,
            ..AggregateNamingConfig::default()
        };

        let (entries, table) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();

        assert_eq!(entries[0].slug, "思源888-pro.gpt-5.6-luna");
        // The mapping row declares no displayName, so the catalog names the
        // model the same way the single-provider catalog does: the bundled
        // preset-models name for that id, not the raw id.
        assert_eq!(entries[0].display_name, "思源888 pro · GPT-5.6 Luna");
        // The published slug must round-trip back to (site, model) so the
        // router can address it: the multi-byte prefix is cut on a char
        // boundary, not in the middle of a character.
        assert_eq!(
            crate::coding::proxy_gateway::aggregate_naming::split_site_model_slug(
                &table[0].slug,
                ".",
                [("76a6ef74af6c4151812787cc519b534b", "思源888-pro")],
            ),
            Some((
                "76a6ef74af6c4151812787cc519b534b".to_string(),
                "gpt-5.6-luna".to_string()
            ))
        );
    }

    fn aggregate_naming_with_exposed(models: &[&str]) -> AggregateNamingConfig {
        AggregateNamingConfig {
            subagent_exposed_models: models.iter().map(|model| (*model).to_string()).collect(),
            ..AggregateNamingConfig::default()
        }
    }

    /// The ticked bare names have to win Codex's first five `spawn_agent` model
    /// hints, which are the lowest-priority `visibility = "list"` entries. The
    /// per-site slugs therefore start above them.
    #[test]
    fn aggregate_catalog_promotes_ticked_bare_names_above_the_site_slugs() {
        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "gpt-5.6-terra" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "glm-5" }])),
        ];

        let naming = aggregate_naming_with_exposed(&["gpt-5.6-terra", "glm-5"]);
        let (entries, table) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();
        let catalog =
            aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();
        let priority_of = |slug: &str| {
            models
                .iter()
                .find(|model| model["slug"].as_str() == Some(slug))
                .unwrap_or_else(|| panic!("catalog is missing `{slug}`"))
        };

        // Tick order is priority order, and both ticked names outrank every
        // site slug.
        assert_eq!(priority_of("gpt-5.6-terra")["priority"], json!(1000));
        assert_eq!(priority_of("glm-5")["priority"], json!(1001));
        assert_eq!(priority_of("site1.gpt-5.6-luna")["priority"], json!(1002));
        assert_eq!(priority_of("site1.gpt-5.6-terra")["priority"], json!(1003));
        assert_eq!(priority_of("site2.glm-5")["priority"], json!(1004));

        // Promoted rows are picker-visible, so Codex's `take(5)` can reach them.
        for slug in ["gpt-5.6-terra", "glm-5"] {
            assert_eq!(priority_of(slug)["visibility"], json!("list"));
        }

        // Promotion never touches the routing table: routing still addresses a
        // site through its own slug.
        let slugs: Vec<&str> = table.iter().map(|entry| entry.slug.as_str()).collect();
        assert_eq!(
            slugs,
            vec!["site1.gpt-5.6-luna", "site1.gpt-5.6-terra", "site2.glm-5"]
        );
    }

    /// Swapping the tick order swaps the promoted priorities, so the user's
    /// order — not byte order or declaration order — decides the hint slots.
    #[test]
    fn aggregate_catalog_promoted_priority_follows_the_tick_order() {
        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "gpt-5.6-terra" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "glm-5" }])),
        ];

        let naming = aggregate_naming_with_exposed(&["glm-5", "gpt-5.6-luna"]);
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();
        let catalog =
            aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();
        let priority_of = |slug: &str| {
            models
                .iter()
                .find(|model| model["slug"].as_str() == Some(slug))
                .unwrap()["priority"]
                .clone()
        };

        assert_eq!(priority_of("glm-5"), json!(1000));
        assert_eq!(priority_of("gpt-5.6-luna"), json!(1001));
    }

    /// A ticked name the selected sites do not declare cannot be published: it
    /// has no slug, no hidden alias and no promoted row.
    #[test]
    fn aggregate_catalog_ignores_ticked_names_no_selected_site_declares() {
        let sites = vec![aggregate_site(
            "site1",
            "Site 1",
            json!([{ "model": "glm-5" }]),
        )];

        let naming = aggregate_naming_with_exposed(&["glm-5", "gpt-5.3-codex-spark"]);
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();
        let slugs: Vec<&str> = entries.iter().map(|entry| entry.slug.as_str()).collect();
        assert_eq!(slugs, vec!["site1.glm-5", "glm-5"]);
        assert!(!slugs.contains(&"gpt-5.3-codex-spark"));
    }

    /// Ticking one name must not remove the others: Codex's
    /// `[agents] default_subagent_model`, auto-review and memory extraction all
    /// send bare names, so an unticked name keeps its hidden alias (addressable
    /// by its exact name, never listed in the model hints) and only loses its
    /// slot in the picker.
    #[test]
    fn aggregate_catalog_keeps_unticked_bare_names_hidden() {
        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "gpt-5.6-terra" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "glm-5" }])),
        ];

        let naming = aggregate_naming_with_exposed(&["glm-5"]);
        let (entries, table) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();
        let catalog =
            aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();
        let slugs: Vec<&str> = models
            .iter()
            .map(|model| model["slug"].as_str().unwrap())
            .collect();
        // Site slugs keep their publication order, the ticked name is promoted
        // right after them and the unticked names stay as trailing hidden rows.
        assert_eq!(
            slugs,
            vec![
                "site1.gpt-5.6-luna",
                "site1.gpt-5.6-terra",
                "site2.glm-5",
                "glm-5",
                "gpt-5.6-luna",
                "gpt-5.6-terra"
            ]
        );
        let model_of = |slug: &str| {
            models
                .iter()
                .find(|model| model["slug"].as_str() == Some(slug))
                .unwrap_or_else(|| panic!("catalog is missing `{slug}`"))
        };
        // The ticked name wins a hint slot; the unticked ones stay addressable
        // but hidden and far behind every visible row.
        assert_eq!(model_of("glm-5")["visibility"], json!("list"));
        for slug in ["gpt-5.6-luna", "gpt-5.6-terra"] {
            assert_eq!(model_of(slug)["visibility"], json!("hide"));
            assert!(model_of(slug)["priority"].as_u64().unwrap() >= HIDDEN_ALIAS_PRIORITY_BASE);
        }
        // Routing still reaches the unticked models through their site slugs,
        // and bare-name rows never enter the slug table.
        let routed: Vec<&str> = table.iter().map(|entry| entry.slug.as_str()).collect();
        assert_eq!(
            routed,
            vec!["site1.gpt-5.6-luna", "site1.gpt-5.6-terra", "site2.glm-5"]
        );
    }

    /// The default exposure set is the historical behavior and must not change:
    /// nothing is promoted, every declared bare name stays a hidden alias.
    #[test]
    fn aggregate_catalog_default_exposure_set_promotes_nothing() {
        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "gpt-5.6-terra" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "glm-5" }])),
        ];

        let naming = aggregate_naming(".");
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();
        let catalog =
            aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();
        assert!(models
            .iter()
            .all(|model| model["visibility"].as_str() == Some("list")
                || model["priority"].as_u64().unwrap() >= HIDDEN_ALIAS_PRIORITY_BASE));
        // Bare names are hidden; no second visible row was invented for them.
        let visible: Vec<&str> = models
            .iter()
            .filter(|model| model["visibility"].as_str() == Some("list"))
            .map(|model| model["slug"].as_str().unwrap())
            .collect();
        assert_eq!(
            visible,
            vec!["site1.gpt-5.6-luna", "site1.gpt-5.6-terra", "site2.glm-5"]
        );
    }

    #[test]
    fn aggregate_catalog_default_exposure_set_publishes_every_bare_model() {
        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "gpt-5.6-terra" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "glm-5" }])),
        ];

        // An empty exposure selection promotes nothing, while every declared
        // bare name remains callable through a hidden alias.
        let naming = aggregate_naming(".");
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();
        let hidden = entries
            .iter()
            .filter(|entry| entry.hidden)
            .map(|entry| entry.slug.as_str())
            .collect::<Vec<_>>();
        assert_eq!(hidden, vec!["gpt-5.6-luna", "gpt-5.6-terra", "glm-5"]);
    }

    /// Ticking a subset only decides who is *listed*. Every unticked bare name
    /// the selected sites declare is still published as a hidden row, so a
    /// subagent (or `[agents] default_subagent_model`) that sends the exact bare
    /// name keeps resolving it.
    #[test]
    fn aggregate_catalog_narrowed_exposure_set_hides_every_other_bare_name() {
        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "gpt-5.6-terra" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "glm-5" }])),
        ];

        let (entries, _) =
            codex_aggregate_catalog_entries(&sites, &aggregate_naming_with_exposed(&["glm-5"]))
                .unwrap();
        let hidden = entries
            .iter()
            .filter(|entry| entry.hidden)
            .map(|entry| entry.slug.as_str())
            .collect::<Vec<_>>();
        // Only the ticked name leaves the hidden table (it is promoted into the
        // picker); every unticked bare name stays published as a hidden row.
        assert_eq!(hidden, vec!["gpt-5.6-luna", "gpt-5.6-terra"]);
        // The visible `<site><sep><model>` table is untouched by the exposure
        // set: it gains the promoted bare name and keeps every site slug.
        let visible = entries
            .iter()
            .filter(|entry| !entry.hidden)
            .map(|entry| entry.slug.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            visible,
            vec![
                "site1.gpt-5.6-luna",
                "site1.gpt-5.6-terra",
                "site2.glm-5",
                "glm-5"
            ]
        );
    }

    #[test]
    fn aggregate_catalog_keeps_narrowed_out_names_addressable_by_slug() {
        use crate::coding::proxy_gateway::aggregate_naming::build_aggregate_bare_model_universe;

        let sites = vec![
            aggregate_site(
                "site1",
                "Site 1",
                json!([{ "model": "gpt-5.6-luna" }, { "model": "gpt-5.6-terra" }]),
            ),
            aggregate_site("site2", "Site 2", json!([{ "model": "gpt-5.6-luna" }])),
        ];

        // The drawer's universe (the site-declared models, first site wins) must
        // keep reporting every declared bare name so an unticked one can be
        // ticked back on later; it deliberately ignores the exposure set.
        let declared = sites
            .iter()
            .map(|(site_id, _, settings_config)| {
                let models = aggregate_site_model_specs(settings_config)
                    .into_iter()
                    .map(|spec| spec.model)
                    .collect::<Vec<_>>();
                (site_id.clone(), models)
            })
            .collect::<Vec<_>>();
        let universe = build_aggregate_bare_model_universe(&declared);
        assert_eq!(
            universe
                .iter()
                .map(|entry| (entry.site_id.as_str(), entry.model.as_str()))
                .collect::<Vec<_>>(),
            vec![("site1", "gpt-5.6-luna"), ("site1", "gpt-5.6-terra"),]
        );

        // The ticked name is promoted into the picker. The unticked name stays
        // addressable by its exact bare name after all — it is published as a
        // hidden row, so it is never listed in the hints but an explicit bare
        // call still resolves — and it keeps its `<site><sep><model>` slug.
        let (entries, _) = codex_aggregate_catalog_entries(
            &sites,
            &aggregate_naming_with_exposed(&["gpt-5.6-terra"]),
        )
        .unwrap();
        let hidden = entries
            .iter()
            .filter(|entry| entry.hidden)
            .map(|entry| entry.slug.as_str())
            .collect::<Vec<_>>();
        assert_eq!(hidden, vec!["gpt-5.6-luna"]);
        let visible = entries
            .iter()
            .filter(|entry| !entry.hidden)
            .map(|entry| entry.slug.as_str())
            .collect::<Vec<_>>();
        assert!(visible.contains(&"site1.gpt-5.6-luna"));
        assert!(visible.contains(&"gpt-5.6-terra"));
    }

    #[test]
    fn aggregate_catalog_model_only_numbering_ignores_hidden_aliases() {
        let sites = vec![
            aggregate_site("site-a", "Site A", json!([{ "model": "gpt-5.6-luna" }])),
            aggregate_site("site-b", "Site B", json!([{ "model": "gpt-5.6-luna" }])),
        ];
        let naming = AggregateNamingConfig {
            separator: ".".to_string(),
            aliases: std::collections::BTreeMap::new(),
            naming: AggregateNamingMode::ModelOnly,
            ..AggregateNamingConfig::default()
        };

        let (entries, table) = codex_aggregate_catalog_entries(&sites, &naming).unwrap();

        // `model_only` already publishes the bare names, so no hidden entries
        // are added and the `#N` table stays exactly as before this change.
        let slugs: Vec<&str> = table.iter().map(|entry| entry.slug.as_str()).collect();
        assert_eq!(slugs, vec!["gpt-5.6-luna", "gpt-5.6-luna#2"]);
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| !entry.hidden));
    }

    #[test]
    fn aggregate_catalog_reports_a_bare_name_that_collides_with_a_generated_slug() {
        // Site `a` publishes `a.luna`; site `b` declares a model literally named
        // `a.luna`. The bare name is already taken by site a's generated slug,
        // so silently publishing it would mis-route. Expect a clear error.
        let sites = vec![
            aggregate_site("a", "A", json!([{ "model": "luna" }])),
            aggregate_site("b", "B", json!([{ "model": "a.luna" }])),
        ];

        let error = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap_err();

        assert!(error.contains("a.luna"), "unexpected error: {error}");
    }

    #[test]
    fn aggregate_slug_table_pairs_every_catalog_slug_with_its_site_and_model() {
        let sites = vec![
            aggregate_site("site-a", "Site A", json!([{ "model": "m1" }])),
            aggregate_site("site-b", "Site B", json!([{ "model": "m1" }])),
        ];

        let table = codex_aggregate_slug_table(&sites, &aggregate_naming(".")).unwrap();

        // The persisted table must address the same pairs the catalog publishes,
        // in the same order, so routing never diverges from the model list.
        let pairs: Vec<(&str, &str, &str)> = table
            .iter()
            .map(|entry| {
                (
                    entry.site_id.as_str(),
                    entry.upstream_model.as_str(),
                    entry.slug.as_str(),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            vec![("site-a", "m1", "site-a.m1"), ("site-b", "m1", "site-b.m1")]
        );
    }

    #[test]
    fn remove_aggregate_catalog_clears_pointer_only_when_it_is_ours() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");

        // Our pointer: removed.
        std::fs::write(
            &config_path,
            format!("model_provider = \"custom\"\nmodel_catalog_json = \"{AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME}\"\n"),
        )
        .unwrap();
        remove_codex_aggregate_catalog(temp_dir.path()).unwrap();
        let after = std::fs::read_to_string(&config_path).unwrap();
        assert!(!after.contains("model_catalog_json"));
        assert!(after.contains("model_provider"));

        // Someone else's pointer: left untouched.
        std::fs::write(
            &config_path,
            "model_catalog_json = \"other-catalog.json\"\n",
        )
        .unwrap();
        remove_codex_aggregate_catalog(temp_dir.path()).unwrap();
        let untouched = std::fs::read_to_string(&config_path).unwrap();
        assert!(untouched.contains("other-catalog.json"));
    }

    #[test]
    fn remove_aggregate_catalog_is_noop_without_config_file() {
        let temp_dir = tempfile::tempdir().expect("tempdir");

        assert!(remove_codex_aggregate_catalog(temp_dir.path()).is_ok());
    }

    #[test]
    fn pre_aggregate_catalog_snapshot_restores_pointer_and_file() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        let catalog_path = temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        std::fs::write(
            &config_path,
            format!(
                "model_provider = \"custom\"\nmodel_catalog_json = \"{AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME}\"\n"
            ),
        )
        .unwrap();
        std::fs::write(&catalog_path, "{\"models\":[{\"slug\":\"single-site\"}]}").unwrap();

        let snapshot = capture_codex_pre_aggregate_catalog(temp_dir.path()).unwrap();
        assert_eq!(
            snapshot.pointer.as_deref(),
            Some(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME)
        );
        assert!(snapshot
            .file_content
            .as_deref()
            .unwrap()
            .contains("single-site"));

        // Aggregate engage overwrites the pointer and the shared catalog file.
        std::fs::write(&catalog_path, "{\"models\":[{\"slug\":\"site-a.m1\"}]}").unwrap();
        ensure_codex_model_catalog_pointer(temp_dir.path()).unwrap();

        restore_codex_pre_aggregate_catalog(temp_dir.path(), &snapshot).unwrap();

        let restored_config = std::fs::read_to_string(&config_path).unwrap();
        assert!(restored_config.contains(&format!(
            "model_catalog_json = \"{AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME}\""
        )));
        let restored_catalog = std::fs::read_to_string(&catalog_path).unwrap();
        assert!(restored_catalog.contains("single-site"));
        assert!(!restored_catalog.contains("site-a.m1"));
    }

    #[test]
    fn pre_aggregate_catalog_snapshot_restores_an_external_pointer() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        std::fs::write(&config_path, "model_catalog_json = \"external.json\"\n").unwrap();

        let snapshot = capture_codex_pre_aggregate_catalog(temp_dir.path()).unwrap();
        assert_eq!(snapshot.pointer.as_deref(), Some("external.json"));
        assert!(snapshot.file_content.is_none());

        // Aggregate engage claims the pointer and creates the shared file.
        ensure_codex_model_catalog_pointer(temp_dir.path()).unwrap();
        let catalog_path = temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        std::fs::write(&catalog_path, "{\"models\":[]}").unwrap();

        restore_codex_pre_aggregate_catalog(temp_dir.path(), &snapshot).unwrap();

        let restored_config = std::fs::read_to_string(&config_path).unwrap();
        assert!(restored_config.contains("external.json"));
        assert!(!restored_config.contains(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME));
        // The shared file did not exist before the takeover, so it is removed.
        assert!(!catalog_path.exists());
    }

    #[test]
    fn pre_aggregate_catalog_snapshot_without_pointer_keeps_a_leftover_file() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        let catalog_path = temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        std::fs::write(&config_path, "model_provider = \"custom\"\n").unwrap();
        std::fs::write(&catalog_path, "{\"models\":[{\"slug\":\"leftover\"}]}").unwrap();

        let snapshot = capture_codex_pre_aggregate_catalog(temp_dir.path()).unwrap();
        assert!(snapshot.pointer.is_none());
        assert!(snapshot
            .file_content
            .as_deref()
            .unwrap()
            .contains("leftover"));

        ensure_codex_model_catalog_pointer(temp_dir.path()).unwrap();
        std::fs::write(&catalog_path, "{\"models\":[{\"slug\":\"site-a.m1\"}]}").unwrap();

        restore_codex_pre_aggregate_catalog(temp_dir.path(), &snapshot).unwrap();

        let restored_config = std::fs::read_to_string(&config_path).unwrap();
        assert!(!restored_config.contains("model_catalog_json"));
        let restored_catalog = std::fs::read_to_string(&catalog_path).unwrap();
        assert!(restored_catalog.contains("leftover"));
        assert!(!restored_catalog.contains("site-a.m1"));
    }

    #[test]
    fn pre_aggregate_catalog_snapshot_of_a_bare_config_removes_the_created_file() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        std::fs::write(&config_path, "model_provider = \"custom\"\n").unwrap();

        let snapshot = capture_codex_pre_aggregate_catalog(temp_dir.path()).unwrap();
        assert!(snapshot.pointer.is_none());
        assert!(snapshot.file_content.is_none());

        let catalog_path = temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        std::fs::write(&catalog_path, "{\"models\":[]}").unwrap();
        ensure_codex_model_catalog_pointer(temp_dir.path()).unwrap();

        restore_codex_pre_aggregate_catalog(temp_dir.path(), &snapshot).unwrap();

        assert!(!std::fs::read_to_string(&config_path)
            .unwrap()
            .contains("model_catalog_json"));
        assert!(!catalog_path.exists());
    }

    #[test]
    fn ensure_catalog_pointer_sets_and_restores_the_managed_pointer() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");

        // Absent pointer: the takeover asserts it, so a re-engage round trip
        // (which drops it first) still ends with Codex reading the catalog.
        std::fs::write(&config_path, "model_provider = \"custom\"\n").unwrap();
        ensure_codex_model_catalog_pointer(temp_dir.path()).unwrap();
        let after = std::fs::read_to_string(&config_path).unwrap();
        assert!(after.contains(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME));
        assert!(after.contains("model_provider"));

        // Round trip: retire then re-assert, exactly like restore-direct ->
        // re-engage, and the pointer must come back.
        remove_codex_aggregate_catalog(temp_dir.path()).unwrap();
        assert!(!std::fs::read_to_string(&config_path)
            .unwrap()
            .contains("model_catalog_json"));
        ensure_codex_model_catalog_pointer(temp_dir.path()).unwrap();
        assert!(std::fs::read_to_string(&config_path)
            .unwrap()
            .contains(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME));
    }

    #[test]
    fn read_aggregate_selection_returns_none_without_manifest() {
        let temp_dir = tempfile::tempdir().expect("tempdir");

        assert!(read_codex_aggregate_selection(temp_dir.path()).is_none());
    }

    #[test]
    fn prepare_codex_config_with_model_catalog_writes_relative_pointer() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "autoReviewModelOverride": "deepseek-v4-flash",
            "modelCatalog": {
                "models": [
                    {
                        "model": "deepseek-v4-flash",
                        "displayName": "DeepSeek Flash",
                        "contextWindow": 64000
                    },
                    {
                        "model": "no-such-model",
                        "displayName": "Unknown Model"
                    }
                ]
            }
        });

        let rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model_provider = \"custom\"",
        )
        .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();
        let catalog_path = temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        let catalog_text = std::fs::read_to_string(catalog_path).unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        assert_eq!(
            doc["model_catalog_json"].as_str(),
            Some(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME)
        );
        assert_eq!(
            catalog["models"][0]["slug"].as_str(),
            Some("deepseek-v4-flash")
        );
        assert_eq!(
            catalog["models"][0]["context_window"].as_u64(),
            Some(64_000)
        );
        assert_eq!(
            catalog["models"][0]["auto_review_model_override"].as_str(),
            Some("deepseek-v4-flash")
        );
        assert!(catalog["models"][0].get("model_messages").is_some());
        // no-such-model is unknown to both the curated presets and the
        // models.dev catalog, so the entry falls back to
        // CODEX_DEFAULT_CONTEXT_WINDOW (272_000). The fallback must not be
        // written as `max_context_window`: Codex clamps its own config-level
        // `model_context_window` override to that max, which would pin the
        // model to 272k even after the user sets a larger window.
        assert_eq!(
            catalog["models"][1]["context_window"].as_u64(),
            Some(272_000)
        );
        assert!(catalog["models"][1].get("max_context_window").is_none());
        assert_eq!(
            catalog["models"][1]["auto_review_model_override"].as_str(),
            Some("deepseek-v4-flash")
        );
    }

    #[test]
    fn codex_model_catalog_uses_preset_context_limit_when_row_omits_it() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [{ "model": "deepseek-v4.1-flash", "displayName": "DeepSeek V4.1 Flash" }]
            }
        });

        prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model_provider = \"custom\"",
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                temp_dir
                    .path()
                    .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
            )
            .unwrap(),
        )
        .unwrap();
        let entry = &catalog["models"][0];

        // The bundled preset knows this id, so its declaration wins over the
        // neutral 272k fallback and is a real value: it may be written as max.
        assert_eq!(entry["context_window"].as_u64(), Some(1_000_000));
        assert_eq!(entry["max_context_window"].as_u64(), Some(1_000_000));
    }

    #[test]
    fn codex_model_catalog_configured_default_wins_over_preset_context_limit() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [{ "model": "deepseek-v4.1-flash" }]
            }
        });

        prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model_provider = \"custom\"\nmodel_context_window = 200000",
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                temp_dir
                    .path()
                    .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
            )
            .unwrap(),
        )
        .unwrap();
        let entry = &catalog["models"][0];

        // The user's config-level default outranks the preset's capability
        // declaration, matching the documented precedence chain.
        assert_eq!(entry["context_window"].as_u64(), Some(200_000));
        assert_eq!(entry["max_context_window"].as_u64(), Some(200_000));
    }

    #[test]
    fn codex_model_catalog_row_context_window_wins_over_configured_default() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [{ "model": "deepseek-v4.1-flash", "contextWindow": 300000 }]
            }
        });

        prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model_provider = \"custom\"\nmodel_context_window = 200000",
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                temp_dir
                    .path()
                    .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
            )
            .unwrap(),
        )
        .unwrap();
        let entry = &catalog["models"][0];

        assert_eq!(entry["context_window"].as_u64(), Some(300_000));
        assert_eq!(entry["max_context_window"].as_u64(), Some(300_000));
    }

    #[test]
    fn aggregate_catalog_uses_each_sites_configured_context_window() {
        let sites = vec![
            (
                "site-a".to_string(),
                "Site A".to_string(),
                json!({
                    "config": "model = \"m1\"\nmodel_context_window = 500000",
                    "modelCatalog": { "models": [{ "model": "m1" }] }
                }),
            ),
            (
                "site-b".to_string(),
                "Site B".to_string(),
                json!({
                    "config": "model = \"m2\"\nmodel_context_window = 700000",
                    "modelCatalog": { "models": [{ "model": "m2" }] }
                }),
            ),
        ];
        let (entries, _) = codex_aggregate_catalog_entries(&sites, &aggregate_naming(".")).unwrap();
        let catalog = aggregate_catalog_from_entries(&entries);
        let models = catalog["models"].as_array().unwrap();

        let by_slug = |slug: &str| {
            models
                .iter()
                .find(|entry| entry["slug"].as_str() == Some(slug))
                .unwrap_or_else(|| panic!("missing aggregate catalog entry {slug}"))
        };

        // Each site's own `model_context_window` applies to its rows instead of
        // the retired global aggregate default.
        assert_eq!(
            by_slug("site-a.m1")["context_window"].as_u64(),
            Some(500_000)
        );
        assert_eq!(
            by_slug("site-b.m2")["context_window"].as_u64(),
            Some(700_000)
        );
        // The bare-name alias mirrors the site row it stands for.
        assert_eq!(by_slug("m1")["context_window"].as_u64(), Some(500_000));
        assert_eq!(by_slug("m1")["visibility"].as_str(), Some("hide"));
    }

    const DEEPSEEK_NATIVE_CONFIG: &str = r#"model = "deepseek-v4-flash"
model_provider = "custom"

[model_providers.custom]
name = "deepseek"
base_url = "https://api.deepseek.com"
wire_api = "responses"
"#;

    #[test]
    fn native_safe_override_replaces_the_deepseek_vendor_catalog() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [{ "model": "deepseek-flash" }]
            }
        });

        prepare_codex_config_with_model_catalog_for_profile(
            temp_dir.path(),
            Some(&settings),
            DEEPSEEK_NATIVE_CONFIG,
            CodexCatalogToolProfile::NativeSafe,
        )
        .expect("safe catalog generation should not error");

        let catalog_path = temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        let catalog: Value = serde_json::from_str(
            &std::fs::read_to_string(&catalog_path).expect("catalog file"),
        )
        .expect("catalog json");
        let model = &catalog["models"][0];
        assert!(model.get("apply_patch_tool_type").is_none());
        assert_eq!(model["supports_search_tool"], json!(false));
        assert_eq!(model["multi_agent_version"], json!("disabled"));
    }

    #[test]
    fn deepseek_host_native_catalog_mirrors_official_entries() {
        // DeepSeek publishes an official Codex models.json (freeform
        // apply_patch + GPT-5 harness + low/high/max reasoning levels). For a
        // deepseek.com native provider the generated catalog must mirror it
        // verbatim instead of the stripped neutral template — the harness
        // tells the model to use apply_patch, so stripping the tool while
        // keeping the harness would be self-inconsistent.
        //
        // `deepseek-flash` is the official v1.3.0 slug (renamed from
        // `deepseek-v4-flash`) and the official entry declares
        // text+image input — the matched vendor declaration must survive.
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [
                    { "model": "deepseek-flash", "displayName": "DeepSeek Flash" },
                    { "model": "deepseek-v4-pro", "contextWindow": 500_000 }
                ]
            }
        });

        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            DEEPSEEK_NATIVE_CONFIG,
        )
        .expect("vendor catalog generation should not error");
        let catalog_path = temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME);
        let catalog_text = std::fs::read_to_string(catalog_path).unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        let flash = &catalog["models"][0];
        assert_eq!(
            flash.get("slug").and_then(|v| v.as_str()),
            Some("deepseek-flash")
        );
        assert_eq!(
            flash.get("apply_patch_tool_type").and_then(|v| v.as_str()),
            Some("freeform"),
            "official DeepSeek entries keep the freeform apply_patch grant"
        );
        assert!(
            flash
                .get("base_instructions")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.contains("Codex")),
            "official harness must survive verbatim"
        );
        let efforts: Vec<&str> = flash["supported_reasoning_levels"]
            .as_array()
            .expect("official reasoning levels array")
            .iter()
            .filter_map(|level| level.get("effort").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(efforts, vec!["low", "high", "max"]);

        // DeepSeek has no Responses `tool_search` support, so the vendor entry
        // must not advertise it: Codex gates deferred/namespaced MCP tools on
        // this flag and would hide every MCP tool behind a tool_search the
        // native provider cannot serve (cc-switch 5a040348, #6647).
        assert_eq!(
            flash.get("supports_search_tool"),
            Some(&json!(false)),
            "the DeepSeek vendor entry must list MCP tools inline"
        );
        // The official deepseek-flash entry declares text+image (the renamed
        // flagship supports image input); the matched vendor declaration must
        // reach the generated catalog verbatim.
        assert_eq!(
            flash.get("input_modalities"),
            Some(&json!(["text", "image"]))
        );
        assert!(
            flash.get("model_messages").is_some(),
            "official entries are mirrored verbatim, incl. model_messages"
        );
        // No explicit contextWindow on the row: the official 1m window must
        // survive instead of being clobbered by the neutral default.
        assert_eq!(
            flash.get("context_window").and_then(|v| v.as_u64()),
            Some(1_048_576)
        );
        // Explicit user display name still wins over the official one.
        assert_eq!(
            flash.get("display_name").and_then(|v| v.as_str()),
            Some("DeepSeek Flash")
        );

        let pro = &catalog["models"][1];
        assert_eq!(
            pro.get("slug").and_then(|v| v.as_str()),
            Some("deepseek-v4-pro")
        );
        // Matches the official slug, so the official display name survives when
        // the user did not provide an explicit one.
        assert_eq!(
            pro.get("display_name").and_then(|v| v.as_str()),
            Some("DeepSeek-V4-Pro")
        );
        // The official pro entry is text-only (confirmed by the preset registry
        // too), and must stay text-only.
        assert_eq!(pro.get("input_modalities"), Some(&json!(["text"])));
        // Explicit user context window override wins over the official 1m.
        assert_eq!(
            pro.get("context_window").and_then(|v| v.as_u64()),
            Some(500_000)
        );
        assert_eq!(
            pro.get("apply_patch_tool_type").and_then(|v| v.as_str()),
            Some("freeform")
        );
    }

    #[test]
    fn deepseek_unknown_model_clones_flagship_tools_but_not_its_modalities() {
        // A user model that does not match any official slug (e.g.
        // `deepseek-reasoner`) clones the flagship entry for its tool profile
        // but must NOT keep the flagship's display name / description —
        // it would show the wrong model name in the Codex model selector.
        //
        // The flagship's `input_modalities` are NOT inherited either:
        // `deepseek-reasoner` is a known text-only preset model, so the
        // preset registry decides (issue #368: an unmatched id must not be
        // dragged to text-only by a stale flagship entry — and a
        // known-text-only id must not fail open either).
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [
                    { "model": "deepseek-reasoner" }
                ]
            }
        });

        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            DEEPSEEK_NATIVE_CONFIG,
        )
        .expect("vendor catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        let entry = &catalog["models"][0];
        assert_eq!(
            entry.get("slug").and_then(|v| v.as_str()),
            Some("deepseek-reasoner")
        );
        // Must show the user's own model id, not the flagship's name.
        assert_eq!(
            entry.get("display_name").and_then(|v| v.as_str()),
            Some("deepseek-reasoner")
        );
        assert_eq!(
            entry.get("description").and_then(|v| v.as_str()),
            Some("deepseek-reasoner")
        );
        // Tool profile still inherited from the flagship.
        assert_eq!(
            entry.get("apply_patch_tool_type").and_then(|v| v.as_str()),
            Some("freeform")
        );
        // Known text-only preset model: text-only, not the flagship's profile
        // and not a fail-open image grant.
        assert_eq!(entry.get("input_modalities"), Some(&json!(["text"])));
    }

    #[test]
    fn deepseek_unknown_model_with_preset_image_support_advertises_image() {
        // Issue #368 regression: the official catalog renamed
        // `deepseek-v4-flash` to `deepseek-flash`, and `deepseek-v4.1-flash`
        // is the stale preset-side spelling of the same model — neither
        // matches an official slug in the bundled vendor snapshot. The
        // bundled presets declare text+image for that id, and an image
        // declaration from EITHER source must win — the id must not be
        // declared text-only merely because the vendor snapshot predates the
        // rename.
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [
                    { "model": "deepseek-v4.1-flash" }
                ]
            }
        });

        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            DEEPSEEK_NATIVE_CONFIG,
        )
        .expect("vendor catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        let entry = &catalog["models"][0];
        assert_eq!(
            entry.get("input_modalities"),
            Some(&json!(["text", "image"])),
            "preset image declaration must win over the missing vendor slug"
        );
    }

    #[test]
    fn deepseek_fully_unknown_model_fails_open_to_text_and_image() {
        // An id neither the vendor catalog nor the bundled presets know fails
        // open to text+image, matching Codex's own `default_input_modalities`
        // (the field omitted defaults to text+image): a visible upstream error
        // beats silently stripping user images.
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [
                    { "model": "my-custom-vision-model" }
                ]
            }
        });

        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            DEEPSEEK_NATIVE_CONFIG,
        )
        .expect("vendor catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        let entry = &catalog["models"][0];
        assert_eq!(
            entry.get("input_modalities"),
            Some(&json!(["text", "image"]))
        );
    }

    #[test]
    fn deepseek_user_row_modalities_override_wins_over_everything() {
        // The per-row `modalities.input` declaration is the only user-facing
        // way to force a modality set: it beats the vendor's image grant
        // (forcing text-only) and beats the preset text-only registry (forcing
        // image on).
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [
                    {
                        "model": "deepseek-flash",
                        "modalities": { "input": ["text"] }
                    },
                    {
                        "model": "deepseek-v4-pro",
                        "modalities": { "input": ["text", "image"] }
                    }
                ]
            }
        });

        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            DEEPSEEK_NATIVE_CONFIG,
        )
        .expect("vendor catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        let flash = &catalog["models"][0];
        assert_eq!(
            flash.get("input_modalities"),
            Some(&json!(["text"])),
            "explicit text-only row declaration must beat the vendor image grant"
        );
        let pro = &catalog["models"][1];
        assert_eq!(
            pro.get("input_modalities"),
            Some(&json!(["text", "image"])),
            "explicit image row declaration must beat the vendor text-only declaration"
        );
    }

    #[test]
    fn codex_catalog_drops_modalities_codex_cannot_deserialize() {
        // Preset and vendor data can declare values the Codex `InputModality`
        // enum does not know (models.dev ships video/pdf); shipping them makes
        // Codex reject the whole catalog file when it loads the config.
        assert_eq!(
            sanitize_codex_catalog_input_modalities(&[
                "text".to_string(),
                "image".to_string(),
                "video".to_string(),
                "pdf".to_string(),
            ]),
            vec!["text", "image"]
        );
        // Audio is a real Codex modality and survives.
        assert_eq!(
            sanitize_codex_catalog_input_modalities(&[
                "text".to_string(),
                "image".to_string(),
                "audio".to_string(),
                "video".to_string(),
            ]),
            vec!["text", "image", "audio"]
        );
        // Case and whitespace are normalized; a fully unusable declaration
        // falls back to Codex's own text+image default instead of an empty
        // array.
        assert_eq!(
            sanitize_codex_catalog_input_modalities(&[
                " TEXT ".to_string(),
                "Image".to_string(),
                "VIDEO".to_string(),
            ]),
            vec!["text", "image"]
        );
        assert_eq!(
            sanitize_codex_catalog_input_modalities(&["video".to_string(), "pdf".to_string()]),
            vec!["text", "image"]
        );

        // The vendor branch goes through the same filter: an unknown id with a
        // matched vendor entry keeps its image grant but loses video.
        let spec = CodexCatalogModelSpec {
            model: "my-relay-model".to_string(),
            display_name: None,
            context_window: None,
            auto_review_model_override: None,
            reasoning_levels: None,
            default_reasoning_level: None,
            service_tiers: None,
            input_modalities: None,
        };
        assert_eq!(
            codex_catalog_effective_input_modalities(
                &spec,
                Some(&json!(["text", "image", "video"]))
            ),
            vec!["text", "image"]
        );
    }

    #[test]
    fn preset_video_modalities_are_dropped_from_the_generated_catalog() {
        // End-to-end through the user path: a mapping row whose model id the
        // bundled presets know used to emit the preset's full modality list,
        // including video/pdf (issue #218 comment: Codex failed to load).
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [
                    { "model": "gemini-2.5-flash" },
                    { "model": "kimi-k2.5" }
                ]
            }
        });

        prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            "model = \"gemini-2.5-flash\"\n",
        )
        .expect("catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        // gemini-2.5-flash declares text/image/audio/video/pdf: video and pdf
        // are dropped, audio (a real Codex modality) is kept.
        assert_eq!(
            catalog["models"][0].get("input_modalities"),
            Some(&json!(["text", "image", "audio"]))
        );
        // kimi-k2.5 declares text/image/video: video is dropped.
        assert_eq!(
            catalog["models"][1].get("input_modalities"),
            Some(&json!(["text", "image"]))
        );
    }

    #[test]
    fn deepseek_vendor_entry_user_reasoning_override_wins_over_official() {
        // DeepSeek's official catalog declares low/high/max. A per-model
        // reasoningLevels override must replace the vendor's set, and the
        // default falls back to the template default ("high") when the user
        // omits defaultReasoningLevel and it is still canonical.
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [
                    {
                        "model": "deepseek-v4-flash",
                        "displayName": "DeepSeek V4 Flash",
                        "reasoningLevels": ["low", "medium", "high", "xhigh", "max", "ultra"]
                    }
                ]
            }
        });

        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            DEEPSEEK_NATIVE_CONFIG,
        )
        .expect("vendor catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();

        let entry = &catalog["models"][0];
        let efforts: Vec<&str> = entry["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|level| level.get("effort").and_then(|v| v.as_str()))
            .collect();
        // User's 6-level set replaces the vendor's low/high/max.
        assert_eq!(
            efforts,
            vec!["low", "medium", "high", "xhigh", "max", "ultra"]
        );
        // No explicit user default → template default "high" is still canonical → kept.
        assert_eq!(
            entry
                .get("default_reasoning_level")
                .and_then(|v| v.as_str()),
            Some("high")
        );
    }

    #[test]
    fn non_deepseek_or_non_native_provider_keeps_neutral_template() {
        // Aggregator host or non-Responses target must NOT inherit the
        // official freeform apply_patch / image-free catalog: wrongly granting
        // freeform apply_patch to an aggregator that does not honor it would
        // reintroduce the custom-tool rejection bug.
        //
        // Modality-wise the neutral path still resolves through the shared
        // chain: a preset-known text-only id (deepseek-v4-flash) stays
        // text-only even here, while an id nothing knows fails open to
        // text+image.
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [
                    { "model": "deepseek-v4-flash", "displayName": "DeepSeek Flash" },
                    { "model": "my-relay-model" }
                ]
            }
        });

        // Aggregator host with native responses: neutral template, not mirror.
        let aggregator_config = r#"model = "deepseek-v4-flash"
model_provider = "custom"

[model_providers.custom]
name = "aggregator"
base_url = "https://proxy.example.com/v1"
wire_api = "responses"
"#;
        let _rendered = prepare_codex_config_with_model_catalog(
            temp_dir.path(),
            Some(&settings),
            aggregator_config,
        )
        .expect("aggregator host catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();
        let entry = &catalog["models"][0];
        assert_eq!(
            entry.get("slug").and_then(|v| v.as_str()),
            Some("deepseek-v4-flash")
        );
        // Preset-known text-only id: the neutral template's fail-open default
        // does NOT override the preset's confirmed declaration.
        assert_eq!(entry.get("input_modalities"), Some(&json!(["text"])));
        // Fully unknown id: fail open, image-friendly.
        let relay = &catalog["models"][1];
        assert_eq!(
            relay.get("input_modalities"),
            Some(&json!(["text", "image"]))
        );
        assert_eq!(
            relay.get("web_search_tool_type").and_then(|v| v.as_str()),
            Some("text_and_image")
        );
        assert_eq!(
            relay.get("context_window").and_then(|v| v.as_u64()),
            Some(272_000)
        );
        // The neutral template keeps `supports_search_tool: true` on purpose:
        // cross-protocol targets are proxied by the gateway, which flattens
        // `tool_search`/namespace tools for Chat/Anthropic upstreams. Only the
        // native DeepSeek Responses mirror above turns it off.
        assert_eq!(relay.get("supports_search_tool"), Some(&json!(true)));

        // DeepSeek host but non-native target (chat): also neutral template.
        let chat_config = r#"model = "deepseek-v4-flash"
model_provider = "custom"

[model_providers.custom]
name = "deepseek"
base_url = "https://api.deepseek.com"
wire_api = "chat"
"#;
        let _rendered =
            prepare_codex_config_with_model_catalog(temp_dir.path(), Some(&settings), chat_config)
                .expect("chat target catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();
        let entry = &catalog["models"][0];
        assert_eq!(entry.get("input_modalities"), Some(&json!(["text"])));

        // Host that merely CONTAINS "deepseek.com" as a substring is not the
        // official gateway — must stay neutral to avoid granting the official
        // freeform apply_patch capability to an unrelated host.
        let spoof_config = r#"model = "deepseek-v4-flash"
model_provider = "custom"

[model_providers.custom]
name = "deepseek"
base_url = "https://deepseek.com.evil.example/v1"
wire_api = "responses"
"#;
        let _rendered =
            prepare_codex_config_with_model_catalog(temp_dir.path(), Some(&settings), spoof_config)
                .expect("spoof host catalog generation should not error");
        let catalog_text = std::fs::read_to_string(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
        )
        .unwrap();
        let catalog: serde_json::Value = serde_json::from_str(&catalog_text).unwrap();
        let entry = &catalog["models"][0];
        // Substring host must NOT trigger the official DeepSeek mirror: the
        // modality stays the preset's text-only declaration. (The context
        // window now comes from the preset fallback, so it is not evidence of
        // the vendor mirror either way.)
        assert_eq!(entry.get("input_modalities"), Some(&json!(["text"])));
        // An id neither the presets nor the vendor mirror knows keeps the
        // neutral 272k fallback, and the fallback is not written as a max cap.
        let unknown = &catalog["models"][1];
        assert_eq!(
            unknown.get("context_window").and_then(|v| v.as_u64()),
            Some(272_000),
            "spoof host must not inherit the official vendor context window"
        );
        assert!(unknown.get("max_context_window").is_none());
    }

    #[test]
    fn prepare_codex_config_with_empty_catalog_removes_ai_toolbox_pointer() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config = format!(
            "model_catalog_json = \"{}\"\nmodel_provider = \"custom\"",
            AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME
        );

        let rendered =
            prepare_codex_config_with_model_catalog(temp_dir.path(), None, &config).unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert!(doc.get("model_catalog_json").is_none());
        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
    }

    #[test]
    fn prepare_codex_config_with_empty_catalog_preserves_external_pointer() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config = "model_catalog_json = \"external-catalog.json\"\nmodel_provider = \"custom\"";

        let rendered =
            prepare_codex_config_with_model_catalog(temp_dir.path(), None, config).unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert_eq!(
            doc["model_catalog_json"].as_str(),
            Some("external-catalog.json")
        );
    }

    #[test]
    fn catalog_preview_follows_pointer_and_returns_file_text() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        let config_text =
            format!("model_provider = \"custom\"\nmodel_catalog_json = \"{AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME}\"\n");
        std::fs::write(&config_path, &config_text).unwrap();
        std::fs::write(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
            "{\"models\":[]}",
        )
        .unwrap();

        let preview = crate::host::async_runtime::block_on(read_codex_catalog_preview(
            &config_path,
            Some(&config_text),
        ));

        assert_eq!(preview.content.as_deref(), Some("{\"models\":[]}"));
        assert!(preview.pointer_active);
    }

    #[test]
    fn catalog_preview_resolves_subdirectory_and_absolute_pointers() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let root = temp_dir.path();
        std::fs::create_dir(root.join("catalogs")).unwrap();
        std::fs::write(root.join("catalogs").join("sub.json"), "{}").unwrap();
        let outside_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(outside_dir.path().join("outside.json"), "[]").unwrap();
        let config_path = root.join("config.toml");

        let relative_config = "model_catalog_json = \"catalogs/sub.json\"\n";
        let sub_preview = crate::host::async_runtime::block_on(read_codex_catalog_preview(
            &config_path,
            Some(relative_config),
        ));
        assert_eq!(sub_preview.content.as_deref(), Some("{}"));
        assert!(sub_preview.pointer_active);

        let absolute_pointer = outside_dir.path().join("outside.json");
        // Single-quoted TOML literal string: Windows absolute paths contain
        // backslashes that a basic string would treat as escapes.
        let absolute_config = format!("model_catalog_json = '{}'", absolute_pointer.display());
        let absolute_preview = crate::host::async_runtime::block_on(read_codex_catalog_preview(
            &config_path,
            Some(&absolute_config),
        ));
        assert_eq!(absolute_preview.content.as_deref(), Some("[]"));
        assert!(absolute_preview.pointer_active);
    }

    #[test]
    fn catalog_preview_falls_back_to_ai_toolbox_catalog_without_pointer() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        std::fs::write(
            temp_dir
                .path()
                .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME),
            "{\"models\":[{\"slug\":\"leftover\"}]}",
        )
        .unwrap();

        // A provider applied without model mappings removes the pointer but
        // keeps the file; the preview must still surface that leftover.
        let preview = crate::host::async_runtime::block_on(read_codex_catalog_preview(
            &config_path,
            Some("model_provider = \"custom\"\n"),
        ));

        assert_eq!(
            preview.content.as_deref(),
            Some("{\"models\":[{\"slug\":\"leftover\"}]}")
        );
        assert!(!preview.pointer_active);
    }

    #[test]
    fn catalog_preview_degrades_without_pointer_or_file() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");

        // No pointer and no leftover AI Toolbox file: nothing to show.
        let no_pointer = crate::host::async_runtime::block_on(read_codex_catalog_preview(
            &config_path,
            Some("model_provider = \"custom\"\n"),
        ));
        assert_eq!(no_pointer.content, None);
        assert!(!no_pointer.pointer_active);

        // Empty or non-string pointer values are not usable file names; they
        // fall into the same no-pointer fallback (still nothing on disk here).
        for config_text in [
            "model_catalog_json = \"\"\n",
            "model_catalog_json = [\"a.json\"]\n",
            "model_catalog_json = [\"unterminated",
        ] {
            let preview = crate::host::async_runtime::block_on(read_codex_catalog_preview(
                &config_path,
                Some(config_text),
            ));
            assert_eq!(preview.content, None, "config: {config_text}");
            assert!(!preview.pointer_active, "config: {config_text}");
        }

        // Dangling pointer: the pointer counts as active so the preview can
        // surface the missing file, but there is no content to show.
        let dangling_preview = crate::host::async_runtime::block_on(read_codex_catalog_preview(
            &config_path,
            Some("model_catalog_json = \"missing-catalog.json\"\n"),
        ));
        assert_eq!(dangling_preview.content, None);
        assert!(dangling_preview.pointer_active);
    }

    #[test]
    fn local_provider_meta_prefers_submitted_billing_meta() {
        let provider_input = CodexProviderInput {
            id: None,
            name: "Codex Gateway".to_string(),
            category: "custom".to_string(),
            settings_config: "{}".to_string(),
            source_provider_id: None,
            website_url: None,
            notes: None,
            icon: None,
            icon_color: None,
            sort_index: None,
            meta: Some(json!({
                "costMultiplier": "1.25",
                "pricingModelSource": "requested"
            })),
            is_disabled: None,
        };
        let base_meta = Some(json!({
            "costMultiplier": "0.75"
        }));

        assert_eq!(
            resolve_local_provider_meta(Some(&provider_input), base_meta),
            Some(json!({
                "costMultiplier": "1.25",
                "pricingModelSource": "requested"
            }))
        );
    }

    #[test]
    fn local_provider_meta_falls_back_to_base_meta() {
        let provider_input = CodexProviderInput {
            id: None,
            name: "Codex Gateway".to_string(),
            category: "custom".to_string(),
            settings_config: "{}".to_string(),
            source_provider_id: None,
            website_url: None,
            notes: None,
            icon: None,
            icon_color: None,
            sort_index: None,
            meta: None,
            is_disabled: None,
        };
        let base_meta = Some(json!({
            "costMultiplier": "0.75",
            "pricingModelSource": "upstream"
        }));

        assert_eq!(
            resolve_local_provider_meta(Some(&provider_input), base_meta.clone()),
            base_meta
        );
    }

    #[test]
    fn build_written_codex_config_toml_replaces_old_managed_fields_but_keeps_plugins_and_mcp() {
        let existing = r#"
#:schema none
model_provider = "old"
approval_policy = "never"

[model_providers.old]
name = "old-provider"

[features]
plugins = true

[plugins."demo@local"]
enabled = true

[mcp_servers.test]
command = "uvx"
"#;

        let previous_managed = r#"
model_provider = "old"
approval_policy = "never"

[model_providers.old]
name = "old-provider"
"#;

        let next_managed = r#"
model_provider = "custom"
sandbox_mode = "danger-full-access"

[model_providers.custom]
name = "new-provider"
"#;

        let rendered =
            build_written_codex_config_toml(existing, Some(previous_managed), next_managed, false)
                .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
        assert_eq!(doc["sandbox_mode"].as_str(), Some("danger-full-access"));
        assert!(doc.get("approval_policy").is_none());
        assert!(doc["model_providers"].get("old").is_none());
        assert_eq!(
            doc["model_providers"]["custom"]["name"].as_str(),
            Some("new-provider")
        );
        assert_eq!(doc["features"]["plugins"].as_bool(), Some(true));
        assert_eq!(
            doc["plugins"]["demo@local"]["enabled"].as_bool(),
            Some(true)
        );
        assert_eq!(doc["mcp_servers"]["test"]["command"].as_str(), Some("uvx"));
    }

    /// `[projects]` is Codex's trust map: a rewrite may neither drop the user's
    /// entries nor project a new one (issue #400 cleans them on request instead).
    #[test]
    fn build_written_codex_config_toml_keeps_project_trust_entries() {
        let existing = r#"
[projects.'c:\users\me\documents\codex\2026-08-31\new-chat']
trust_level = "trusted"

[model_providers.old]
name = "old-provider"
"#;

        // A managed snapshot that happens to carry the table (e.g. the user
        // pasted a whole config.toml into the common config) must not let the
        // diff delete a live trust entry.
        let previous_managed = r#"
[projects.'c:\users\me\documents\codex\2026-08-31\new-chat']
trust_level = "trusted"

[model_providers.old]
name = "old-provider"
"#;

        let next_managed = r#"
model_provider = "custom"

[projects."/tmp/not-ours"]
trust_level = "trusted"

[model_providers.custom]
name = "new-provider"
"#;

        let rendered =
            build_written_codex_config_toml(existing, Some(previous_managed), next_managed, false)
                .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert!(doc["model_providers"].get("old").is_none());
        assert_eq!(
            doc["projects"][r"c:\users\me\documents\codex\2026-08-31\new-chat"]["trust_level"]
                .as_str(),
            Some("trusted")
        );
        assert!(doc["projects"].get("/tmp/not-ours").is_none());
    }

    #[test]
    fn build_written_codex_config_toml_manages_common_features_but_keeps_plugin_feature() {
        let existing = r#"
[features]
plugins = true
test_generation = true
runtime_only = true
"#;

        let previous_managed = r#"
[features]
plugins = false
test_generation = true
old_common_feature = true
"#;

        let next_managed = r#"
[features]
plugins = false
test_generation = false
image_generation = false
"#;

        let rendered =
            build_written_codex_config_toml(existing, Some(previous_managed), next_managed, false)
                .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert_eq!(doc["features"]["plugins"].as_bool(), Some(true));
        assert_eq!(doc["features"]["test_generation"].as_bool(), Some(false));
        assert_eq!(doc["features"]["image_generation"].as_bool(), Some(false));
        assert_eq!(doc["features"]["runtime_only"].as_bool(), Some(true));
        assert!(doc["features"].get("old_common_feature").is_none());
    }

    #[test]
    fn build_written_codex_config_toml_keeps_existing_runtime_sections_without_previous_snapshot() {
        let existing = r#"
[features]
plugins = true

[plugins."demo@local"]
enabled = false
"#;

        let next_managed = r#"
model_provider = "custom"
"#;

        let rendered =
            build_written_codex_config_toml(existing, None, next_managed, false).unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
        assert_eq!(doc["features"]["plugins"].as_bool(), Some(true));
        assert_eq!(
            doc["plugins"]["demo@local"]["enabled"].as_bool(),
            Some(false)
        );
    }

    #[test]
    fn project_codex_auth_to_runtime_config_writes_provider_scoped_bearer_token() {
        let managed_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
"#;
        let managed_auth = json!({
            "OPENAI_API_KEY": "sk-third-party"
        });

        let projected =
            project_codex_auth_to_runtime_config(managed_config, &managed_auth, true, "custom")
                .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();

        assert_eq!(
            doc["model_providers"]["custom"]["experimental_bearer_token"].as_str(),
            Some("sk-third-party")
        );
        assert!(doc.get("experimental_bearer_token").is_none());
    }

    #[test]
    fn project_codex_auth_to_runtime_config_rejects_missing_provider_table() {
        let managed_config = r#"
model = "gpt-5.4"
"#;
        let managed_auth = json!({
            "OPENAI_API_KEY": "sk-third-party"
        });

        let error =
            project_codex_auth_to_runtime_config(managed_config, &managed_auth, true, "custom")
                .unwrap_err();

        assert!(
            error.contains("config.toml has no active model_provider"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn project_codex_auth_keep_activates_requires_openai_auth_when_managed_toml_lacks_it() {
        // issue #394: a relay that authenticates with the ChatGPT OAuth token in
        // auth.json carries no managed API key, so the automatic rule classified
        // it as keyless and stripped the flag with no way to opt back in.
        // `keep` must actively WRITE it — "don't strip" would be a silent no-op
        // here, because issue #353's users had hand-deleted exactly this line.
        let managed_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "AICodeMirror"
base_url = "https://api.example.com/api/codex/backend-api/codex"
wire_api = "responses"
"#;
        let managed_auth = json!({});

        let projected = project_codex_auth_to_runtime_config_with_mode(
            managed_config,
            &managed_auth,
            false,
            "custom",
            RequiresOpenaiAuthMode::Keep,
            false,
        )
        .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();

        assert_eq!(
            doc["model_providers"]["custom"]["requires_openai_auth"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn project_codex_auth_keep_is_a_noop_without_provider_table() {
        // `keep` must not reject a config it cannot write to. An official
        // provider's stored config routinely has no `model_provider`, and that
        // shape applies successfully today — Codex then falls back to its
        // built-in `openai` provider, which already requires OpenAI auth, so the
        // user's intent holds without our help.
        let managed_config = r#"
model = "gpt-5.4"
"#;
        let managed_auth = json!({});

        let projected = project_codex_auth_to_runtime_config_with_mode(
            managed_config,
            &managed_auth,
            false,
            "custom",
            RequiresOpenaiAuthMode::Keep,
            false,
        )
        .unwrap();

        assert_eq!(projected, managed_config);
    }

    #[test]
    fn project_codex_auth_strip_mode_removes_requires_openai_auth_for_keyed_custom_provider() {
        // The case proving the override is not a re-spelling of `auto`: with a
        // managed key and preserve=false the automatic rule KEEPS the flag
        // (mirrors `codex login --with-api-key`), and `strip` must still remove it.
        let managed_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
requires_openai_auth = true
"#;
        let managed_auth = json!({ "OPENAI_API_KEY": "sk-third-party" });

        let projected = project_codex_auth_to_runtime_config_with_mode(
            managed_config,
            &managed_auth,
            false,
            "custom",
            RequiresOpenaiAuthMode::Strip,
            false,
        )
        .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();

        assert!(doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table")
            .get("requires_openai_auth")
            .is_none());
    }

    #[test]
    fn requires_openai_auth_mode_keep_beats_preserve_official_auth() {
        // Issue #394: the two managed auth fields are complementary in Codex —
        // `experimental_bearer_token` selects the credential while
        // `requires_openai_auth` only declares the provider first-party-account
        // backed. `provider_uses_first_party_auth_path` requires
        // `experimental_bearer_token.is_none()`, so the relay key still wins as
        // the credential and there is no cc-switch#7211 401. An explicit `keep`
        // therefore has to be able to produce both fields at once; the preserve
        // switch (which only owns the credential projection) no longer overrides
        // it. The automatic rule keeps the conservative behaviour — see
        // `project_codex_auth_strips_requires_openai_auth_when_projecting_bearer_token`.
        let managed_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
requires_openai_auth = true
"#;
        let managed_auth = json!({ "OPENAI_API_KEY": "sk-third-party" });

        let projected = project_codex_auth_to_runtime_config_with_mode(
            managed_config,
            &managed_auth,
            true,
            "custom",
            RequiresOpenaiAuthMode::Keep,
            false,
        )
        .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();

        let table = doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table");
        assert_eq!(
            table
                .get("requires_openai_auth")
                .and_then(|item| item.as_bool()),
            Some(true)
        );
        assert_eq!(
            table
                .get("experimental_bearer_token")
                .and_then(|item| item.as_str()),
            Some("sk-third-party")
        );
    }

    #[test]
    fn requires_openai_auth_mode_keep_with_preserve_writes_both_auth_fields() {
        // Issue #394 reporter scenario, through the real pipeline: a relay that
        // accepts the OpenAI auth token, with "keep official login when
        // switching" ON and mode=keep. Both managed auth fields must land on
        // disk — the bearer token supplies the credential while the flag
        // enables the account-gated features (/fast, voice). Selecting `auto`
        // afterwards must drop the flag again while keeping the bearer token.
        let keyed_provider_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
"#;
        let managed_auth = json!({ "OPENAI_API_KEY": "sk-third-party" });
        let project = |preserve, mode| {
            project_codex_auth_to_runtime_config_with_mode(
                keyed_provider_config,
                &managed_auth,
                preserve,
                "custom",
                mode,
                false,
            )
            .unwrap()
        };

        // What the last apply wrote: auto + preserve=false on a keyed provider
        // keeps the flag (mirrors `codex login --with-api-key`), no bearer token.
        let previous = project(false, RequiresOpenaiAuthMode::Auto);
        let doc: DocumentMut = previous.parse().unwrap();
        let table = doc["model_providers"]["custom"].as_table_like().unwrap();
        assert_eq!(
            table
                .get("requires_openai_auth")
                .and_then(|item| item.as_bool()),
            Some(true)
        );
        assert!(table.get("experimental_bearer_token").is_none());

        // Flip preserve on and pick `keep`: both fields, explicitly.
        let next_keep = project(true, RequiresOpenaiAuthMode::Keep);
        let written =
            build_written_codex_config_toml(&previous, Some(&previous), &next_keep, false).unwrap();
        let doc: DocumentMut = written.parse().unwrap();
        let table = doc["model_providers"]["custom"].as_table_like().unwrap();
        assert_eq!(
            table
                .get("requires_openai_auth")
                .and_then(|item| item.as_bool()),
            Some(true),
            "an explicit keep must survive the preserve switch"
        );
        assert_eq!(
            table
                .get("experimental_bearer_token")
                .and_then(|item| item.as_str()),
            Some("sk-third-party"),
            "the bearer token must still be the credential"
        );

        // Back to `auto`: preserve owns the auth mechanism again, so the flag
        // goes away without touching the bearer token.
        let next_auto = project(true, RequiresOpenaiAuthMode::Auto);
        let written =
            build_written_codex_config_toml(&written, Some(&next_keep), &next_auto, false).unwrap();
        let doc: DocumentMut = written.parse().unwrap();
        let table = doc["model_providers"]["custom"].as_table_like().unwrap();
        assert!(
            table.get("requires_openai_auth").is_none(),
            "auto + preserve must strip the flag again"
        );
        assert_eq!(
            table
                .get("experimental_bearer_token")
                .and_then(|item| item.as_str()),
            Some("sk-third-party")
        );
    }

    #[test]
    fn codex_requires_openai_auth_mode_normalization_drops_auto_and_unknown() {
        for value in [Some("KEEP"), Some("auto"), Some(""), Some("nonsense"), None] {
            assert_eq!(
                normalize_codex_requires_openai_auth_mode(value.map(Value::from).as_ref()),
                RequiresOpenaiAuthMode::Auto,
                "unexpected mode for {value:?}"
            );
        }
        assert_eq!(
            normalize_codex_requires_openai_auth_mode(Some(&Value::from("keep"))),
            RequiresOpenaiAuthMode::Keep
        );
        assert_eq!(
            normalize_codex_requires_openai_auth_mode(Some(&Value::from("strip"))),
            RequiresOpenaiAuthMode::Strip
        );
    }

    #[test]
    fn resolve_codex_requires_openai_auth_mode_prefers_camel_case_over_snake_case() {
        assert_eq!(
            resolve_codex_requires_openai_auth_mode(
                json!({
                    "requiresOpenaiAuthMode": "strip",
                    "requires_openai_auth_mode": "keep",
                })
                .as_object()
                .expect("settings object")
            ),
            RequiresOpenaiAuthMode::Strip
        );
        assert_eq!(
            resolve_codex_requires_openai_auth_mode(
                json!({ "requires_openai_auth_mode": "keep" })
                    .as_object()
                    .expect("settings object")
            ),
            RequiresOpenaiAuthMode::Keep
        );
    }

    #[test]
    fn project_codex_auth_strips_requires_openai_auth_for_keyless_custom_provider() {
        // issue #353: a custom provider with no managed API key must not keep
        // `requires_openai_auth = true`, otherwise Codex aborts with
        // "Missing environment variable: OPENAI_API_KEY" when auth.json and the
        // env var are both empty. Gateway/relay providers (ccNexus, AxonHub)
        // leave this flag unset and let the upstream manage auth; we do the same.
        let managed_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
requires_openai_auth = true
"#;
        let managed_auth = json!({});

        let projected =
            project_codex_auth_to_runtime_config(managed_config, &managed_auth, false, "custom")
                .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();

        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
        assert!(doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table")
            .get("requires_openai_auth")
            .is_none());
    }

    #[test]
    fn project_codex_auth_keeps_requires_openai_auth_for_custom_provider_with_key() {
        // A custom provider WITH a managed API key keeps requires_openai_auth so
        // Codex reads the credential from auth.json (mirrors `codex login
        // --with-api-key`). preserve=false leaves the key in auth.json, not in
        // config.toml, so no experimental_bearer_token is written.
        let managed_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
requires_openai_auth = true
"#;
        let managed_auth = json!({ "OPENAI_API_KEY": "sk-third-party" });

        let projected =
            project_codex_auth_to_runtime_config(managed_config, &managed_auth, false, "custom")
                .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();

        assert_eq!(
            doc["model_providers"]["custom"]["requires_openai_auth"].as_bool(),
            Some(true)
        );
        assert!(doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table")
            .get("experimental_bearer_token")
            .is_none());
    }

    #[test]
    fn project_codex_auth_keeps_requires_openai_auth_for_official_provider_without_key() {
        // Official providers may rely on ChatGPT OAuth tokens in auth.json, so
        // requires_openai_auth must survive even when no managed API key is set.
        let managed_config = r#"
model_provider = "openai"

[model_providers.openai]
name = "OpenAI"
wire_api = "responses"
requires_openai_auth = true
"#;
        let managed_auth = json!({});

        let projected =
            project_codex_auth_to_runtime_config(managed_config, &managed_auth, false, "official")
                .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();

        assert_eq!(
            doc["model_providers"]["openai"]["requires_openai_auth"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn project_codex_auth_strips_requires_openai_auth_when_projecting_bearer_token() {
        // cc-switch#7211: for a third-party provider authenticating via
        // experimental_bearer_token (preserve=true), keeping
        // requires_openai_auth = true makes Codex send auth.json credentials
        // instead of the provider bearer token, causing 401. The bearer token
        // is the intended credential, so drop requires_openai_auth.
        let managed_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
requires_openai_auth = true
"#;
        let managed_auth = json!({ "OPENAI_API_KEY": "sk-third-party" });

        let projected =
            project_codex_auth_to_runtime_config(managed_config, &managed_auth, true, "custom")
                .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();

        assert_eq!(
            doc["model_providers"]["custom"]["experimental_bearer_token"].as_str(),
            Some("sk-third-party")
        );
        assert!(doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table")
            .get("requires_openai_auth")
            .is_none());
    }

    #[test]
    fn build_written_codex_config_toml_removes_previous_generated_bearer_token() {
        let existing = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
experimental_bearer_token = "sk-old"
"#;
        let previous_managed = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
experimental_bearer_token = "sk-old"
"#;
        let next_managed = r#"
model = "gpt-5.4"
"#;

        let rendered =
            build_written_codex_config_toml(existing, Some(previous_managed), next_managed, false)
                .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert_eq!(doc["model"].as_str(), Some("gpt-5.4"));
        assert!(doc.get("model_provider").is_none());
        assert!(doc.get("model_providers").is_none());
    }

    #[test]
    fn build_written_codex_config_toml_clears_requires_openai_auth_without_previous_snapshot() {
        // issue #394 regression: `remove_managed_toml_fields` only deletes keys
        // that `previous_managed` actually contains, so a stale flag survives
        // whenever the snapshot was projected under a different rule than the
        // apply that wrote the file. Flipping `codex_preserve_official_auth_on_switch`
        // does exactly that — it re-projects `previous` with the NEW flag. The
        // projection owns the auth fields outright now, so the written file must
        // not keep either of them.
        let existing = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
requires_openai_auth = true
"#;
        // What the next apply's rule produces, and therefore what `previous` looks
        // like once it is re-projected under the new setting.
        let previous_managed = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
"#;

        let rendered = build_written_codex_config_toml(
            existing,
            Some(previous_managed),
            previous_managed,
            false,
        )
        .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
        assert!(doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table")
            .get("requires_openai_auth")
            .is_none());
    }

    #[test]
    fn project_codex_auth_strips_provider_env_key_when_credential_is_managed() {
        // issue #401: Codex resolves a provider `env_key` before every credential
        // the projection writes (`bearer_auth_for_provider` →
        // `provider.api_key()?`), so a leftover line makes Codex abort with
        // "Missing environment variable: `OPENAI_API_KEY`" while the managed key
        // sits unused in `auth.json`. Once we own the credential, the line is
        // ours to drop — that is the manual deletion users had to repeat.
        let config = r#"
model = "gpt-5.6-sol"
model_provider = "custom"

[model_providers.custom]
name = "custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
env_key = "OPENAI_API_KEY"
"#;
        let auth = json!({ "OPENAI_API_KEY": "sk-managed" });

        let projected =
            project_codex_auth_to_runtime_config(config, &auth, false, "custom").unwrap();
        let doc: DocumentMut = projected.parse().unwrap();
        let provider = doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table");

        assert!(provider.get("env_key").is_none());
        assert_eq!(
            provider
                .get("requires_openai_auth")
                .and_then(|item| item.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn project_codex_auth_strips_provider_env_key_with_preserve_bearer_token() {
        // Login preservation projects the managed key into the provider bearer
        // token; `env_key` still outranks it, so the same rule must apply.
        let config = r#"
model_provider = "custom"

[model_providers.custom]
name = "custom"
base_url = "https://api.example.com/v1"
env_key = "OPENAI_API_KEY"
"#;
        let auth = json!({ "OPENAI_API_KEY": "sk-managed" });

        let projected =
            project_codex_auth_to_runtime_config(config, &auth, true, "custom").unwrap();
        let doc: DocumentMut = projected.parse().unwrap();
        let provider = doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table");

        assert!(provider.get("env_key").is_none());
        assert_eq!(
            provider
                .get("experimental_bearer_token")
                .and_then(|item| item.as_str()),
            Some("sk-managed")
        );
    }

    #[test]
    fn project_codex_auth_strips_provider_env_key_for_official_provider() {
        // Official providers resolve their credential from the `auth.json` login
        // the projection maintains, so an `env_key` would override it the same way.
        let config = r#"
model = "gpt-5.6-sol"
model_provider = "custom"

[model_providers.custom]
name = "custom"
base_url = "https://api.example.com/v1"
env_key = "OPENAI_API_KEY"
"#;

        let projected =
            project_codex_auth_to_runtime_config(config, &json!({}), false, "official").unwrap();
        let doc: DocumentMut = projected.parse().unwrap();
        let provider = doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table");

        assert!(provider.get("env_key").is_none());
        assert_eq!(
            provider
                .get("requires_openai_auth")
                .and_then(|item| item.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn project_codex_auth_keeps_provider_env_key_for_keyless_provider() {
        // No managed key means the provider owns its credential path: naming an
        // environment variable is deliberate indirection (issue #330), not a stale
        // line, so it must survive.
        let config = r#"
model_provider = "custom"

[model_providers.custom]
name = "custom"
base_url = "https://api.example.com/v1"
env_key = "MY_RELAY_KEY"
"#;

        let projected =
            project_codex_auth_to_runtime_config(config, &json!({}), false, "custom").unwrap();
        let doc: DocumentMut = projected.parse().unwrap();
        let provider = doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table");

        assert_eq!(
            provider.get("env_key").and_then(|item| item.as_str()),
            Some("MY_RELAY_KEY")
        );
        assert!(provider.get("requires_openai_auth").is_none());
    }

    #[test]
    fn build_written_codex_config_toml_clears_stale_env_key_only_when_credential_is_managed() {
        // issue #401: a line that only exists on disk (hand-added, or written by an
        // older version) survives the managed diff, so the live file needs its own
        // clear — and it must stay put for a provider whose credential is not ours.
        let existing = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
env_key = "OPENAI_API_KEY"
"#;
        let keyed_projection = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
requires_openai_auth = true
"#;
        let keyless_projection = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
"#;

        let rendered = build_written_codex_config_toml(existing, None, keyed_projection, true)
            .expect("managed credential config");
        let doc: DocumentMut = rendered.parse().unwrap();
        let provider = doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table");
        assert!(provider.get("env_key").is_none());
        assert_eq!(
            provider
                .get("requires_openai_auth")
                .and_then(|item| item.as_bool()),
            Some(true)
        );

        let rendered = build_written_codex_config_toml(existing, None, keyless_projection, false)
            .expect("keyless config");
        let doc: DocumentMut = rendered.parse().unwrap();
        let provider = doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table");
        assert_eq!(
            provider.get("env_key").and_then(|item| item.as_str()),
            Some("OPENAI_API_KEY")
        );
    }

    #[test]
    fn requires_openai_auth_mode_change_round_trips_through_managed_diff() {
        // issue #394: switching a provider from auto to keep must add the line,
        // and switching back must remove it — using the real pipeline shape where
        // `previous` comes from the OLD provider row rather than being
        // re-projected under the new rule.
        let keyless_provider_config = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
"#;
        let managed_auth = json!({});
        let project = |mode| {
            project_codex_auth_to_runtime_config_with_mode(
                keyless_provider_config,
                &managed_auth,
                false,
                "custom",
                mode,
                false,
            )
            .unwrap()
        };

        // `auto` on a keyless provider strips (issue #353), so this is what the
        // last apply actually wrote to disk.
        let auto_projection = project(RequiresOpenaiAuthMode::Auto);
        let keep_projection = project(RequiresOpenaiAuthMode::Keep);

        let after_keep = build_written_codex_config_toml(
            &auto_projection,
            Some(&auto_projection),
            &keep_projection,
            false,
        )
        .unwrap();
        let doc: DocumentMut = after_keep.parse().unwrap();
        assert_eq!(
            doc["model_providers"]["custom"]["requires_openai_auth"].as_bool(),
            Some(true),
            "auto -> keep must add the line"
        );

        // Switching back: `previous` is the keep projection, i.e. what is on disk.
        let back_to_auto = build_written_codex_config_toml(
            &after_keep,
            Some(&keep_projection),
            &auto_projection,
            false,
        )
        .unwrap();
        let doc: DocumentMut = back_to_auto.parse().unwrap();
        assert!(
            doc["model_providers"]["custom"]
                .as_table_like()
                .expect("custom provider table")
                .get("requires_openai_auth")
                .is_none(),
            "keep -> auto must remove the line"
        );
    }

    #[test]
    fn model_discovery_storage_normalizes_flag_and_retains_catalog() {
        let custom_settings = json!({
            "auth": { "OPENAI_API_KEY": "sk-test" },
            "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://relay.example/v1\"\n",
            "modelCatalog": { "models": [{ "model": "m1", "displayName": "M1" }] },
            "modelDiscoveryEnabled": true
        });
        let stored = extract_provider_settings_for_storage(&custom_settings, None).unwrap();
        assert_eq!(stored["modelDiscoveryEnabled"], Value::Bool(true));
        assert!(stored.get("model_discovery_enabled").is_none());
        assert_eq!(stored["modelCatalog"]["models"][0]["model"], "m1");

        let snake_settings = json!({
            "auth": { "OPENAI_API_KEY": "sk-test" },
            "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://relay.example/v1\"\n",
            "model_discovery_enabled": true
        });
        let stored_snake = extract_provider_settings_for_storage(&snake_settings, None).unwrap();
        assert_eq!(stored_snake["modelDiscoveryEnabled"], Value::Bool(true));
        assert!(stored_snake.get("model_discovery_enabled").is_none());

        let disabled_settings = json!({
            "auth": { "OPENAI_API_KEY": "sk-test" },
            "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://relay.example/v1\"\n",
            "modelDiscoveryEnabled": false,
            "model_discovery_enabled": true
        });
        let stored_disabled =
            extract_provider_settings_for_storage(&disabled_settings, None).unwrap();
        assert!(stored_disabled.get("modelDiscoveryEnabled").is_none());

        let official_settings = json!({
            "auth": {},
            "config": "model = \"gpt-5.4\"\n",
            "modelDiscoveryEnabled": true
        });
        let stored_official =
            extract_provider_settings_for_storage(&official_settings, None).unwrap();
        assert!(stored_official.get("modelDiscoveryEnabled").is_none());
    }

    #[test]
    fn model_discovery_projection_sets_feature_and_derives_catalog_url() {
        let config_with_loopback_base = r#"
model_provider = "custom"

[features]
some_flag = true

[model_providers.custom]
name = "Custom"
base_url = "http://localhost:8080/v1"
wire_api = "responses"
"#;
        let managed_auth = json!({ "OPENAI_API_KEY": "sk-test" });
        let projected = project_codex_auth_to_runtime_config_with_mode(
            config_with_loopback_base,
            &managed_auth,
            false,
            "custom",
            RequiresOpenaiAuthMode::Auto,
            true,
        )
        .unwrap();
        let doc: DocumentMut = projected.parse().unwrap();
        assert_eq!(
            doc["features"]["api_key_model_discovery"].as_bool(),
            Some(true)
        );
        assert_eq!(doc["features"]["some_flag"].as_bool(), Some(true));
        assert_eq!(
            doc["model_providers"]["custom"]["model_catalog_url"].as_str(),
            Some("http://localhost:8080/v1/models")
        );

        // Standard https without query: keep Codex's built-in discovery URL.
        let https_config = r#"
model_provider = "custom"

[model_providers.custom]
base_url = "https://relay.example/v1"
"#;
        let projected_https = project_codex_auth_to_runtime_config_with_mode(
            https_config,
            &managed_auth,
            false,
            "custom",
            RequiresOpenaiAuthMode::Auto,
            true,
        )
        .unwrap();
        let doc_https: DocumentMut = projected_https.parse().unwrap();
        assert!(
            doc_https["model_providers"]["custom"]
                .as_table_like()
                .unwrap()
                .get("model_catalog_url")
                .is_none()
        );

        // Query string is stripped from the derived same-origin URL.
        let query_config = r#"
model_provider = "custom"

[model_providers.custom]
base_url = "https://relay.example/v1?api-version=2025-01-01"
"#;
        let projected_query = project_codex_auth_to_runtime_config_with_mode(
            query_config,
            &managed_auth,
            false,
            "custom",
            RequiresOpenaiAuthMode::Auto,
            true,
        )
        .unwrap();
        let doc_query: DocumentMut = projected_query.parse().unwrap();
        assert_eq!(
            doc_query["model_providers"]["custom"]["model_catalog_url"].as_str(),
            Some("https://relay.example/v1/models")
        );

        // Explicit user-written URL always wins.
        let explicit_config = r#"
model_provider = "custom"

[model_providers.custom]
base_url = "http://127.0.0.1:8080/v1"
model_catalog_url = "https://explicit.example/catalog"
"#;
        let projected_explicit = project_codex_auth_to_runtime_config_with_mode(
            explicit_config,
            &managed_auth,
            false,
            "custom",
            RequiresOpenaiAuthMode::Auto,
            true,
        )
        .unwrap();
        let doc_explicit: DocumentMut = projected_explicit.parse().unwrap();
        assert_eq!(
            doc_explicit["model_providers"]["custom"]["model_catalog_url"].as_str(),
            Some("https://explicit.example/catalog")
        );

        // Official providers ignore the opt-in.
        let projected_official = project_codex_auth_to_runtime_config_with_mode(
            config_with_loopback_base,
            &managed_auth,
            false,
            "official",
            RequiresOpenaiAuthMode::Auto,
            true,
        )
        .unwrap();
        let doc_official: DocumentMut = projected_official.parse().unwrap();
        assert!(doc_official["features"]
            .as_table_like()
            .unwrap()
            .get("api_key_model_discovery")
            .is_none());
        assert!(doc_official["model_providers"]["custom"]
            .as_table_like()
            .unwrap()
            .get("model_catalog_url")
            .is_none());

        assert_eq!(
            derive_codex_model_catalog_url("http://[::1]:9000/api/v1/").as_deref(),
            Some("http://[::1]:9000/api/v1/models")
        );
        assert_eq!(
            derive_codex_model_catalog_url("https://api.example.com/v1"),
            None
        );
    }

    #[test]
    fn model_discovery_projection_round_trips_through_managed_diff() {
        let base_config = r#"
model_provider = "custom"

[features]
some_flag = true

[model_providers.custom]
name = "Custom"
base_url = "http://127.0.0.1:37123/v1"
wire_api = "responses"
"#;
        let managed_auth = json!({ "OPENAI_API_KEY": "sk-test" });
        let project = |enabled| {
            project_codex_auth_to_runtime_config_with_mode(
                base_config,
                &managed_auth,
                false,
                "custom",
                RequiresOpenaiAuthMode::Auto,
                enabled,
            )
            .unwrap()
        };

        let previous_managed = project(true);
        let next_managed = project(false);

        // Simulate the live file containing runtime-owned plugins alongside
        // the projection-owned discovery keys.
        let mut live_doc: DocumentMut = previous_managed.parse().unwrap();
        live_doc["features"]["plugins"] = toml_edit::value(true);
        let live_toml = live_doc.to_string();

        let rendered = build_written_codex_config_toml(
            &live_toml,
            Some(&previous_managed),
            &next_managed,
            true,
        )
        .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();
        assert!(doc["features"]
            .as_table_like()
            .unwrap()
            .get("api_key_model_discovery")
            .is_none());
        assert_eq!(doc["features"]["plugins"].as_bool(), Some(true));
        assert!(doc["model_providers"]["custom"]
            .as_table_like()
            .unwrap()
            .get("model_catalog_url")
            .is_none());
    }

    #[test]
    fn model_discovery_prepare_skips_static_catalog_and_keeps_external_pointer() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "modelCatalog": {
                "models": [{ "model": "vendor-model", "displayName": "Vendor Model" }]
            },
            "modelDiscoveryEnabled": true
        });

        let rendered = prepare_codex_config_with_model_catalog_for_profile(
            temp_dir.path(),
            Some(&settings),
            "model_catalog_json = \"ai-toolbox-codex-model-catalog.json\"\n",
            CodexCatalogToolProfile::Full,
        )
        .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();
        assert!(doc.get("model_catalog_json").is_none());
        assert!(!temp_dir
            .path()
            .join(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME)
            .exists());

        let rendered_external = prepare_codex_config_with_model_catalog_for_profile(
            temp_dir.path(),
            Some(&settings),
            "model_catalog_json = \"/custom/catalog.json\"\n",
            CodexCatalogToolProfile::Full,
        )
        .unwrap();
        let doc_external: DocumentMut = rendered_external.parse().unwrap();
        assert_eq!(
            doc_external["model_catalog_json"].as_str(),
            Some("/custom/catalog.json")
        );
    }

    #[test]
    fn build_written_codex_config_toml_drops_stale_requires_openai_auth_on_switch() {
        // issue #353 regression: switching from a custom provider that kept
        // requires_openai_auth=true (key in auth.json, preserve=false) to a
        // keyless custom provider (requires_openai_auth stripped) must remove
        // the stale flag from disk via the previous_managed diff — otherwise
        // Codex keeps demanding OPENAI_API_KEY after the switch.
        let previous_managed = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
requires_openai_auth = true
"#;
        let next_managed = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
wire_api = "responses"
"#;

        let rendered = build_written_codex_config_toml(
            previous_managed,
            Some(previous_managed),
            next_managed,
            false,
        )
        .unwrap();
        let doc: DocumentMut = rendered.parse().unwrap();

        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
        assert!(doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table")
            .get("requires_openai_auth")
            .is_none());
    }

    #[test]
    fn merge_codex_auth_json_removes_managed_api_key_but_keeps_runtime_oauth_fields() {
        let existing_auth = json!({
            "OPENAI_API_KEY": "sk-old",
            "auth_mode": "chatgpt",
            "last_refresh": "2026-04-10T00:00:00Z",
            "tokens": {
                "access_token": "access-token",
                "account_id": "account-id"
            }
        });
        let managed_auth = json!({});

        let merged_auth = merge_codex_auth_json(&existing_auth, &managed_auth);

        assert_eq!(merged_auth.get("OPENAI_API_KEY"), None);
        assert_eq!(
            merged_auth
                .get("auth_mode")
                .and_then(|value| value.as_str()),
            Some("chatgpt")
        );
        assert_eq!(
            merged_auth
                .pointer("/tokens/access_token")
                .and_then(|value| value.as_str()),
            Some("access-token")
        );
        assert_eq!(
            merged_auth
                .pointer("/tokens/account_id")
                .and_then(|value| value.as_str()),
            Some("account-id")
        );
    }

    #[test]
    fn merge_codex_auth_json_api_key_mode_keeps_chatgpt_runtime_fields_for_restore() {
        let existing_auth = json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": "sk-old",
            "last_refresh": "2026-04-10T00:00:00Z",
            "tokens": {
                "access_token": "access-token",
                "refresh_token": "refresh-token",
                "account_id": "account-id"
            },
            "agent_identity": {
                "workspace_id": "workspace-id"
            }
        });
        let managed_auth = json!({
            "OPENAI_API_KEY": "sk-new"
        });

        let merged_auth = merge_codex_auth_json(&existing_auth, &managed_auth);

        assert_eq!(
            merged_auth
                .get("OPENAI_API_KEY")
                .and_then(|value| value.as_str()),
            Some("sk-new")
        );
        assert_eq!(
            merged_auth
                .get("auth_mode")
                .and_then(|value| value.as_str()),
            Some("apikey")
        );
        assert_eq!(
            merged_auth
                .pointer("/tokens/access_token")
                .and_then(|value| value.as_str()),
            Some("access-token")
        );
        assert_eq!(
            merged_auth
                .pointer("/tokens/refresh_token")
                .and_then(|value| value.as_str()),
            Some("refresh-token")
        );
        assert_eq!(
            merged_auth
                .get("last_refresh")
                .and_then(|value| value.as_str()),
            Some("2026-04-10T00:00:00Z")
        );
        assert!(merged_auth.get("agent_identity").is_some());
    }

    #[test]
    fn merge_codex_auth_json_official_mode_removes_api_key_without_dropping_chatgpt_tokens() {
        let existing_auth = json!({
            "auth_mode": "apikey",
            "OPENAI_API_KEY": "sk-old",
            "last_refresh": "2026-04-10T00:00:00Z",
            "tokens": {
                "access_token": "access-token",
                "refresh_token": "refresh-token",
                "account_id": "account-id"
            }
        });

        let merged_auth = merge_codex_auth_json(&existing_auth, &json!({}));

        assert!(merged_auth.get("OPENAI_API_KEY").is_none());
        assert_eq!(
            merged_auth
                .get("auth_mode")
                .and_then(|value| value.as_str()),
            Some("chatgpt")
        );
        assert_eq!(
            merged_auth
                .pointer("/tokens/access_token")
                .and_then(|value| value.as_str()),
            Some("access-token")
        );
        assert_eq!(
            merged_auth
                .pointer("/tokens/refresh_token")
                .and_then(|value| value.as_str()),
            Some("refresh-token")
        );
    }

    #[test]
    fn infer_codex_provider_category_from_settings_detects_official_mode() {
        let provider_settings = json!({
            "auth": {
                "auth_mode": "chatgpt",
                "tokens": {
                    "access_token": "access-token"
                }
            },
            "config": r#"
model = "gpt-5.4"
model_reasoning_effort = "high"
"#
        });

        assert_eq!(
            infer_codex_provider_category_from_settings(&provider_settings),
            "official"
        );
    }

    #[test]
    fn strip_codex_common_config_from_toml_preserves_runtime_owned_sections() {
        let config_toml = r#"
model_provider = "custom"
approval_policy = "never"
notify = ["C:/tools/notify.exe"]

[projects."C:\\Users\\me\\project"]
trust_level = "trusted"

[hooks.state]
"C:\\Users\\me\\.codex\\hooks.json:stop:0:0" = true

[model_providers.custom]
name = "OpenAI"
base_url = "https://api.example.com"

[features]
plugins = true
test_generation = false
runtime_owned = true

[plugins.demo]
enabled = true

[mcp_servers.local]
command = "uvx"
"#;
        let common_toml = r#"
approval_policy = "never"

[features]
plugins = false
test_generation = true

[plugins.demo]
enabled = false

[hooks.state]
"C:\\Users\\me\\.codex\\hooks.json:stop:0:0" = false
"#;

        let stripped = strip_codex_common_config_from_toml(config_toml, common_toml)
            .expect("strip should succeed");
        let doc: DocumentMut = stripped.parse().expect("parse stripped config");

        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
        assert_eq!(
            doc["model_providers"]["custom"]["base_url"].as_str(),
            Some("https://api.example.com")
        );
        assert_eq!(doc["features"]["plugins"].as_bool(), Some(true));
        assert_eq!(doc["features"]["test_generation"].as_bool(), Some(false));
        assert_eq!(doc["features"]["runtime_owned"].as_bool(), Some(true));
        assert_eq!(doc["plugins"]["demo"]["enabled"].as_bool(), Some(true));
        assert_eq!(doc["mcp_servers"]["local"]["command"].as_str(), Some("uvx"));
        assert_eq!(
            doc["notify"]
                .as_array()
                .and_then(|items| items.get(0))
                .and_then(|item| item.as_str()),
            Some("C:/tools/notify.exe")
        );
        assert_eq!(
            doc["projects"][r"C:\Users\me\project"]["trust_level"].as_str(),
            Some("trusted")
        );
        assert_eq!(
            doc["hooks"]["state"][r"C:\Users\me\.codex\hooks.json:stop:0:0"].as_bool(),
            Some(true)
        );
        assert!(doc.get("approval_policy").is_none());
    }

    #[test]
    fn strip_codex_common_config_from_toml_preserves_different_provider_values() {
        let config_toml = r#"
model = "glm-5.2"
model_reasoning_effort = "high"
approval_policy = "never"
"#;
        let common_toml = r#"
model = "gpt-5.4"
model_reasoning_effort = "medium"
approval_policy = "never"
"#;

        let stripped = strip_codex_common_config_from_toml(config_toml, common_toml)
            .expect("strip should succeed");
        let doc: DocumentMut = stripped.parse().expect("parse stripped config");

        assert_eq!(doc["model"].as_str(), Some("glm-5.2"));
        assert_eq!(doc["model_reasoning_effort"].as_str(), Some("high"));
        assert!(doc.get("approval_policy").is_none());
    }

    #[test]
    fn extract_provider_settings_for_storage_strips_common_toml_and_protected_sections() {
        let settings = json!({
            "auth": {
                "OPENAI_API_KEY": "sk-test",
                "auth_mode": "chatgpt",
                "last_refresh": "2026-04-10T00:00:00Z",
                "tokens": {
                    "access_token": "access-token"
                }
            },
            "config": r#"
model_provider = "custom"
approval_policy = "never"

[model_providers.custom]
name = "OpenAI"
base_url = "https://api.example.com"

[features]
plugins = true
test_generation = false
"#
        });
        let common_toml = r#"
approval_policy = "never"
"#;

        let provider_settings =
            extract_provider_settings_for_storage(&settings, Some(common_toml)).unwrap();

        assert_eq!(
            provider_settings.pointer("/auth/OPENAI_API_KEY"),
            Some(&json!("sk-test"))
        );
        assert!(provider_settings.pointer("/auth/auth_mode").is_none());
        assert!(provider_settings.pointer("/auth/last_refresh").is_none());
        assert!(provider_settings.pointer("/auth/tokens").is_none());
        let provider_config = provider_settings
            .get("config")
            .and_then(|value| value.as_str())
            .expect("config string");
        let doc: DocumentMut = provider_config.parse().expect("parse provider config");
        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
        assert_eq!(
            doc["model_providers"]["custom"]["base_url"].as_str(),
            Some("https://api.example.com")
        );
        assert!(doc.get("approval_policy").is_none());
        assert!(doc["features"].get("plugins").is_none());
        assert_eq!(doc["features"]["test_generation"].as_bool(), Some(false));
    }

    #[test]
    fn extract_provider_settings_for_storage_keeps_requires_openai_auth_mode() {
        let settings = json!({
            "auth": { "OPENAI_API_KEY": "sk-test" },
            "config": "model_provider = \"custom\"\n\n[model_providers.custom]\nname = \"Custom\"\nbase_url = \"https://api.example.com/v1\"\nrequires_openai_auth = true\n",
            "requiresOpenaiAuthMode": "strip"
        });

        let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();

        assert_eq!(
            provider_settings[CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY].as_str(),
            Some("strip")
        );
        // The projection owns the flag, so storage must not carry it — otherwise
        // the editor would advertise a value the next apply overrides (#394).
        let stored_config = provider_settings["config"]
            .as_str()
            .expect("stored config string");
        assert!(
            !stored_config.contains("requires_openai_auth"),
            "stored config should not carry the generated flag: {stored_config}"
        );
    }

    #[test]
    fn extract_provider_settings_for_storage_omits_auto_and_unknown_requires_openai_auth_mode() {
        for mode in [json!("auto"), json!("KEEP"), json!(true), json!(null)] {
            let settings = json!({
                "auth": {},
                "config": "model_provider = \"custom\"\n",
                "requiresOpenaiAuthMode": mode,
            });

            let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();

            assert!(
                provider_settings
                    .get(CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY)
                    .is_none(),
                "mode {mode} should normalize to auto, i.e. the absent key"
            );
        }
    }

    #[test]
    fn extract_provider_settings_for_storage_accepts_snake_case_requires_openai_auth_mode() {
        let settings = json!({
            "auth": {},
            "config": "model_provider = \"custom\"\n",
            "requires_openai_auth_mode": "keep",
        });

        let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();

        assert_eq!(
            provider_settings[CODEX_REQUIRES_OPENAI_AUTH_MODE_KEY].as_str(),
            Some("keep")
        );
    }

    #[test]
    fn extract_provider_settings_for_storage_preserves_auxiliary_models() {
        let auxiliary_models = json!({
            "title": { "mode": "model", "model": "gpt-5-mini" },
            "memory": { "mode": "main" }
        });
        let settings = json!({
            "auth": {},
            "config": "model_provider = \"custom\"\n",
            "auxiliaryModels": auxiliary_models,
        });

        let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();

        assert_eq!(provider_settings["auxiliaryModels"], auxiliary_models);
    }

    #[test]
    fn extract_provider_settings_for_storage_preserves_native_memories() {
        let settings = json!({
            "auth": {},
            "config": "model = \"main\"\n\n[memories]\nextract_model = \"mini\"\n",
        });

        let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();
        let config = provider_settings["config"].as_str().expect("config string");
        let document: toml_edit::DocumentMut = config.parse().expect("parse stored config");

        assert_eq!(
            document["memories"]["extract_model"].as_str(),
            Some("mini")
        );
    }

    #[test]
    fn extract_provider_settings_for_storage_ignores_non_object_auxiliary_models() {
        let settings = json!({
            "auth": {},
            "config": "model_provider = \"custom\"\n",
            "auxiliaryModels": ["title"],
        });

        let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();

        assert!(provider_settings.get("auxiliaryModels").is_none());
    }

    #[test]
    fn extract_provider_settings_for_storage_preserves_model_catalog() {
        let settings = json!({
            "auth": {
                "OPENAI_API_KEY": "sk-test"
            },
            "config": r#"
model_provider = "custom"
model = "deepseek-v4-flash"
"#,
            "autoReviewModelOverride": "deepseek-v4-flash",
            "modelCatalog": {
                "models": [
                    {
                        "model": "deepseek-v4-flash",
                        "displayName": "DeepSeek Flash",
                        "contextWindow": "64000",
                        "supportsImage": false,
                        "vision": false,
                        "attachment": false,
                        "modalities": {
                            "input": ["text", " "],
                            "output": ["text"]
                        },
                        "reasoningLevels": [
                            "low", "medium", "high", "xhigh", "max", "ultra", "persistent"
                        ],
                        "defaultReasoningLevel": "high"
                    },
                    {
                        // Fully identical to the first row → collapsed.
                        "model": "deepseek-v4-flash",
                        "displayName": "DeepSeek Flash"
                    },
                    {
                        // Same model, distinct display name → kept.
                        "model": "deepseek-v4-flash",
                        "displayName": "Duplicate"
                    },
                    {
                        "model": "kimi-k2",
                        "display_name": "Kimi K2",
                        "context_window": 128000,
                        "supportsImage": true,
                        "modalities": {
                            "input": ["text", "image"]
                        }
                    },
                    {
                        "model": " "
                    }
                ]
            }
        });

        let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();

        assert_eq!(
            provider_settings.pointer("/autoReviewModelOverride"),
            Some(&json!("deepseek-v4-flash"))
        );
        assert_eq!(
            provider_settings.pointer("/modelCatalog/models/0"),
            Some(&json!({
                "model": "deepseek-v4-flash",
                "displayName": "DeepSeek Flash",
                "contextWindow": 64000,
                "supportsImage": false,
                "vision": false,
                "attachment": false,
                "modalities": {
                    "input": ["text"],
                    "output": ["text"]
                },
                "reasoningLevels": [
                    "low", "medium", "high", "xhigh", "max", "ultra", "persistent"
                ],
                "defaultReasoningLevel": "high"
            }))
        );
        assert_eq!(
            provider_settings.pointer("/modelCatalog/models/1"),
            Some(&json!({
                "model": "deepseek-v4-flash",
                "displayName": "Duplicate"
            }))
        );
        assert_eq!(
            provider_settings.pointer("/modelCatalog/models/2"),
            Some(&json!({
                "model": "kimi-k2",
                "displayName": "Kimi K2",
                "contextWindow": 128000,
                "supportsImage": true,
                "modalities": {
                    "input": ["text", "image"]
                }
            }))
        );
        assert!(provider_settings
            .pointer("/modelCatalog/models/3")
            .is_none());
    }

    #[test]
    fn extract_provider_settings_for_storage_clears_dangling_auto_review_override() {
        let dangling = json!({
            "auth": {},
            "config": "model_provider = \"custom\"\nmodel = \"deepseek-v4-flash\"\n",
            "autoReviewModelOverride": "removed-review-model",
            "modelCatalog": {
                "models": [
                    {
                        "model": "deepseek-v4-flash",
                        "displayName": "DeepSeek Flash"
                    }
                ]
            }
        });

        let provider_settings =
            extract_provider_settings_for_storage(&dangling, None).unwrap();
        assert!(provider_settings.get("autoReviewModelOverride").is_none());
        assert_eq!(
            provider_settings.pointer("/modelCatalog/models/0/model"),
            Some(&json!("deepseek-v4-flash"))
        );

        let valid_catalog_model = json!({
            "auth": {},
            "config": "model_provider = \"custom\"\n",
            "autoReviewModelOverride": "kimi-k2",
            "modelCatalog": {
                "models": [
                    { "model": "deepseek-v4-flash" },
                    { "model": "kimi-k2" }
                ]
            }
        });
        let provider_settings =
            extract_provider_settings_for_storage(&valid_catalog_model, None).unwrap();
        assert_eq!(
            provider_settings.get("autoReviewModelOverride"),
            Some(&json!("kimi-k2"))
        );

        let valid_default_model = json!({
            "auth": {},
            "config": "model_provider = \"custom\"\nmodel = \"default-main\"\n",
            "autoReviewModelOverride": "default-main",
            "modelCatalog": {
                "models": [{ "model": "deepseek-v4-flash" }]
            }
        });
        let provider_settings =
            extract_provider_settings_for_storage(&valid_default_model, None).unwrap();
        assert_eq!(
            provider_settings.get("autoReviewModelOverride"),
            Some(&json!("default-main"))
        );
    }

    #[test]
    fn extract_provider_settings_for_storage_keeps_default_model_independent_from_catalog() {
        let settings = json!({
            "auth": {
                "OPENAI_API_KEY": "sk-test"
            },
            "config": r#"
model = "gpt-5.4"
model_provider = "custom"
"#,
            "modelCatalog": {
                "models": [
                    {
                        "model": "glm-5.2",
                        "displayName": "GLM 5.2"
                    }
                ]
            }
        });
        let common_toml = r#"
model = "gpt-5.5"
"#;

        let provider_settings =
            extract_provider_settings_for_storage(&settings, Some(common_toml)).unwrap();
        let config = provider_settings
            .get("config")
            .and_then(Value::as_str)
            .expect("config string");
        let doc: DocumentMut = config.parse().expect("parse provider config");

        assert_eq!(doc["model"].as_str(), Some("gpt-5.4"));
        assert_eq!(
            provider_settings.pointer("/modelCatalog/models/0/model"),
            Some(&json!("glm-5.2"))
        );
    }

    #[test]
    fn extract_provider_settings_for_storage_strips_unified_history_injection() {
        let live_config =
            unified_history::inject_unified_session_history_config("model = \"gpt-5\"\n")
                .expect("inject unified history");
        let settings = json!({
            "auth": {},
            "config": live_config,
        });

        let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();

        let provider_config = provider_settings
            .get("config")
            .and_then(|value| value.as_str())
            .expect("config string");
        let doc: DocumentMut = provider_config.parse().expect("parse provider config");
        assert_eq!(doc["model"].as_str(), Some("gpt-5"));
        assert!(doc.get("model_provider").is_none());
        assert!(doc.get("model_providers").is_none());
    }

    #[test]
    fn extract_provider_settings_for_storage_moves_experimental_bearer_token_to_auth() {
        let settings = json!({
            "auth": {
                "auth_mode": "chatgpt",
                "tokens": {
                    "access_token": "official-access"
                }
            },
            "config": r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1"
experimental_bearer_token = "sk-live"
"#
        });

        let provider_settings = extract_provider_settings_for_storage(&settings, None).unwrap();

        assert_eq!(
            provider_settings.pointer("/auth/OPENAI_API_KEY"),
            Some(&json!("sk-live"))
        );
        assert!(provider_settings.pointer("/auth/tokens").is_none());

        let provider_config = provider_settings
            .get("config")
            .and_then(|value| value.as_str())
            .expect("config string");
        let doc: DocumentMut = provider_config.parse().expect("parse provider config");
        assert_eq!(doc["model_provider"].as_str(), Some("custom"));
        assert!(doc["model_providers"]["custom"]
            .as_table_like()
            .expect("custom provider table")
            .get("experimental_bearer_token")
            .is_none());
    }

    #[test]
    fn provider_switching_with_auth_preservation_clears_old_tokens() {
        // Scenario: Provider A → Provider B → Official → Disable switch → Provider A
        // This integration test ensures experimental_bearer_token is properly cleaned up

        // Provider A config with preserve=true
        let provider_a_config = r#"
model_provider = "provider-a"

[model_providers.provider-a]
name = "Provider A"
base_url = "https://api.provider-a.com/v1"
"#;
        let provider_a_auth = json!({"OPENAI_API_KEY": "sk-provider-a"});
        let projected_a = project_codex_auth_to_runtime_config(
            provider_a_config,
            &provider_a_auth,
            true,
            "custom",
        )
        .unwrap();
        let doc_a: DocumentMut = projected_a.parse().unwrap();
        assert_eq!(
            doc_a["model_providers"]["provider-a"]["experimental_bearer_token"].as_str(),
            Some("sk-provider-a")
        );

        // Switch to Provider B with preserve=true
        let provider_b_config = r#"
model_provider = "provider-b"

[model_providers.provider-b]
name = "Provider B"
base_url = "https://api.provider-b.com/v1"
"#;
        let provider_b_auth = json!({"OPENAI_API_KEY": "sk-provider-b"});
        let projected_b = project_codex_auth_to_runtime_config(
            provider_b_config,
            &provider_b_auth,
            true,
            "custom",
        )
        .unwrap();

        // Simulate diff cleanup: previous_managed has provider-a token, next_managed has provider-b
        let cleaned_b = build_written_codex_config_toml(
            &projected_a,       // existing file with provider-a token
            Some(&projected_a), // previous managed
            &projected_b,       // next managed
            false,
        )
        .unwrap();
        let doc_b: DocumentMut = cleaned_b.parse().unwrap();
        assert_eq!(doc_b["model_provider"].as_str(), Some("provider-b"));
        assert_eq!(
            doc_b["model_providers"]["provider-b"]["experimental_bearer_token"].as_str(),
            Some("sk-provider-b")
        );
        // Provider A's table should be completely removed
        assert!(doc_b
            .get("model_providers")
            .and_then(|item| item.as_table_like())
            .and_then(|table| table.get("provider-a"))
            .is_none());

        // Switch to official provider with preserve=false
        let official_config = r#"
model = "claude-sonnet-4-6"
"#;
        let official_auth = json!({});
        let projected_official = project_codex_auth_to_runtime_config(
            official_config,
            &official_auth,
            false, // preserve=false for official
            "official",
        )
        .unwrap();

        let cleaned_official = build_written_codex_config_toml(
            &cleaned_b,
            Some(&cleaned_b), // previous was provider-b with token
            &projected_official,
            false,
        )
        .unwrap();
        let doc_official: DocumentMut = cleaned_official.parse().unwrap();
        assert_eq!(doc_official["model"].as_str(), Some("claude-sonnet-4-6"));
        // All provider tables and tokens should be gone
        assert!(doc_official.get("model_provider").is_none());
        assert!(doc_official.get("model_providers").is_none());
        assert!(doc_official.get("experimental_bearer_token").is_none());

        // Switch back to Provider A with preserve=false (switch disabled)
        let projected_a_no_preserve = project_codex_auth_to_runtime_config(
            provider_a_config,
            &provider_a_auth,
            false,
            "custom",
        )
        .unwrap();
        let doc_a_no_preserve: DocumentMut = projected_a_no_preserve.parse().unwrap();
        // Should not have experimental_bearer_token when preserve=false
        assert!(doc_a_no_preserve["model_providers"]["provider-a"]
            .as_table_like()
            .and_then(|table| table.get("experimental_bearer_token"))
            .is_none());
    }

    #[test]
    fn extract_codex_common_config_from_settings_toml_removes_provider_specific_sections() {
        let config_toml = r#"
model_provider = "custom"
model = "gpt-5.4"
approval_policy = "never"

[model_providers.custom]
name = "OpenAI"
base_url = "https://api.example.com"

[features]
plugins = true
test_generation = false
"#;

        let common_toml = extract_codex_common_config_from_settings_toml(config_toml)
            .expect("extract common config");
        let doc: DocumentMut = common_toml.parse().expect("parse common config");

        assert!(doc.get("model_provider").is_none());
        assert!(doc.get("model").is_none());
        assert!(doc.get("model_providers").is_none());
        assert_eq!(doc["approval_policy"].as_str(), Some("never"));
        assert!(doc["features"].get("plugins").is_none());
        assert_eq!(doc["features"]["test_generation"].as_bool(), Some(false));
    }

    #[test]
    fn extract_codex_common_config_from_settings_toml_keeps_shared_model_for_official_mode() {
        let config_toml = r#"
model = "gpt-5.4"
approval_policy = "never"

[features]
plugins = true
"#;

        let common_toml = extract_codex_common_config_from_settings_toml(config_toml)
            .expect("extract common config");
        let doc: DocumentMut = common_toml.parse().expect("parse common config");

        assert_eq!(doc["model"].as_str(), Some("gpt-5.4"));
        assert_eq!(doc["approval_policy"].as_str(), Some("never"));
        assert!(doc.get("features").is_none());
    }

    #[test]
    fn extract_codex_common_config_from_settings_toml_removes_model_for_top_level_custom_base_url()
    {
        let config_toml = r#"
model = "gpt-5.4"
base_url = "https://api.example.com/v1"
approval_policy = "never"
"#;

        let common_toml = extract_codex_common_config_from_settings_toml(config_toml)
            .expect("extract common config");
        let doc: DocumentMut = common_toml.parse().expect("parse common config");

        assert!(doc.get("model").is_none());
        assert!(doc.get("base_url").is_none());
        assert_eq!(doc["approval_policy"].as_str(), Some("never"));
    }

    // Regression for issue #311: a leftover `model_provider` pointing to a
    // missing `[model_providers.<id>]` table makes Codex CLI refuse to load
    // config.toml ("Model provider `...` not found"). The read path must
    // self-heal it so Codex can always start, regardless of how the dangling
    // state was produced (legacy ai-toolbox-gateway takeover, manual edit,
    // partial migration, cross-replica sync).

    #[test]
    fn heal_removes_legacy_ai_toolbox_gateway_dangling_model_provider() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        let original = r#"
model_provider = "ai-toolbox-gateway"

[mcp_servers.keep]
command = "node"
"#;
        std::fs::write(&config_path, original).unwrap();

        let healed = heal_dangling_codex_model_provider(&config_path, original)
            .expect("heal dangling model_provider");
        assert!(healed.is_some(), "should heal dangling legacy sentinel");

        let on_disk = std::fs::read_to_string(&config_path).unwrap();
        assert_eq!(on_disk, healed.unwrap());
        let doc: DocumentMut = on_disk.parse().unwrap();
        assert!(doc.get("model_provider").is_none());
        // Runtime-owned sections must be preserved verbatim.
        assert_eq!(doc["mcp_servers"]["keep"]["command"].as_str(), Some("node"));
    }

    #[test]
    fn heal_removes_arbitrary_dangling_model_provider() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        let original = r#"
model_provider = "missing"

[model_providers.real]
name = "Real"
base_url = "https://real.example.com/v1"
"#;
        std::fs::write(&config_path, original).unwrap();

        let healed = heal_dangling_codex_model_provider(&config_path, original)
            .expect("heal dangling model_provider");
        assert!(healed.is_some());

        let doc: DocumentMut = std::fs::read_to_string(&config_path)
            .unwrap()
            .parse()
            .unwrap();
        assert!(doc.get("model_provider").is_none());
        // An unrelated provider table is not the active one, keep it untouched.
        assert_eq!(
            doc["model_providers"]["real"]["base_url"].as_str(),
            Some("https://real.example.com/v1")
        );
    }

    #[test]
    fn heal_leaves_valid_config_untouched() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        let original = r#"
model_provider = "custom"

[model_providers.custom]
name = "Custom"
base_url = "http://127.0.0.1:37123/openai/v1"
"#;
        std::fs::write(&config_path, original).unwrap();

        let healed =
            heal_dangling_codex_model_provider(&config_path, original).expect("heal check");
        assert!(healed.is_none(), "valid config must not be rewritten");

        let on_disk = std::fs::read_to_string(&config_path).unwrap();
        assert_eq!(on_disk, original);
    }

    #[test]
    fn heal_leaves_config_without_model_provider_untouched() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");
        let original = r#"
approval_policy = "never"
"#;
        std::fs::write(&config_path, original).unwrap();

        let healed =
            heal_dangling_codex_model_provider(&config_path, original).expect("heal check");
        assert!(healed.is_none());
        let on_disk = std::fs::read_to_string(&config_path).unwrap();
        assert_eq!(on_disk, original);
    }

    #[test]
    fn heal_leaves_empty_and_unparseable_config_untouched() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let config_path = temp_dir.path().join("config.toml");

        // Empty content -> no healing.
        std::fs::write(&config_path, "   ").unwrap();
        assert_eq!(
            heal_dangling_codex_model_provider(&config_path, "   ").unwrap(),
            None
        );

        // Unparseable content -> no healing, no panic, file untouched.
        let garbage = "this is not = = valid toml [[";
        std::fs::write(&config_path, garbage).unwrap();
        assert_eq!(
            heal_dangling_codex_model_provider(&config_path, garbage).unwrap(),
            None
        );
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), garbage);
    }

    #[test]
    fn provider_config_patch_keeps_existing_toml_and_writes_the_channel() {
        let existing = "model = \"gpt-5\"\n";
        let patched =
            super::patch_provider_config_toml(existing, Some("https://codex.test"), None).unwrap();
        assert!(patched.contains("model = \"gpt-5\""));
        assert!(patched.contains("base_url = \"https://codex.test\""));
        assert!(patched.contains("model_provider"));
    }

    #[test]
    fn provider_config_patch_updates_a_legacy_chat_model_in_place() {
        let existing = "[chat]\nmodel = \"old\"\n";
        let patched = super::patch_provider_config_toml(existing, None, Some("new")).unwrap();
        let document = patched.parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(document["chat"]["model"].as_str(), Some("new"));
        assert!(document.get("model").is_none());
    }

    #[test]
    fn default_model_patch_writes_both_locations() {
        let patched = super::patch_default_model_in_config_toml(
            "model = \"old\"\n[chat]\nmodel = \"old\"\n",
            "new",
        )
        .unwrap();
        let document = patched.parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(document["model"].as_str(), Some("new"));
        assert_eq!(document["chat"]["model"].as_str(), Some("new"));
    }

    #[test]
    fn clearing_the_default_model_removes_both_locations() {
        let patched = super::clear_default_model_in_config_toml(
            "model = \"old\"\n[chat]\nmodel = \"old\"\napproval_policy = \"never\"\n",
        )
        .unwrap();
        let document = patched.parse::<toml_edit::DocumentMut>().unwrap();
        assert!(document.get("model").is_none());
        assert!(document["chat"].get("model").is_none());
        assert_eq!(
            document["chat"]["approval_policy"].as_str(),
            Some("never")
        );
    }
}

// ============================================================================
// Codex Common Config Commands
// ============================================================================

/// Get Codex common config
/// If database is empty, returns empty config (Codex doesn't have common config in local files)
#[ai_toolbox_rpc_macros::command]
pub async fn get_codex_common_config(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Option<CodexCommonConfig>, String> {
    let db = state.db();
    get_codex_common_from_sqlite(db)
}

#[ai_toolbox_rpc_macros::command]
pub async fn extract_codex_common_config_from_current_file(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<CodexCommonConfig, String> {
    let db = state.db();
    extract_codex_common_config_from_current_files_with_db(&db).await
}

/// Save Codex common config
#[ai_toolbox_rpc_macros::command]
pub async fn save_codex_common_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexCommonConfigInput,
) -> Result<(), String> {
    let db = state.db();
    let previous_skills_path = runtime_location::get_tool_skills_path_async(&db, "codex").await;
    let previous_managed_config_toml = get_current_applied_managed_codex_config(&db).await?;

    // Validate TOML if not empty
    if !input.config.trim().is_empty() {
        let _: toml::Table =
            toml::from_str(&input.config).map_err(|e| format!("Invalid TOML: {}", e))?;
    }

    let existing_common = get_codex_common_config(state.clone()).await?;
    let root_dir = if input.clear_root_dir {
        None
    } else {
        input
            .root_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(str::to_string)
            .or_else(|| existing_common.and_then(|config| config.root_dir))
    };
    let json_data = adapter::to_db_value_common(&input.config, root_dir.as_deref());
    put_codex_common_to_sqlite(db, &json_data)?;
    runtime_location::refresh_runtime_location_cache_for_module_async(&db, "codex").await?;

    // Re-apply current provider config to write merged config to file
    if let Some(provider) = get_applied_codex_provider(&db).await? {
        if let Err(e) = apply_config_to_file_with_previous_managed_config(
            &db,
            &provider.id,
            previous_managed_config_toml.clone(),
        )
        .await
        {
            eprintln!("Failed to re-apply config: {}", e);
        } else {
            #[cfg(target_os = "windows")]
            let _ = app.emit("wsl-sync-request-codex", ());
        }
    }

    resync_all_skills_if_tool_path_changed(
        app.clone(),
        state.inner(),
        "codex",
        previous_skills_path,
    )
    .await;

    // Emit config-changed event to notify frontend
    let _ = app.emit("config-changed", "window");

    Ok(())
}

/// Save local config (provider and/or common) into database
/// Input can include provider and/or commonConfig; missing parts will be loaded from local files
#[ai_toolbox_rpc_macros::command]
pub async fn save_codex_local_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: CodexLocalConfigInput,
) -> Result<(), String> {
    let db = state.db();
    let previous_skills_path = runtime_location::get_tool_skills_path_async(&db, "codex").await;

    // Load current live settings to capture the full managed snapshot before normalization.
    let current_live_settings = read_codex_settings_from_disk(Some(&db)).await?;
    let current_live_settings_value = serde_json::json!({
        "auth": current_live_settings.auth.unwrap_or(serde_json::json!({})),
        "config": current_live_settings.config.unwrap_or_default(),
    });
    let previous_managed_config_toml = strip_protected_top_level_sections_from_toml(
        current_live_settings_value
            .get("config")
            .and_then(|value| value.as_str())
            .unwrap_or_default(),
    )?;

    // Load base provider from local files
    let base_provider = load_temp_provider_from_files_with_db(Some(&db)).await?;

    let provider_input = input.provider;
    let provider_name = provider_input
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or(base_provider.name);
    let provider_category = provider_input
        .as_ref()
        .map(|p| p.category.clone())
        .unwrap_or(base_provider.category);
    let provider_settings_config = provider_input
        .as_ref()
        .map(|p| p.settings_config.clone())
        .unwrap_or(base_provider.settings_config);
    let provider_source_id = provider_input
        .as_ref()
        .and_then(|p| p.source_provider_id.clone());
    let provider_notes = provider_input
        .as_ref()
        .and_then(|p| p.notes.clone())
        .or(base_provider.notes);
    let provider_sort_index = provider_input
        .as_ref()
        .and_then(|p| p.sort_index)
        .or(base_provider.sort_index);
    let provider_is_disabled = provider_input
        .as_ref()
        .and_then(|p| p.is_disabled)
        .unwrap_or(false);

    let common_config = input.common_config.unwrap_or_default();

    let now = Local::now().to_rfc3339();
    let normalized_provider_settings_config = normalize_provider_settings_for_storage(
        &db,
        &provider_settings_config,
        Some(&common_config),
        Some(provider_category.as_str()),
    )
    .await?;
    let provider_content = CodexProviderContent {
        name: provider_name,
        category: provider_category,
        settings_config: normalized_provider_settings_config,
        source_provider_id: provider_source_id,
        website_url: None,
        notes: provider_notes,
        icon: None,
        icon_color: None,
        sort_index: provider_sort_index,
        meta: resolve_local_provider_meta(provider_input.as_ref(), base_provider.meta),
        is_applied: true,
        is_disabled: provider_is_disabled,
        created_at: now.clone(),
        updated_at: now,
    };

    let provider_id = db_new_id();
    put_codex_provider_to_sqlite(db, &provider_id, &provider_content)?;

    let root_dir = if input.clear_root_dir {
        None
    } else {
        let trimmed_root_dir = input
            .root_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(str::to_string);
        if trimmed_root_dir.is_some() {
            trimmed_root_dir
        } else {
            get_codex_custom_root_dir_async(&db)
                .await
                .map(|path| path.to_string_lossy().to_string())
        }
    };
    let common_json = adapter::to_db_value_common(&common_config, root_dir.as_deref());
    put_codex_common_to_sqlite(db, &common_json)?;
    runtime_location::refresh_runtime_location_cache_for_module_async(&db, "codex").await?;

    // Re-apply config to files using the newly created provider
    if let Err(e) = apply_config_to_file_with_previous_managed_config(
        &db,
        &provider_id,
        Some(previous_managed_config_toml),
    )
    .await
    {
        eprintln!("Failed to apply config after local save: {}", e);
    } else {
        #[cfg(target_os = "windows")]
        let _ = app.emit("wsl-sync-request-codex", ());
    }

    resync_all_skills_if_tool_path_changed(
        app.clone(),
        state.inner(),
        "codex",
        previous_skills_path,
    )
    .await;

    let _ = app.emit("config-changed", "window");
    Ok(())
}

// ============================================================================
// Codex Initialization
// ============================================================================

/// Initialize Codex provider from existing config files
pub async fn init_codex_provider_from_settings(
    db: &crate::db::SqliteDbState,
) -> Result<(), String> {
    if import_codex_default_provider_from_local_files(db, true)
        .await?
        .is_some()
    {
        println!("✅ Imported Codex settings as default provider");
    }
    Ok(())
}
