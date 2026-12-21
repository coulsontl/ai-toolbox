use super::types::{
    FreeModel, GetAuthProvidersResponse, OfficialModel, OfficialProvider, OpenCodeProvider,
    ProviderModelsData, UnifiedModelOption,
};
use crate::db::SqliteDbState;
use crate::http_client;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const DEFAULT_MODELS_JSON: &str = include_str!("../../../resources/models.dev.json");

const MODELS_API_URL: &str = "https://models.dev/api.json";
const CACHE_FILE_NAME: &str = "models.dev.json";
const OPENCODE_PROVIDER_ID: &str = "opencode";
const MODEL_STATUS_DEPRECATED: &str = "deprecated";
const CACHE_DURATION_HOURS: u64 = 6;
const MIN_REFRESH_INTERVAL_SECS: u64 = 30;

/// Global flag to prevent concurrent background refresh
static IS_REFRESHING: AtomicBool = AtomicBool::new(false);

/// Last refresh timestamp for debounce
static LAST_REFRESH: Mutex<Option<Instant>> = Mutex::new(None);

/// Serializes remote catalog fetch + cache persistence so concurrent refreshes
/// (startup, UI and CLI) cannot overwrite each other.
static REFRESH_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

/// Unique suffix source for temporary cache files.
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn refresh_lock() -> &'static tokio::sync::Mutex<()> {
    REFRESH_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// App data directory path, set once at startup by lib.rs
static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// On-disk cache structure
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ModelsCache {
    providers: serde_json::Value,
    updated_at: String,
    /// True when the cache was seeded from the compile-time bundled catalog
    /// rather than fetched from the remote API. Older cache files default to
    /// `false` so existing real caches stay valid.
    #[serde(default)]
    seeded: bool,
}

/// Effective models.dev catalog resolved from the app-data cache or the
/// compile-time bundled resource.
#[derive(Debug, Clone)]
pub struct EffectiveModelsDevCatalog {
    pub providers: serde_json::Value,
    /// `"cache"` when the app-data cache was used, `"bundled"` for the
    /// compile-time embedded fallback.
    pub source: &'static str,
    pub updated_at: Option<String>,
}

// ============================================================================
// Cache directory management
// ============================================================================

/// Set the cache directory (called once from lib.rs at startup)
pub fn set_cache_dir(dir: PathBuf) {
    let _ = CACHE_DIR.set(dir);
}

fn get_cache_file_path() -> Option<PathBuf> {
    CACHE_DIR.get().map(|dir| dir.join(CACHE_FILE_NAME))
}

/// Check if the cache file has been initialized (exists on disk)
fn is_cache_initialized() -> bool {
    get_cache_file_path().map(|p| p.exists()).unwrap_or(false)
}

/// Get the cache file path as a String (for backup utilities)
pub fn get_models_cache_path() -> Option<PathBuf> {
    get_cache_file_path()
}

// ============================================================================
// File-based cache read / write
// ============================================================================

fn read_cache_file() -> Option<ModelsCache> {
    let path = get_cache_file_path()?;
    let content = fs::read_to_string(&path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Atomic write: write to .tmp then rename
fn write_cache_file(cache: &ModelsCache) -> Result<(), String> {
    let path =
        get_cache_file_path().ok_or_else(|| "Cache directory not initialized".to_string())?;

    let unique = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(
        "{}.{}.{}.tmp",
        CACHE_FILE_NAME,
        std::process::id(),
        unique
    ));

    let json =
        serde_json::to_string(cache).map_err(|e| format!("Failed to serialize cache: {}", e))?;

    if let Some(parent) = path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create cache directory: {}", e))?;
        }
    }

    if let Err(e) = fs::write(&tmp_path, json) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write tmp cache file: {}", e));
    }
    if let Err(e) = fs::rename(&tmp_path, &path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to rename tmp cache file: {}", e));
    }

    Ok(())
}

/// Read a specific provider's data from cache file
fn read_provider_from_cache(provider_id: &str) -> Option<ProviderModelsData> {
    let cache = read_cache_file()?;
    extract_provider_from_cache(&cache, provider_id)
}

fn read_provider_from_defaults(provider_id: &str) -> Option<ProviderModelsData> {
    let provider_ids = vec![provider_id.to_string()];
    read_providers_batch_from_defaults(&provider_ids).remove(provider_id)
}

/// Read public channel metadata for an explicit share action. No refresh or
/// credential lookup is triggered by this helper.
pub fn provider_metadata_for_sharing(provider_id: &str) -> Option<serde_json::Value> {
    read_provider_from_cache(provider_id)
        .or_else(|| read_provider_from_defaults(provider_id))
        .map(|provider| provider.value)
}

/// Extract a provider from an already-loaded cache (no file IO)
fn extract_provider_from_cache(
    cache: &ModelsCache,
    provider_id: &str,
) -> Option<ProviderModelsData> {
    let value = cache.providers.get(provider_id)?.clone();
    Some(ProviderModelsData {
        provider_id: provider_id.to_string(),
        value,
        updated_at: cache.updated_at.clone(),
    })
}

/// Read multiple providers in one file read
fn read_providers_batch(provider_ids: &[String]) -> HashMap<String, ProviderModelsData> {
    let mut result = HashMap::new();
    if let Some(cache) = read_cache_file() {
        for id in provider_ids {
            if let Some(data) = extract_provider_from_cache(&cache, id) {
                result.insert(id.clone(), data);
            }
        }
    }
    result
}

/// Save all providers fetched from the remote API to the cache file.
fn save_all_providers_to_cache(
    all_providers: &serde_json::Value,
    updated_at: &str,
) -> Result<usize, String> {
    let count = all_providers.as_object().map(|m| m.len()).unwrap_or(0);
    let cache = ModelsCache {
        providers: all_providers.clone(),
        updated_at: updated_at.to_string(),
        seeded: false,
    };
    write_cache_file(&cache)?;
    Ok(count)
}

/// Seed the cache with the bundled catalog on first startup. It is explicitly
/// marked `seeded` with an empty timestamp so the catalog is still reported as
/// `bundled` and a background refresh runs promptly.
fn save_seeded_default_providers_to_cache(
    all_providers: &serde_json::Value,
) -> Result<usize, String> {
    let count = all_providers.as_object().map(|m| m.len()).unwrap_or(0);
    let cache = ModelsCache {
        providers: all_providers.clone(),
        updated_at: String::new(),
        seeded: true,
    };
    write_cache_file(&cache)?;
    Ok(count)
}

// ============================================================================
// Default data from embedded models.dev.json
// ============================================================================

fn get_all_default_providers_data() -> serde_json::Value {
    serde_json::from_str(DEFAULT_MODELS_JSON).unwrap_or_else(|e| {
        eprintln!("Failed to parse default models.dev.json: {}", e);
        serde_json::json!({})
    })
}

pub fn get_default_provider_data() -> serde_json::Value {
    let api_response = get_all_default_providers_data();
    if let Some(opencode) = api_response.get(OPENCODE_PROVIDER_ID) {
        opencode.clone()
    } else {
        serde_json::json!({ "name": "OpenCode Zen", "models": {} })
    }
}

/// The compile-time bundled models.dev catalog (provider id -> provider data).
///
/// Exposed so other modules can offer catalog-backed presets without pulling in
/// this module's cache/refresh lifecycle — the bundled copy is deterministic and
/// works offline, which is what a preset hint needs.
pub fn bundled_models_dev_catalog() -> Option<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_str(DEFAULT_MODELS_JSON).ok()?;
    value.as_object()?;
    Some(value)
}

fn is_valid_providers_object(providers: &serde_json::Value) -> bool {
    providers
        .as_object()
        .map(|providers| !providers.is_empty())
        .unwrap_or(false)
}

fn effective_catalog_from_cache(
    cache: Option<ModelsCache>,
) -> Option<EffectiveModelsDevCatalog> {
    if let Some(ModelsCache {
        providers,
        updated_at,
        seeded,
    }) = cache
    {
        if !seeded && is_valid_providers_object(&providers) && !updated_at.trim().is_empty() {
            return Some(EffectiveModelsDevCatalog {
                providers,
                source: "cache",
                updated_at: Some(updated_at),
            });
        }
    }
    let bundled = bundled_models_dev_catalog()?;
    Some(EffectiveModelsDevCatalog {
        providers: bundled,
        source: "bundled",
        updated_at: None,
    })
}

/// Load the effective models.dev catalog: a valid app-data cache wins, with
/// the compile-time bundled resource as fallback.
pub fn load_effective_models_dev_catalog() -> Option<EffectiveModelsDevCatalog> {
    effective_catalog_from_cache(read_cache_file())
}

fn invalidate_model_catalog_indexes() {
    crate::coding::preset_models::invalidate_runtime_indexes();
    crate::coding::kimi::preset_models::invalidate_catalog_index();
}

/// Fetch the latest models.dev catalog, persist it to the app-data cache and
/// invalidate runtime preset indexes so every consumer hot-reloads the new
/// catalog.
pub async fn refresh_models_dev_catalog_cache(
    state: &SqliteDbState,
) -> Result<EffectiveModelsDevCatalog, String> {
    let _guard = refresh_lock().lock().await;
    let providers = fetch_all_providers_from_api(state).await?;
    if !is_valid_providers_object(&providers) {
        return Err("models.dev API returned an empty or invalid providers object".to_string());
    }
    let updated_at = chrono::Utc::now().to_rfc3339();
    save_all_providers_to_cache(&providers, &updated_at)?;
    invalidate_model_catalog_indexes();
    Ok(EffectiveModelsDevCatalog {
        providers,
        source: "cache",
        updated_at: Some(updated_at),
    })
}

pub fn get_default_free_models() -> Vec<FreeModel> {
    let provider_data = get_default_provider_data();
    filter_free_models(OPENCODE_PROVIDER_ID, &provider_data)
}

/// Read multiple providers from the compile-time embedded default data
fn read_providers_batch_from_defaults(
    provider_ids: &[String],
) -> HashMap<String, ProviderModelsData> {
    let all_defaults = get_all_default_providers_data();
    let mut result = HashMap::new();
    for id in provider_ids {
        if let Some(value) = all_defaults.get(id.as_str()).cloned() {
            result.insert(
                id.clone(),
                ProviderModelsData {
                    provider_id: id.clone(),
                    value,
                    updated_at: String::new(),
                },
            );
        }
    }
    result
}

/// Trigger a background refresh of all providers (non-blocking, debounced)
fn trigger_background_refresh(state: &SqliteDbState) {
    if should_skip_refresh() {
        return;
    }
    let db_state = state.clone();
    crate::host::async_runtime::spawn(async move {
        if IS_REFRESHING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            log::info!("[Models Cache] Starting background refresh (cache miss)...");
            mark_refresh_time();
            let result = fetch_and_update_all_providers(&db_state).await;
            IS_REFRESHING.store(false, Ordering::SeqCst);
            match result {
                Ok(count) => {
                    log::info!("[Models Cache] Successfully refreshed {} providers", count)
                }
                Err(e) => log::warn!("[Models Cache] Failed to refresh providers: {}", e),
            }
        }
    });
}

// ============================================================================
// API fetch
// ============================================================================

async fn fetch_all_providers_from_api(state: &SqliteDbState) -> Result<serde_json::Value, String> {
    // models.dev/api.json is 7+ MB uncompressed and can be slow to download.
    // A 30s total timeout cuts the body off mid-transfer; use a per-read idle
    // timeout without an overall deadline, with automatic decompression kept on.
    let client = http_client::client_with_connect_and_read_timeout(state, 30, 30).await?;
    fetch_catalog_json_with_client(&client, MODELS_API_URL).await
}

async fn fetch_catalog_json_with_client(
    client: &reqwest::Client,
    url: &str,
) -> Result<serde_json::Value, String> {
    let response = client.get(url).send().await.map_err(|error| {
        format!(
            "Failed to fetch models API: {}",
            describe_reqwest_error(&error)
        )
    })?;

    if !response.status().is_success() {
        return Err(format!("API error: {}", response.status()));
    }

    let bytes = response.bytes().await.map_err(|error| {
        format!(
            "Failed to read models.dev response body: {}",
            describe_reqwest_error(&error)
        )
    })?;

    serde_json::from_slice(&bytes)
        .map_err(|error| format!("Failed to parse models.dev response JSON: {}", error))
}

/// Include the `source()` chain in a reqwest error message. reqwest folds body
/// read failures into `Kind::Decode`, whose `Display` is always the opaque
/// `error decoding response body`; the real cause (timeout, reset, truncated
/// body) only exists in the source chain.
fn describe_reqwest_error(error: &reqwest::Error) -> String {
    let mut description = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(current) = source {
        let current_description = current.to_string();
        if !description.contains(&current_description) {
            description.push_str(": ");
            description.push_str(&current_description);
        }
        source = current.source();
    }
    description
}

pub async fn fetch_provider_data_from_api(
    state: &SqliteDbState,
) -> Result<serde_json::Value, String> {
    let api_response = fetch_all_providers_from_api(state).await?;
    let opencode_data = api_response
        .get(OPENCODE_PROVIDER_ID)
        .cloned()
        .ok_or_else(|| "opencode channel not found in API response".to_string())?;
    Ok(opencode_data)
}

// ============================================================================
// Filter helpers
// ============================================================================

fn filter_free_models(provider_id: &str, provider_data: &serde_json::Value) -> Vec<FreeModel> {
    let mut free_models = Vec::new();

    let provider_name = provider_data
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown")
        .to_string();

    let models_obj = match provider_data.get("models").and_then(|v| v.as_object()) {
        Some(obj) => obj,
        None => return free_models,
    };

    for_each_active_model_with_modes(
        models_obj,
        |model_id, model_name, model_obj, base_model_id, experimental_mode, mode_obj| {
            if is_model_free_with_mode(model_obj, mode_obj) {
                free_models.push(FreeModel {
                    id: model_id,
                    name: model_name,
                    provider_id: provider_id.to_string(),
                    provider_name: provider_name.clone(),
                    context: model_context_limit(model_obj),
                    base_model_id,
                    experimental_mode,
                });
            }
        },
    );

    free_models
}

fn model_name_from_value(model_id: &str, model_obj: &serde_json::Value) -> String {
    model_obj
        .get("name")
        .and_then(|value| value.as_str())
        .unwrap_or(model_id)
        .to_string()
}

fn model_status(model_obj: &serde_json::Value) -> Option<&str> {
    model_obj.get("status").and_then(|value| value.as_str())
}

fn model_context_limit(model_obj: &serde_json::Value) -> Option<i64> {
    model_obj
        .get("limit")
        .and_then(|limit| limit.as_object())
        .and_then(|limit| limit.get("context"))
        .and_then(|value| value.as_i64())
}

fn model_output_limit(model_obj: &serde_json::Value) -> Option<i64> {
    model_obj
        .get("limit")
        .and_then(|limit| limit.as_object())
        .and_then(|limit| limit.get("output"))
        .and_then(|value| value.as_i64())
}

fn format_experimental_mode_name(mode: &str) -> String {
    let mut chars = mode.chars();
    match chars.next() {
        Some(first) => {
            let mut result = String::new();
            result.extend(first.to_uppercase());
            result.push_str(chars.as_str());
            result
        }
        None => mode.to_string(),
    }
}

fn for_each_active_model_with_modes<F>(
    models_obj: &serde_json::Map<String, serde_json::Value>,
    mut visit: F,
) where
    F: FnMut(
        String,
        String,
        &serde_json::Value,
        Option<String>,
        Option<String>,
        Option<&serde_json::Value>,
    ),
{
    for (model_id, model_obj) in models_obj {
        if model_status(model_obj) == Some(MODEL_STATUS_DEPRECATED) {
            continue;
        }

        let model_name = model_name_from_value(model_id, model_obj);
        visit(
            model_id.clone(),
            model_name.clone(),
            model_obj,
            None,
            None,
            None,
        );

        let Some(modes_obj) = model_obj
            .get("experimental")
            .and_then(|experimental| experimental.get("modes"))
            .and_then(|modes| modes.as_object())
        else {
            continue;
        };

        for (mode, mode_obj) in modes_obj {
            let virtual_model_id = format!("{}-{}", model_id, mode);
            if models_obj.contains_key(&virtual_model_id) {
                continue;
            }

            let mode_status = mode_obj.get("status").and_then(|value| value.as_str());
            if mode_status == Some(MODEL_STATUS_DEPRECATED) {
                continue;
            }

            visit(
                virtual_model_id,
                format!("{} {}", model_name, format_experimental_mode_name(mode)),
                model_obj,
                Some(model_id.clone()),
                Some(mode.clone()),
                Some(mode_obj),
            );
        }
    }
}

fn is_cache_expired(updated_at: &str) -> bool {
    match chrono::DateTime::parse_from_rfc3339(updated_at) {
        Ok(datetime) => {
            let now = chrono::Utc::now();
            let duration = now.signed_duration_since(datetime);
            duration.num_hours() >= CACHE_DURATION_HOURS as i64
        }
        Err(_) => true,
    }
}

/// Check 30-second debounce window
fn should_skip_refresh() -> bool {
    if let Ok(guard) = LAST_REFRESH.lock() {
        if let Some(last) = *guard {
            return last.elapsed().as_secs() < MIN_REFRESH_INTERVAL_SECS;
        }
    }
    false
}

fn mark_refresh_time() {
    if let Ok(mut guard) = LAST_REFRESH.lock() {
        *guard = Some(Instant::now());
    }
}

// ============================================================================
// Public read / write API  (signatures unchanged)
// ============================================================================

pub async fn read_provider_models_from_db(
    _state: &SqliteDbState,
    provider_id: &str,
) -> Result<Option<ProviderModelsData>, String> {
    Ok(read_provider_from_cache(provider_id))
}

pub async fn save_provider_models_to_db(
    _state: &SqliteDbState,
    data: &ProviderModelsData,
) -> Result<(), String> {
    let mut cache = read_cache_file().unwrap_or_else(|| ModelsCache {
        providers: serde_json::json!({}),
        updated_at: String::new(),
        seeded: false,
    });

    if let Some(obj) = cache.providers.as_object_mut() {
        obj.insert(data.provider_id.clone(), data.value.clone());
    }
    cache.updated_at = data.updated_at.clone();
    write_cache_file(&cache)
}

async fn save_all_provider_models(
    _all_providers: &serde_json::Value,
    updated_at: &str,
) -> Result<usize, String> {
    save_all_providers_to_cache(_all_providers, updated_at)
}

// ============================================================================
// Cache logic
// ============================================================================

pub async fn get_free_models(
    state: &SqliteDbState,
    force_refresh: bool,
) -> Result<(Vec<FreeModel>, bool, Option<String>), String> {
    if !force_refresh {
        if let Some(cached_data) = read_provider_from_cache(OPENCODE_PROVIDER_ID) {
            if !is_cache_expired(&cached_data.updated_at) {
                let free_models = filter_free_models(OPENCODE_PROVIDER_ID, &cached_data.value);
                return Ok((free_models, true, Some(cached_data.updated_at)));
            }

            let cached_models = filter_free_models(OPENCODE_PROVIDER_ID, &cached_data.value);
            let updated_at = cached_data.updated_at.clone();
            log::info!(
                "[Models Cache] Cache expired (updated_at: {}), returning {} stale models",
                updated_at,
                cached_models.len()
            );

            trigger_background_refresh(state);

            return Ok((cached_models, true, Some(updated_at)));
        }

        // Cache does not exist: return defaults immediately, refresh in background
        log::info!(
            "[Models Cache] No cache found, returning default models and triggering background refresh"
        );
        trigger_background_refresh(state);
        return Ok((get_default_free_models(), false, None));
    }

    // force_refresh=true: sync fetch and report errors
    log::info!("[Models Cache] Fetching all providers from API (force_refresh=true)");
    fetch_and_update_all_providers(state).await?;

    match read_provider_from_cache(OPENCODE_PROVIDER_ID) {
        Some(data) => {
            let free_models = filter_free_models(OPENCODE_PROVIDER_ID, &data.value);
            if free_models.is_empty() {
                Ok((get_default_free_models(), false, None))
            } else {
                Ok((free_models, false, None))
            }
        }
        _ => Ok((get_default_free_models(), false, None)),
    }
}

async fn fetch_and_update_all_providers(state: &SqliteDbState) -> Result<usize, String> {
    let _guard = refresh_lock().lock().await;
    let all_providers = fetch_all_providers_from_api(state).await?;

    let final_providers = if all_providers
        .as_object()
        .map(|m| m.is_empty())
        .unwrap_or(true)
    {
        log::warn!("[Models Cache] API returned empty providers, using default data");
        get_all_default_providers_data()
    } else {
        all_providers
    };

    if let Some(providers_obj) = final_providers.as_object() {
        log::info!(
            "[Models Cache] Saving {} providers to cache file",
            providers_obj.len()
        );
    }

    let updated_at = chrono::Utc::now().to_rfc3339();
    let count = save_all_provider_models(&final_providers, &updated_at).await?;
    invalidate_model_catalog_indexes();
    Ok(count)
}

/// Initialize default provider models cache (called on app startup, synchronous)
pub fn init_default_provider_models() {
    if let Some(cached_data) = read_provider_from_cache(OPENCODE_PROVIDER_ID) {
        log::info!(
            "[Models Cache] Cache already exists (updated_at: {}), skipping initialization",
            cached_data.updated_at
        );
        return;
    }

    log::info!("[Models Cache] No cache found, initializing with default data");
    let all_providers = get_all_default_providers_data();

    match save_seeded_default_providers_to_cache(&all_providers) {
        Ok(count) => log::info!(
            "[Models Cache] Successfully initialized {} providers with default data",
            count
        ),
        Err(e) => log::warn!("[Models Cache] Failed to initialize providers: {}", e),
    }
}

pub async fn get_provider_models_internal(
    _state: &SqliteDbState,
    provider_id: &str,
) -> Result<Option<ProviderModelsData>, String> {
    Ok(read_provider_from_cache(provider_id))
}

// ============================================================================
// Auth.json Reading
// ============================================================================

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct AuthEntry {
    #[serde(rename = "type")]
    auth_type: String,
    key: Option<String>,
    access: Option<String>,
    refresh: Option<String>,
}

/// One row of the V2 `credential` table (`opencode.db`). The secret payload is
/// JSON: `{type:"key", key}` / `{type:"oauth", access, refresh}` /
/// `{type:"external"}`.
#[derive(Debug, Deserialize)]
struct StoredCredentialValue {
    #[serde(rename = "type")]
    credential_type: String,
    key: Option<String>,
    access: Option<String>,
    refresh: Option<String>,
}

fn get_opencode_data_root() -> Result<PathBuf, String> {
    let location = crate::coding::runtime_location::get_opencode_runtime_location_cached();
    crate::coding::session_manager::resolve_opencode_data_root(&location)
}

fn get_auth_json_path() -> Result<PathBuf, String> {
    Ok(get_opencode_data_root()?.join("auth.json"))
}

#[ai_toolbox_rpc_macros::command]
pub fn get_opencode_auth_config_path() -> Result<String, String> {
    let path = get_auth_json_path()?;
    Ok(path.to_string_lossy().to_string())
}

fn read_auth_json_map() -> Result<HashMap<String, AuthEntry>, String> {
    let auth_path = match get_auth_json_path() {
        Ok(path) => path,
        Err(err) => return Err(err),
    };

    if !auth_path.exists() {
        return Ok(HashMap::new());
    }

    let content =
        fs::read_to_string(&auth_path).map_err(|e| format!("Failed to read auth.json: {}", e))?;

    serde_json::from_str(&content).map_err(|e| format!("Failed to parse auth.json: {}", e))
}

/// Read the active credential per integration from the V2 `credential` table.
/// `auth.json` is only a one-shot import source for V2, so channel lists,
/// connectivity fallbacks and sharing must also see the SQLite store. The
/// first row per integration wins: `active` first, then newest, matching the
/// CLI's `resolveConnections(...)[0]`.
fn read_credential_table_entries() -> HashMap<String, AuthEntry> {
    let Ok(data_root) = get_opencode_data_root() else {
        return HashMap::new();
    };
    let database_path = data_root.join("opencode.db");
    if !database_path.exists() {
        return HashMap::new();
    }

    // Read-only: the CLI may hold the database while this runs, and this
    // reader must never create a journal or touch the store.
    let Ok(connection) = rusqlite::Connection::open_with_flags(
        &database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        log::warn!("[Auth] Failed to open OpenCode database for credentials");
        return HashMap::new();
    };
    let Ok(mut statement) = connection.prepare(
        "SELECT integration_id, value FROM credential \
         WHERE integration_id IS NOT NULL \
         ORDER BY active DESC, time_created DESC, id DESC",
    ) else {
        // Older databases have no credential table; that is not an error.
        return HashMap::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return HashMap::new();
    };

    let mut entries = HashMap::new();
    for row in rows.flatten() {
        let (integration_id, raw_value) = row;
        if entries.contains_key(&integration_id) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<StoredCredentialValue>(&raw_value) else {
            continue;
        };
        let entry = match value.credential_type.as_str() {
            "key" => AuthEntry {
                auth_type: "api".to_string(),
                key: value.key,
                access: None,
                refresh: None,
            },
            "oauth" => AuthEntry {
                auth_type: "oauth".to_string(),
                key: None,
                access: value.access,
                refresh: value.refresh,
            },
            "external" => AuthEntry {
                auth_type: "external".to_string(),
                key: None,
                access: None,
                refresh: None,
            },
            _ => continue,
        };
        entries.insert(integration_id, entry);
    }
    entries
}

/// `auth.json` entries merged with the V2 credential table. The credential
/// table wins when both stores know an integration, because that is what the
/// V2 runtime reads.
fn read_auth_map() -> Result<HashMap<String, AuthEntry>, String> {
    let mut auth_map = read_auth_json_map()?;
    for (provider_id, entry) in read_credential_table_entries() {
        auth_map.insert(provider_id, entry);
    }
    Ok(auth_map)
}

fn extract_auth_credential(entry: &AuthEntry) -> Option<String> {
    entry
        .key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            entry
                .access
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
}

pub fn resolve_auth_credential(provider_id: &str) -> Option<String> {
    let auth_map = read_auth_map().ok()?;
    auth_map.get(provider_id).and_then(extract_auth_credential)
}

/// Subscription access/refresh tokens are not portable API keys.
pub fn shareable_auth_key(provider_id: &str) -> Result<(Option<String>, bool), String> {
    let auth_map = read_auth_map()?;
    Ok(shareable_auth_entry(auth_map.get(provider_id)))
}

fn shareable_auth_entry(entry: Option<&AuthEntry>) -> (Option<String>, bool) {
    match entry {
        Some(entry) if matches!(entry.auth_type.as_str(), "api" | "api_key") => (
            entry
                .key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .map(str::to_string),
            false,
        ),
        Some(_) => (None, true),
        None => (None, false),
    }
}

pub fn read_auth_channels() -> Vec<String> {
    let auth_map = match read_auth_map() {
        Ok(map) => map,
        Err(_) => return vec![],
    };

    auth_map.keys().cloned().collect()
}

fn get_official_provider_default_base_url(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "anthropic" => Some("https://api.anthropic.com/v1"),
        "openai" => Some("https://api.openai.com/v1"),
        "google" => Some("https://generativelanguage.googleapis.com/v1beta"),
        _ => None,
    }
}

fn normalize_provider_api_base_url(provider_id: &str, api_url: &str) -> Option<String> {
    let trimmed_api_url = api_url.trim().trim_end_matches('/');
    if trimmed_api_url.is_empty() {
        return get_official_provider_default_base_url(provider_id).map(str::to_string);
    }

    let known_suffixes = [
        "/chat/completions",
        "/responses",
        "/messages",
        "/models",
        "/embeddings",
    ];

    for suffix in known_suffixes {
        if let Some(stripped) = trimmed_api_url.strip_suffix(suffix) {
            if !stripped.trim().is_empty() {
                return Some(stripped.trim_end_matches('/').to_string());
            }
        }
    }

    Some(trimmed_api_url.to_string())
}

pub fn resolve_provider_api_base_url(provider_id: &str) -> Option<String> {
    let api_from_models_cache = read_provider_from_cache(provider_id)
        .or_else(|| read_provider_from_defaults(provider_id))
        .and_then(|provider_data| {
            provider_data
                .value
                .get("api")
                .and_then(|value| value.as_str())
                .and_then(|api_url| normalize_provider_api_base_url(provider_id, api_url))
        });

    api_from_models_cache
        .or_else(|| get_official_provider_default_base_url(provider_id).map(str::to_string))
}

pub fn get_resolved_auth_provider_ids() -> Vec<String> {
    let auth_map = match read_auth_map() {
        Ok(map) => map,
        Err(_) => return Vec::new(),
    };

    let mut provider_ids: Vec<String> = auth_map
        .iter()
        .filter_map(|(provider_id, entry)| {
            if provider_id == OPENCODE_PROVIDER_ID {
                return None;
            }

            if extract_auth_credential(entry).is_none() {
                return None;
            }

            if resolve_provider_api_base_url(provider_id).is_none() {
                return None;
            }

            Some(provider_id.clone())
        })
        .collect();

    provider_ids.sort();
    provider_ids
}

// ============================================================================
// Unified Models API
// ============================================================================

fn is_model_free_with_mode(
    model_obj: &serde_json::Value,
    mode_obj: Option<&serde_json::Value>,
) -> bool {
    let base_cost = model_obj.get("cost").and_then(|cost| cost.as_object());
    let mode_cost = mode_obj
        .and_then(|mode| mode.get("cost"))
        .and_then(|cost| cost.as_object());

    let cost_value = |key: &str| {
        mode_cost
            .and_then(|cost| cost.get(key))
            .or_else(|| base_cost.and_then(|cost| cost.get(key)))
            .and_then(|value| value.as_f64())
            .unwrap_or(-1.0)
    };

    cost_value("input") == 0.0 && cost_value("output") == 0.0
}

fn push_unified_model_option(
    provider_models: &mut Vec<UnifiedModelOption>,
    provider_id: &str,
    provider_name: &str,
    model_id: String,
    model_name: String,
    base_model_id: Option<String>,
    experimental_mode: Option<String>,
    model_obj: &serde_json::Value,
    mode_obj: Option<&serde_json::Value>,
) {
    let is_free = is_model_free_with_mode(model_obj, mode_obj);
    let display_name = if provider_id == OPENCODE_PROVIDER_ID && is_free {
        format!("{} / {} (Free)", provider_name, model_name)
    } else {
        format!("{} / {}", provider_name, model_name)
    };

    provider_models.push(UnifiedModelOption {
        id: format!("{}/{}", provider_id, model_id),
        display_name,
        provider_id: provider_id.to_string(),
        model_id,
        is_free,
        base_model_id,
        experimental_mode,
    });
}

fn push_official_model_option(
    official_models_list: &mut Vec<OfficialModel>,
    provider_id: &str,
    model_id: String,
    model_name: String,
    model_obj: &serde_json::Value,
    mode_obj: Option<&serde_json::Value>,
) {
    let status = mode_obj
        .and_then(|mode| mode.get("status"))
        .and_then(|value| value.as_str())
        .or_else(|| model_status(model_obj))
        .map(String::from);

    official_models_list.push(OfficialModel {
        id: model_id,
        name: model_name,
        context: model_context_limit(model_obj),
        output: model_output_limit(model_obj),
        is_free: provider_id == OPENCODE_PROVIDER_ID
            && is_model_free_with_mode(model_obj, mode_obj),
        status,
    });
}

fn apply_model_filters(
    models: Vec<UnifiedModelOption>,
    custom_providers: Option<&IndexMap<String, OpenCodeProvider>>,
) -> Vec<UnifiedModelOption> {
    let providers = match custom_providers {
        Some(p) => p,
        None => return models,
    };

    models
        .into_iter()
        .filter(|model| {
            let provider = match providers.get(&model.provider_id) {
                Some(p) => p,
                None => return true,
            };

            if let Some(whitelist) = &provider.whitelist {
                return whitelist.iter().any(|id| id == &model.model_id);
            }

            if let Some(blacklist) = &provider.blacklist {
                return !blacklist.iter().any(|id| id == &model.model_id);
            }

            true
        })
        .collect()
}

pub async fn get_unified_models(
    state: &SqliteDbState,
    custom_providers: Option<&IndexMap<String, OpenCodeProvider>>,
    auth_channels: &[String],
) -> Vec<UnifiedModelOption> {
    let mut models: Vec<UnifiedModelOption> = Vec::new();

    let has_opencode_auth = auth_channels.contains(&OPENCODE_PROVIDER_ID.to_string());
    let mut official_provider_ids = auth_channels.to_vec();

    if !has_opencode_auth {
        official_provider_ids.retain(|id| id != OPENCODE_PROVIDER_ID);
    }

    let mut official_models = read_providers_batch(&official_provider_ids);

    if official_models.is_empty() && !official_provider_ids.is_empty() && !is_cache_initialized() {
        official_models = read_providers_batch_from_defaults(&official_provider_ids);
        trigger_background_refresh(state);
    }

    let mut merged_auth_providers: HashSet<String> = HashSet::new();

    // 1. Process custom providers (merge with auth if id matches)
    if let Some(providers) = custom_providers {
        for (provider_id, provider) in providers {
            let provider_name = provider.name.as_deref().unwrap_or(provider_id);
            let mut provider_models: Vec<UnifiedModelOption> = Vec::new();
            let mut custom_model_ids: HashSet<String> = HashSet::new();

            for (model_id, model) in &provider.models {
                let model_name = model.name.as_deref().unwrap_or(model_id);
                custom_model_ids.insert(format!("{}/{}", provider_id, model_id));

                provider_models.push(UnifiedModelOption {
                    id: format!("{}/{}", provider_id, model_id),
                    display_name: format!("{} / {}", provider_name, model_name),
                    provider_id: provider_id.clone(),
                    model_id: model_id.clone(),
                    is_free: false,
                    base_model_id: None,
                    experimental_mode: None,
                });
            }

            if let Some(official_data) = official_models.get(provider_id) {
                merged_auth_providers.insert(provider_id.clone());

                if let Some(models_obj) = official_data
                    .value
                    .get("models")
                    .and_then(|m| m.as_object())
                {
                    for_each_active_model_with_modes(
                        models_obj,
                        |model_id,
                         model_name,
                         model_obj,
                         base_model_id,
                         experimental_mode,
                         mode_obj| {
                            let full_id = format!("{}/{}", provider_id, model_id);

                            if custom_model_ids.contains(&full_id) {
                                return;
                            }

                            push_unified_model_option(
                                &mut provider_models,
                                provider_id,
                                provider_name,
                                model_id,
                                model_name,
                                base_model_id,
                                experimental_mode,
                                model_obj,
                                mode_obj,
                            );
                        },
                    );
                }
            }

            provider_models.sort_by(|a, b| a.display_name.cmp(&b.display_name));
            models.extend(provider_models);
        }
    }

    // 2. Add auth providers that don't have custom config
    for (provider_id, official_data) in &official_models {
        if merged_auth_providers.contains(provider_id) {
            continue;
        }

        let provider_name = official_data
            .value
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or(provider_id);

        let mut provider_models: Vec<UnifiedModelOption> = Vec::new();

        if let Some(models_obj) = official_data
            .value
            .get("models")
            .and_then(|m| m.as_object())
        {
            for_each_active_model_with_modes(
                models_obj,
                |model_id, model_name, model_obj, base_model_id, experimental_mode, mode_obj| {
                    push_unified_model_option(
                        &mut provider_models,
                        provider_id,
                        provider_name,
                        model_id,
                        model_name,
                        base_model_id,
                        experimental_mode,
                        model_obj,
                        mode_obj,
                    );
                },
            );
        }

        provider_models.sort_by(|a, b| a.display_name.cmp(&b.display_name));
        models.extend(provider_models);
    }

    // 3. Add free models if opencode is not in auth
    if !has_opencode_auth {
        match get_free_models(state, false).await {
            Ok((free_models, _, _)) => {
                let mut free_vec: Vec<UnifiedModelOption> = Vec::new();
                for free_model in free_models {
                    free_vec.push(UnifiedModelOption {
                        id: format!("{}/{}", free_model.provider_id, free_model.id),
                        display_name: format!(
                            "{} / {} (Free)",
                            free_model.provider_name, free_model.name
                        ),
                        provider_id: free_model.provider_id,
                        model_id: free_model.id,
                        is_free: true,
                        base_model_id: free_model.base_model_id,
                        experimental_mode: free_model.experimental_mode,
                    });
                }
                free_vec.sort_by(|a, b| a.display_name.cmp(&b.display_name));
                models.extend(free_vec);
            }
            Err(e) => {
                eprintln!("Failed to load free models: {}", e);
            }
        }
    }

    apply_model_filters(models, custom_providers)
}

// ============================================================================
// Official Auth Providers API
// ============================================================================

pub async fn get_auth_providers_data(
    state: &SqliteDbState,
    custom_providers: Option<&IndexMap<String, OpenCodeProvider>>,
) -> GetAuthProvidersResponse {
    let auth_channels = read_auth_channels();
    let resolved_auth_provider_ids = get_resolved_auth_provider_ids();

    let custom_provider_ids: Vec<String> = custom_providers
        .map(|p| p.keys().cloned().collect())
        .unwrap_or_default();

    let mut custom_model_ids: HashSet<String> = HashSet::new();
    if let Some(providers) = custom_providers {
        for (provider_id, provider) in providers {
            for model_id in provider.models.keys() {
                custom_model_ids.insert(format!("{}/{}", provider_id, model_id));
            }
        }
    }

    let official_provider_ids: Vec<String> = auth_channels
        .into_iter()
        .filter(|id| id != OPENCODE_PROVIDER_ID)
        .collect();

    let mut official_models = read_providers_batch(&official_provider_ids);

    if official_models.is_empty() && !official_provider_ids.is_empty() && !is_cache_initialized() {
        official_models = read_providers_batch_from_defaults(&official_provider_ids);
        trigger_background_refresh(state);
    }

    let mut standalone_providers: Vec<OfficialProvider> = Vec::new();
    let mut merged_models: HashMap<String, Vec<OfficialModel>> = HashMap::new();

    for (provider_id, official_data) in &official_models {
        let provider_name = official_data
            .value
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or(provider_id)
            .to_string();

        let mut official_models_list: Vec<OfficialModel> = Vec::new();

        if let Some(models_obj) = official_data
            .value
            .get("models")
            .and_then(|m| m.as_object())
        {
            for_each_active_model_with_modes(
                models_obj,
                |model_id, model_name, model_obj, _base_model_id, _experimental_mode, mode_obj| {
                    let full_id = format!("{}/{}", provider_id, model_id);

                    if custom_model_ids.contains(&full_id) {
                        return;
                    }

                    push_official_model_option(
                        &mut official_models_list,
                        provider_id,
                        model_id,
                        model_name,
                        model_obj,
                        mode_obj,
                    );
                },
            );
        }

        official_models_list.sort_by(|a, b| a.name.cmp(&b.name));

        if custom_provider_ids.contains(provider_id) {
            if !official_models_list.is_empty() {
                merged_models.insert(provider_id.clone(), official_models_list);
            }
        } else {
            standalone_providers.push(OfficialProvider {
                id: provider_id.clone(),
                name: provider_name,
                models: official_models_list,
            });
        }
    }

    standalone_providers.sort_by(|a, b| a.name.cmp(&b.name));

    GetAuthProvidersResponse {
        standalone_providers,
        merged_models,
        resolved_auth_provider_ids,
        custom_provider_ids,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn effective_catalog_prefers_valid_cache_and_falls_back_to_bundled() {
        let cached = effective_catalog_from_cache(Some(ModelsCache {
            providers: json!({ "anthropic": { "models": {} } }),
            updated_at: "2026-12-16T00:00:00Z".to_string(),
            seeded: false,
        }))
        .expect("valid cache should resolve");
        assert_eq!(cached.source, "cache");
        assert_eq!(cached.updated_at.as_deref(), Some("2026-12-16T00:00:00Z"));
        assert!(cached.providers.get("anthropic").is_some());

        let empty_providers = effective_catalog_from_cache(Some(ModelsCache {
            providers: json!({}),
            updated_at: "2026-12-16T00:00:00Z".to_string(),
            seeded: false,
        }))
        .expect("empty cache should fall back to bundled defaults");
        assert_eq!(empty_providers.source, "bundled");
        assert!(empty_providers.updated_at.is_none());
        assert!(empty_providers.providers.as_object().is_some_and(|m| !m.is_empty()));

        let missing_updated_at = effective_catalog_from_cache(Some(ModelsCache {
            providers: json!({ "anthropic": {} }),
            updated_at: "   ".to_string(),
            seeded: false,
        }))
        .expect("cache without updated_at should fall back");
        assert_eq!(missing_updated_at.source, "bundled");

        let bundled = effective_catalog_from_cache(None).expect("bundled fallback");
        assert_eq!(bundled.source, "bundled");
        assert!(bundled.updated_at.is_none());

        let loaded = load_effective_models_dev_catalog().expect("effective catalog");
        assert_eq!(loaded.source, "bundled");
        assert!(loaded.updated_at.is_none());
    }

    #[test]
    fn seeded_cache_is_reported_as_bundled_until_a_real_fetch() {
        // First-startup seeding writes bundled data with `seeded: true`; it must
        // not masquerade as a fresh remote cache.
        let seeded = effective_catalog_from_cache(Some(ModelsCache {
            providers: json!({ "anthropic": { "models": {} } }),
            updated_at: String::new(),
            seeded: true,
        }))
        .expect("seeded cache resolves through the bundled fallback");
        assert_eq!(seeded.source, "bundled");
        assert!(seeded.updated_at.is_none());

        // Even a seeded entry carrying a timestamp stays bundled.
        let seeded_with_timestamp = effective_catalog_from_cache(Some(ModelsCache {
            providers: json!({ "anthropic": { "models": {} } }),
            updated_at: "2026-12-16T00:00:00Z".to_string(),
            seeded: true,
        }))
        .expect("seeded cache with timestamp still falls back");
        assert_eq!(seeded_with_timestamp.source, "bundled");
        assert!(seeded_with_timestamp.updated_at.is_none());

        // Legacy cache files without the `seeded` field deserialize as false and
        // keep reporting cache when they carry a real timestamp.
        let legacy: ModelsCache = serde_json::from_value(json!({
            "providers": { "anthropic": { "models": {} } },
            "updated_at": "2026-12-16T00:00:00Z"
        }))
        .expect("legacy cache deserializes");
        assert!(!legacy.seeded);
        let from_legacy = effective_catalog_from_cache(Some(legacy)).expect("legacy cache");
        assert_eq!(from_legacy.source, "cache");
        assert_eq!(from_legacy.updated_at.as_deref(), Some("2026-12-16T00:00:00Z"));

        // An empty updated_at is treated as expired, so startup still triggers
        // a background refresh and never blocks on the seeds.
        assert!(is_cache_expired(""));
    }

    #[test]
    fn sharing_only_exports_api_key_auth_and_never_oauth_tokens() {
        let api: AuthEntry =
            serde_json::from_value(json!({ "type": "api", "key": "test-api-key" })).unwrap();
        assert_eq!(
            shareable_auth_entry(Some(&api)),
            (Some("test-api-key".to_string()), false)
        );
        let oauth: AuthEntry = serde_json::from_value(json!({ "type": "oauth", "key": "not-an-api-key", "access": "access-secret", "refresh": "refresh-secret" })).unwrap();
        assert_eq!(shareable_auth_entry(Some(&oauth)), (None, true));
        assert_eq!(shareable_auth_entry(None), (None, false));
    }

    #[test]
    fn credential_rows_map_to_the_same_auth_shapes_as_auth_json() {
        let key: StoredCredentialValue =
            serde_json::from_value(json!({ "type": "key", "key": "sk-db" })).unwrap();
        assert_eq!(key.credential_type, "key");
        assert_eq!(key.key.as_deref(), Some("sk-db"));

        let oauth: StoredCredentialValue = serde_json::from_value(
            json!({ "type": "oauth", "access": "access-secret", "refresh": "refresh-secret" }),
        )
        .unwrap();
        assert_eq!(oauth.credential_type, "oauth");
        assert_eq!(oauth.access.as_deref(), Some("access-secret"));
        assert_eq!(oauth.refresh.as_deref(), Some("refresh-secret"));

        // External credentials have no readable secret and must not look like API keys.
        let external: StoredCredentialValue =
            serde_json::from_value(json!({ "type": "external", "methodID": "device" })).unwrap();
        assert!(external.key.is_none());
        assert!(external.access.is_none());
    }

    fn collect_model_ids_and_names(provider_data: &serde_json::Value) -> Vec<(String, String)> {
        let models_obj = provider_data
            .get("models")
            .and_then(|models| models.as_object())
            .expect("models object");

        let mut collected = Vec::new();
        for_each_active_model_with_modes(models_obj, |model_id, model_name, _, _, _, _| {
            collected.push((model_id, model_name));
        });

        collected
    }

    #[test]
    fn experimental_modes_expand_to_virtual_models() {
        let provider_data = json!({
            "name": "OpenCode Zen",
            "models": {
                "gpt-5.5": {
                    "name": "GPT-5.5",
                    "status": "active",
                    "cost": {
                        "input": 5.0,
                        "output": 30.0,
                        "cache_read": 0.5
                    },
                    "limit": {
                        "context": 1_050_000,
                        "output": 128_000
                    },
                    "experimental": {
                        "modes": {
                            "fast": {
                                "cost": {
                                    "input": 12.5,
                                    "output": 75.0,
                                    "cache_read": 1.25
                                },
                                "provider": {
                                    "body": {
                                        "service_tier": "priority"
                                    }
                                }
                            },
                            "preview-mode": {
                                "cost": {
                                    "input": 15.0,
                                    "output": 90.0,
                                    "cache_read": 1.5
                                }
                            }
                        }
                    }
                }
            }
        });
        let models_obj = provider_data
            .get("models")
            .and_then(|models| models.as_object())
            .expect("models object");

        let mut collected = Vec::new();
        for_each_active_model_with_modes(
            models_obj,
            |model_id, model_name, model_obj, _base_model_id, _experimental_mode, mode_obj| {
                collected.push((
                    model_id,
                    model_name,
                    model_context_limit(model_obj),
                    is_model_free_with_mode(model_obj, mode_obj),
                ));
            },
        );

        assert_eq!(
            collected,
            vec![
                (
                    "gpt-5.5".to_string(),
                    "GPT-5.5".to_string(),
                    Some(1_050_000),
                    false,
                ),
                (
                    "gpt-5.5-fast".to_string(),
                    "GPT-5.5 Fast".to_string(),
                    Some(1_050_000),
                    false,
                ),
                (
                    "gpt-5.5-preview-mode".to_string(),
                    "GPT-5.5 Preview-mode".to_string(),
                    Some(1_050_000),
                    false,
                ),
            ]
        );
    }

    #[test]
    fn experimental_modes_skip_deprecated_base_and_deprecated_fast() {
        let provider_data = json!({
            "models": {
                "deprecated-base": {
                    "name": "Deprecated Base",
                    "status": "deprecated",
                    "experimental": {
                        "modes": {
                            "fast": {}
                        }
                    }
                },
                "active-base": {
                    "name": "Active Base",
                    "experimental": {
                        "modes": {
                            "fast": {
                                "status": "deprecated"
                            }
                        }
                    }
                }
            }
        });

        assert_eq!(
            collect_model_ids_and_names(&provider_data),
            vec![("active-base".to_string(), "Active Base".to_string())]
        );
    }

    #[test]
    fn experimental_fast_does_not_duplicate_existing_real_model() {
        let provider_data = json!({
            "models": {
                "gpt-5.5": {
                    "name": "GPT-5.5",
                    "experimental": {
                        "modes": {
                            "fast": {}
                        }
                    }
                },
                "gpt-5.5-fast": {
                    "name": "GPT-5.5 Fast Real"
                }
            }
        });

        assert_eq!(
            collect_model_ids_and_names(&provider_data),
            vec![
                ("gpt-5.5".to_string(), "GPT-5.5".to_string()),
                ("gpt-5.5-fast".to_string(), "GPT-5.5 Fast Real".to_string(),),
            ]
        );
    }

    #[test]
    fn experimental_fast_cost_overrides_base_cost_for_free_detection() {
        let provider_data = json!({
            "name": "OpenCode Zen",
            "models": {
                "paid-base-free-fast": {
                    "name": "Paid Base Free Fast",
                    "cost": {
                        "input": 1.0,
                        "output": 2.0
                    },
                    "experimental": {
                        "modes": {
                            "fast": {
                                "cost": {
                                    "input": 0.0,
                                    "output": 0.0
                                }
                            }
                        }
                    }
                },
                "free-base-paid-fast": {
                    "name": "Free Base Paid Fast",
                    "cost": {
                        "input": 0.0,
                        "output": 0.0
                    },
                    "experimental": {
                        "modes": {
                            "fast": {
                                "cost": {
                                    "input": 1.0,
                                    "output": 2.0
                                }
                            }
                        }
                    }
                }
            }
        });

        let free_model_ids: Vec<String> = filter_free_models(OPENCODE_PROVIDER_ID, &provider_data)
            .into_iter()
            .map(|model| model.id)
            .collect();

        assert_eq!(
            free_model_ids,
            vec![
                "paid-base-free-fast-fast".to_string(),
                "free-base-paid-fast".to_string(),
            ]
        );
    }

    #[test]
    fn model_filters_apply_to_virtual_fast_model_ids() {
        let models = vec![
            UnifiedModelOption {
                id: "openai/gpt-5.5".to_string(),
                display_name: "OpenAI / GPT-5.5".to_string(),
                provider_id: "openai".to_string(),
                model_id: "gpt-5.5".to_string(),
                is_free: false,
                base_model_id: None,
                experimental_mode: None,
            },
            UnifiedModelOption {
                id: "openai/gpt-5.5-fast".to_string(),
                display_name: "OpenAI / GPT-5.5 Fast".to_string(),
                provider_id: "openai".to_string(),
                model_id: "gpt-5.5-fast".to_string(),
                is_free: false,
                base_model_id: Some("gpt-5.5".to_string()),
                experimental_mode: Some("fast".to_string()),
            },
        ];

        let mut providers = IndexMap::new();
        providers.insert(
            "openai".to_string(),
            OpenCodeProvider {
                api: None,
                env: None,
                id: None,
                npm: None,
                name: None,
                options: None,
                models: IndexMap::new(),
                whitelist: Some(vec!["gpt-5.5".to_string()]),
                blacklist: None,
                extra: serde_json::Map::new(),
            },
        );

        let filtered_ids: Vec<String> = apply_model_filters(models.clone(), Some(&providers))
            .into_iter()
            .map(|model| model.model_id)
            .collect();
        assert_eq!(filtered_ids, vec!["gpt-5.5"]);

        providers.get_mut("openai").unwrap().whitelist = Some(vec!["gpt-5.5-fast".to_string()]);
        let filtered_ids: Vec<String> = apply_model_filters(models.clone(), Some(&providers))
            .into_iter()
            .map(|model| model.model_id)
            .collect();
        assert_eq!(filtered_ids, vec!["gpt-5.5-fast"]);

        providers.get_mut("openai").unwrap().whitelist = None;
        providers.get_mut("openai").unwrap().blacklist = Some(vec!["gpt-5.5-fast".to_string()]);
        let filtered_ids: Vec<String> = apply_model_filters(models, Some(&providers))
            .into_iter()
            .map(|model| model.model_id)
            .collect();
        assert_eq!(filtered_ids, vec!["gpt-5.5"]);
    }

    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write as _;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    fn direct_proxy_db_state() -> SqliteDbState {
        let db_state = SqliteDbState::in_memory_for_test().expect("in-memory db");
        let mut settings = crate::settings::store::load_settings_from_sqlite_state(&db_state)
            .expect("load settings");
        settings.proxy_mode = "direct".to_string();
        crate::settings::store::save_settings_to_sqlite_state(&db_state, &settings)
            .expect("save settings");
        db_state
    }

    async fn read_request_head(socket: &mut TcpStream) {
        let mut received = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !received.windows(4).any(|window| window == b"\r\n\r\n") {
            let bytes_read = socket.read(&mut buffer).await.expect("read request head");
            if bytes_read == 0 {
                break;
            }
            received.extend_from_slice(&buffer[..bytes_read]);
        }
    }

    async fn spawn_catalog_mock_server<Handler, HandlerFuture>(handler: Handler) -> String
    where
        Handler: Fn(TcpStream) -> HandlerFuture + Send + Sync + 'static,
        HandlerFuture: std::future::Future<Output = ()> + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let address = listener.local_addr().expect("mock server address");
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let connection = handler(socket);
                tokio::spawn(connection);
            }
        });
        format!("http://{}/api.json", address)
    }

    async fn direct_catalog_client(
        connect_timeout_secs: u64,
        read_timeout_secs: u64,
    ) -> reqwest::Client {
        let db_state = direct_proxy_db_state();
        http_client::client_with_connect_and_read_timeout(
            &db_state,
            connect_timeout_secs,
            read_timeout_secs,
        )
        .await
        .expect("create direct catalog client")
    }

    #[tokio::test]
    async fn fetch_catalog_json_parses_valid_response() {
        let url = spawn_catalog_mock_server(|mut socket| async move {
            read_request_head(&mut socket).await;
            let body = r#"{"openai":{"models":{}}}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.expect("write head");
            socket.write_all(body.as_bytes()).await.expect("write body");
            let _ = socket.shutdown().await;
        })
        .await;

        let client = direct_catalog_client(5, 5).await;
        let catalog = fetch_catalog_json_with_client(&client, &url)
            .await
            .expect("valid JSON should parse");
        assert_eq!(catalog, json!({ "openai": { "models": {} } }));
    }

    #[tokio::test]
    async fn fetch_catalog_json_reports_truncated_body_with_underlying_cause() {
        let url = spawn_catalog_mock_server(|mut socket| async move {
            read_request_head(&mut socket).await;
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n";
            socket.write_all(head.as_bytes()).await.expect("write head");
            socket
                .write_all(b"{\"openai\":")
                .await
                .expect("write partial body");
            let _ = socket.shutdown().await;
        })
        .await;

        let client = direct_catalog_client(5, 5).await;
        let error = fetch_catalog_json_with_client(&client, &url)
            .await
            .expect_err("truncated body must fail");
        assert!(
            error.starts_with("Failed to read models.dev response body:"),
            "unexpected error: {error}"
        );
        assert!(
            error.contains("error decoding response body: "),
            "expected reqwest source chain, got: {error}"
        );
    }

    #[tokio::test]
    async fn fetch_catalog_json_times_out_when_body_stalls() {
        let url = spawn_catalog_mock_server(|mut socket| async move {
            read_request_head(&mut socket).await;
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n";
            socket.write_all(head.as_bytes()).await.expect("write head");
            socket
                .write_all(b"{\"openai\":")
                .await
                .expect("write partial body");
            tokio::time::sleep(Duration::from_millis(2500)).await;
        })
        .await;

        let client = direct_catalog_client(5, 1).await;
        let error = fetch_catalog_json_with_client(&client, &url)
            .await
            .expect_err("stalled body must fail");
        assert!(
            error.starts_with("Failed to read models.dev response body:"),
            "unexpected error: {error}"
        );
        assert!(
            error.contains("operation timed out"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn fetch_catalog_json_keeps_slow_but_flowing_body_alive() {
        let body: &'static [u8] = br#"{"openai":{"models":{}}}"#;
        let url = spawn_catalog_mock_server(move |mut socket| async move {
            read_request_head(&mut socket).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.expect("write head");
            for chunk in body.chunks(6) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                socket.write_all(chunk).await.expect("write chunk");
            }
            let _ = socket.shutdown().await;
        })
        .await;

        let client = direct_catalog_client(5, 1).await;
        let started = Instant::now();
        let catalog = fetch_catalog_json_with_client(&client, &url)
            .await
            .expect("steady streaming body must succeed despite exceeding read timeout in total");
        assert_eq!(catalog, json!({ "openai": { "models": {} } }));
        assert!(
            started.elapsed() > Duration::from_secs(1),
            "transfer should have spanned longer than the read timeout"
        );
    }

    #[tokio::test]
    async fn fetch_catalog_json_reports_invalid_json_separately_from_body_read() {
        let url = spawn_catalog_mock_server(|mut socket| async move {
            read_request_head(&mut socket).await;
            let body = "not json";
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.expect("write head");
            socket.write_all(body.as_bytes()).await.expect("write body");
            let _ = socket.shutdown().await;
        })
        .await;

        let client = direct_catalog_client(5, 5).await;
        let error = fetch_catalog_json_with_client(&client, &url)
            .await
            .expect_err("invalid JSON must fail");
        assert!(
            error.starts_with("Failed to parse models.dev response JSON:"),
            "unexpected error: {error}"
        );
        assert!(
            error.contains("expected ident"),
            "unexpected error: {error}"
        );
        assert!(
            error.contains("line 1 column 2"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn fetch_catalog_json_decodes_gzip_response() {
        let json_body: &'static [u8] = br#"{"openai":{"models":{}}}"#;
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(json_body).expect("compress catalog JSON");
        let compressed_body = std::sync::Arc::new(encoder.finish().expect("finish gzip stream"));
        let url = spawn_catalog_mock_server(move |mut socket| {
            let compressed_body = std::sync::Arc::clone(&compressed_body);
            async move {
                read_request_head(&mut socket).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    compressed_body.len()
                );
                socket.write_all(head.as_bytes()).await.expect("write head");
                socket
                    .write_all(&compressed_body)
                    .await
                    .expect("write gzip body");
                let _ = socket.shutdown().await;
            }
        })
        .await;

        let client = direct_catalog_client(5, 5).await;
        let catalog = fetch_catalog_json_with_client(&client, &url)
            .await
            .expect("gzip response should be decoded automatically");
        assert_eq!(catalog, json!({ "openai": { "models": {} } }));
    }
}
