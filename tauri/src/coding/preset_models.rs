use crate::coding::open_code::free_models;
use crate::db::SqliteDbState;
use crate::http_client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

const CACHE_FILE_NAME: &str = "preset_models.json";
const NON_CHAT_CACHE_FILE_NAME: &str = "non_chat_preset_models.json";

/// Unique suffix source for temporary cache files.
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Bundled preset models JSON (compile-time embedded from resources/)
const DEFAULT_PRESET_MODELS_JSON: &str = include_str!("../../resources/preset_models.json");
const DEFAULT_NON_CHAT_PRESET_MODELS_JSON: &str =
    include_str!("../../resources/non_chat_preset_models.json");

pub const PRESET_MODELS_REMOTE_URL: &str =
    "https://raw.githubusercontent.com/coulsontl/ai-toolbox/main/tauri/resources/preset_models.json";
pub const PRESET_MODELS_MIRROR_URL: &str =
    "https://cdn.jsdelivr.net/gh/coulsontl/ai-toolbox@main/tauri/resources/preset_models.json";
pub const NON_CHAT_PRESET_MODELS_REMOTE_URL: &str =
    "https://raw.githubusercontent.com/coulsontl/ai-toolbox/main/tauri/resources/non_chat_preset_models.json";
pub const NON_CHAT_PRESET_MODELS_MIRROR_URL: &str =
    "https://cdn.jsdelivr.net/gh/coulsontl/ai-toolbox@main/tauri/resources/non_chat_preset_models.json";

/// App data directory path, set once at startup by lib.rs
static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

// ============================================================================
// Cache directory management
// ============================================================================

/// Set the cache directory (called once from lib.rs at startup)
pub fn set_cache_dir(dir: PathBuf) {
    let _ = CACHE_DIR.set(dir);
}

fn cache_file_path(file_name: &str) -> Option<PathBuf> {
    CACHE_DIR.get().map(|dir| dir.join(file_name))
}

fn get_cache_file_path() -> Option<PathBuf> {
    cache_file_path(CACHE_FILE_NAME)
}

/// Public getter for the cache file path (used by backup/restore)
pub fn get_preset_models_cache_path() -> Option<PathBuf> {
    get_cache_file_path()
}

/// Public getter for the non-chat preset cache file path (used by backup/restore)
pub fn get_non_chat_preset_models_cache_path() -> Option<PathBuf> {
    cache_file_path(NON_CHAT_CACHE_FILE_NAME)
}

// ============================================================================
// Bundled defaults
// ============================================================================

fn get_bundled_preset_models() -> Option<Value> {
    let data: Value = serde_json::from_str(DEFAULT_PRESET_MODELS_JSON).ok()?;
    if is_valid_preset_models(&data) {
        Some(data)
    } else {
        None
    }
}

fn get_bundled_non_chat_preset_models() -> Option<Value> {
    let data: Value = serde_json::from_str(DEFAULT_NON_CHAT_PRESET_MODELS_JSON).ok()?;
    if is_valid_non_chat_preset_models(&data) {
        Some(data)
    } else {
        None
    }
}

// ============================================================================
// Structured preset lookup
// ============================================================================

/// Token pricing a preset declares, in USD per million tokens.
///
/// The bundled `preset_models.json` currently carries no `cost` object (pricing
/// lives in `model_pricing_v2.json`), but remote preset refreshes do, and the CLI
/// writers (Pi / OMP / OMO Native) copy it verbatim.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PresetModelCost {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

/// One preset model entry with every capability field the CLI writers need.
///
/// Booleans and modality lists stay optional so "the preset did not say" is
/// distinguishable from an explicit `false` / empty list. The model id keeps the
/// preset's own casing; callers must never copy it back onto the upstream id,
/// which belongs to the provider.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PresetModelSpec {
    pub id: String,
    pub name: String,
    pub context_limit: Option<u64>,
    pub output_limit: Option<u64>,
    pub input_modalities: Option<Vec<String>>,
    pub output_modalities: Option<Vec<String>>,
    pub reasoning: Option<bool>,
    pub tool_call: Option<bool>,
    pub temperature: Option<bool>,
    pub attachment: Option<bool>,
    pub cost: Option<PresetModelCost>,
    pub variants: Option<Map<String, Value>>,
    pub options: Option<Map<String, Value>>,
}

/// Preset groups in bundled file order, each with parsed model specs.
///
/// Group order is the frontend's global fallback order (`PRESET_MODELS` keeps
/// JSON insertion order), so backend matching agrees with `findPresetModelById`.
fn bundled_preset_model_groups() -> Vec<(String, Vec<PresetModelSpec>)> {
    let Ok(presets) = serde_json::from_str::<Value>(DEFAULT_PRESET_MODELS_JSON) else {
        return Vec::new();
    };
    let Some(groups) = presets.as_object() else {
        return Vec::new();
    };
    groups
        .iter()
        .map(|(npm, models)| {
            let specs = models
                .as_array()
                .map(|models| models.iter().filter_map(parse_preset_spec).collect())
                .unwrap_or_default();
            (npm.clone(), specs)
        })
        .collect()
}

/// L1 (curated preset) groups: a valid app-data cache wins, otherwise the
/// compile-time bundled resource.
fn load_curated_preset_groups() -> Vec<(String, Vec<PresetModelSpec>)> {
    if let Some(data) = read_cache_file() {
        if is_valid_preset_models(&data) {
            if let Some(groups) = data.as_object() {
                return groups
                    .iter()
                    .map(|(npm, models)| {
                        let specs = models
                            .as_array()
                            .map(|models| models.iter().filter_map(parse_preset_spec).collect())
                            .unwrap_or_default();
                        (npm.clone(), specs)
                    })
                    .collect();
            }
        }
    }
    bundled_preset_model_groups()
}

fn parse_preset_spec(model: &Value) -> Option<PresetModelSpec> {
    let id = model
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())?
        .to_string();
    let name = model
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    Some(PresetModelSpec {
        id,
        name,
        context_limit: model
            .get("contextLimit")
            .and_then(Value::as_u64)
            .filter(|limit| *limit > 0),
        output_limit: model
            .get("outputLimit")
            .and_then(Value::as_u64)
            .filter(|limit| *limit > 0),
        input_modalities: parse_preset_modalities(model, "input"),
        output_modalities: parse_preset_modalities(model, "output"),
        reasoning: model.get("reasoning").and_then(Value::as_bool),
        tool_call: model.get("tool_call").and_then(Value::as_bool),
        temperature: model.get("temperature").and_then(Value::as_bool),
        attachment: model.get("attachment").and_then(Value::as_bool),
        cost: parse_preset_cost(model.get("cost")),
        variants: non_empty_object(model.get("variants")),
        options: non_empty_object(model.get("options")),
    })
}

fn parse_preset_modalities(model: &Value, key: &str) -> Option<Vec<String>> {
    let modalities = model
        .get("modalities")
        .and_then(|modalities| modalities.get(key))
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|modality| !modality.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    (!modalities.is_empty()).then_some(modalities)
}

fn parse_preset_cost(value: Option<&Value>) -> Option<PresetModelCost> {
    let cost = value?.as_object()?;
    let number = |key: &str| cost.get(key).and_then(Value::as_f64);
    let parsed = PresetModelCost {
        input: number("input"),
        output: number("output"),
        cache_read: number("cacheRead").or_else(|| number("cache_read")),
        cache_write: number("cacheWrite").or_else(|| number("cache_write")),
    };
    (parsed.input.is_some()
        || parsed.output.is_some()
        || parsed.cache_read.is_some()
        || parsed.cache_write.is_some())
    .then_some(parsed)
}

fn non_empty_object(value: Option<&Value>) -> Option<Map<String, Value>> {
    value
        .and_then(Value::as_object)
        .filter(|object| !object.is_empty())
        .cloned()
}

/// Find one preset model by id, preferring a single npm group first.
///
/// Matching trims and lowercases the id; the preset's own casing is returned
/// untouched in [`PresetModelSpec::id`].
pub fn find_preset_model_for_id(
    model_id: &str,
    preferred_npm: Option<&str>,
) -> Option<PresetModelSpec> {
    let preferred = preferred_npm.into_iter().collect::<Vec<_>>();
    find_preset_model_for_id_with_npms(model_id, &preferred)
}

/// Find one preset model by id, trying several npm groups in order first.
///
/// L1 curated presets win: every preferred group is searched in the given
/// order, then the remaining curated groups in file order. Only when no curated
/// preset declares the id does the lookup fall back to the models.dev catalog
/// (L2), using the same preferred npm order followed by provider authority and
/// completeness ranking. An unknown or blank id returns `None`.
pub fn find_preset_model_for_id_with_npms(
    model_id: &str,
    preferred_npms: &[&str],
) -> Option<PresetModelSpec> {
    let normalized_id = model_id.trim().to_lowercase();
    if normalized_id.is_empty() {
        return None;
    }
    let indexes = runtime_indexes();
    find_in_preset_groups(&indexes.groups, &normalized_id, preferred_npms)
        .or_else(|| find_in_catalog(&indexes, &normalized_id, preferred_npms))
}

fn find_in_catalog(
    indexes: &PresetRuntimeIndexes,
    normalized_id: &str,
    preferred_npms: &[&str],
) -> Option<PresetModelSpec> {
    indexes
        .catalog_by_id
        .get(normalized_id)
        .and_then(|entries| select_canonical_catalog_entry(entries, preferred_npms))
        .map(|entry| entry.spec.clone())
}

fn find_in_preset_groups(
    groups: &[(String, Vec<PresetModelSpec>)],
    normalized_id: &str,
    preferred_npms: &[&str],
) -> Option<PresetModelSpec> {
    let find_in_group = |npm: &str| {
        groups
            .iter()
            .find(|(group_npm, _)| group_npm == npm)
            .and_then(|(_, models)| {
                models
                    .iter()
                    .find(|model| model.id.trim().to_lowercase() == normalized_id)
            })
            .cloned()
    };
    for npm in preferred_npms {
        if let Some(found) = find_in_group(npm) {
            return Some(found);
        }
    }
    groups
        .iter()
        .filter(|(npm, _)| !preferred_npms.contains(&npm.as_str()))
        .find_map(|(_, models)| {
            models
                .iter()
                .find(|model| model.id.trim().to_lowercase() == normalized_id)
        })
        .cloned()
}

// ============================================================================
// Runtime lookup indexes (L1 curated presets + L2 models.dev catalog)
// ============================================================================

/// Authoritative provider priority used to break ties when several models.dev
/// providers declare the same model id. First-party providers come before
/// third-party aggregators.
const AUTHORITATIVE_PROVIDER_ORDER: &[&str] = &[
    "anthropic",
    "openai",
    "google",
    "xai",
    "deepseek",
    "alibaba",
    "alibaba-cn",
    "moonshotai",
    "moonshotai-cn",
    "zhipuai",
    "zai",
    "minimax",
    "minimax-cn",
    "mistral",
    "cohere",
    "perplexity",
    "opencode",
    "openrouter",
];

#[derive(Clone, Debug)]
struct CatalogModelEntry {
    spec: PresetModelSpec,
    npm: String,
    provider_id: String,
    completeness: u8,
}

#[derive(Clone, Copy, Default)]
struct PresetModelExtras {
    output_limit: Option<u64>,
    supports_reasoning: bool,
}

struct PresetRuntimeIndexes {
    groups: Vec<(String, Vec<PresetModelSpec>)>,
    curated_ids: HashSet<String>,
    display_names: HashMap<String, String>,
    input_modalities: HashMap<String, Vec<String>>,
    context_limits: HashMap<String, u64>,
    extras: HashMap<String, PresetModelExtras>,
    catalog_by_id: HashMap<String, Vec<CatalogModelEntry>>,
}

static RUNTIME_INDEXES: OnceLock<RwLock<Option<Arc<PresetRuntimeIndexes>>>> = OnceLock::new();

fn runtime_indexes_lock() -> &'static RwLock<Option<Arc<PresetRuntimeIndexes>>> {
    RUNTIME_INDEXES.get_or_init(|| RwLock::new(None))
}

fn runtime_indexes() -> Arc<PresetRuntimeIndexes> {
    let lock = runtime_indexes_lock();
    {
        let guard = lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(indexes) = guard.as_ref() {
            return Arc::clone(indexes);
        }
    }
    let built = Arc::new(build_runtime_indexes());
    let mut guard = lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.as_ref() {
        return Arc::clone(existing);
    }
    *guard = Some(Arc::clone(&built));
    built
}

/// Drop the cached runtime indexes so the next lookup rebuilds from the latest
/// `preset_models.json` cache and effective models.dev catalog.
pub fn invalidate_runtime_indexes() {
    let lock = runtime_indexes_lock();
    let mut guard = lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}

fn build_runtime_indexes() -> PresetRuntimeIndexes {
    let groups = load_curated_preset_groups();
    let catalog = free_models::load_effective_models_dev_catalog();
    build_runtime_indexes_from_parts(groups, catalog.as_ref().map(|catalog| &catalog.providers))
}

#[cfg(test)]
fn parse_curated_groups(curated_presets: Option<&Value>) -> Vec<(String, Vec<PresetModelSpec>)> {
    let Some(groups) = curated_presets.and_then(Value::as_object) else {
        return Vec::new();
    };
    groups
        .iter()
        .map(|(npm, models)| {
            let specs = models
                .as_array()
                .map(|models| models.iter().filter_map(parse_preset_spec).collect())
                .unwrap_or_default();
            (npm.clone(), specs)
        })
        .collect()
}

fn build_runtime_indexes_from_parts(
    groups: Vec<(String, Vec<PresetModelSpec>)>,
    catalog: Option<&Value>,
) -> PresetRuntimeIndexes {
    let mut curated_ids = HashSet::new();
    let mut display_names = HashMap::new();
    let mut input_modalities = HashMap::new();
    let mut context_limits = HashMap::new();
    let mut extras = HashMap::new();

    for (_, models) in &groups {
        for model in models {
            let id = model.id.trim();
            if id.is_empty() {
                continue;
            }
            curated_ids.insert(id.to_lowercase());

            let normalized_id = id.to_ascii_lowercase();
            let name = model.name.trim();
            if !name.is_empty() {
                display_names
                    .entry(normalized_id.clone())
                    .or_insert_with(|| name.to_string());
            }

            if let Some(modalities) = &model.input_modalities {
                input_modalities
                    .entry(normalized_id.clone())
                    .or_insert_with(|| modalities.clone());
            }

            if let Some(context_limit) = model.context_limit {
                context_limits
                    .entry(normalized_id.clone())
                    .or_insert(context_limit);
            }

            extras.entry(normalized_id).or_insert(PresetModelExtras {
                output_limit: model.output_limit,
                supports_reasoning: model.reasoning.unwrap_or(false),
            });
        }
    }

    let catalog_by_id = catalog
        .map(build_catalog_index_from_value)
        .unwrap_or_default();

    PresetRuntimeIndexes {
        groups,
        curated_ids,
        display_names,
        input_modalities,
        context_limits,
        extras,
        catalog_by_id,
    }
}

fn build_catalog_index_from_value(catalog: &Value) -> HashMap<String, Vec<CatalogModelEntry>> {
    let mut by_id: HashMap<String, Vec<CatalogModelEntry>> = HashMap::new();
    let Some(providers) = catalog.as_object() else {
        return by_id;
    };
    for (provider_id, provider) in providers {
        let Some(provider_obj) = provider.as_object() else {
            continue;
        };
        let npm = provider_obj
            .get("npm")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let Some(models) = provider_obj.get("models").and_then(Value::as_object) else {
            continue;
        };
        for (model_id, model) in models {
            let Some(model_obj) = model.as_object() else {
                continue;
            };
            if model_obj.get("status").and_then(Value::as_str) == Some("deprecated") {
                continue;
            }
            let Some(spec) = parse_catalog_model_spec(model_id, model) else {
                continue;
            };
            let normalized_id = model_id.trim().to_lowercase();
            if normalized_id.is_empty() {
                continue;
            }
            let completeness = catalog_completeness(&spec);
            by_id.entry(normalized_id).or_default().push(CatalogModelEntry {
                spec,
                npm: npm.clone(),
                provider_id: provider_id.clone(),
                completeness,
            });
        }
    }
    by_id
}

fn parse_catalog_model_spec(model_id: &str, model: &Value) -> Option<PresetModelSpec> {
    let object = model.as_object()?;
    let id = model_id.trim().to_string();
    if id.is_empty() {
        return None;
    }
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&id)
        .to_string();
    let limit = object.get("limit").and_then(Value::as_object);
    let context_limit = limit
        .and_then(|limit| limit.get("context"))
        .and_then(Value::as_u64)
        .filter(|limit| *limit > 0);
    let output_limit = limit
        .and_then(|limit| limit.get("output"))
        .and_then(Value::as_u64)
        .filter(|limit| *limit > 0);
    Some(PresetModelSpec {
        id,
        name,
        context_limit,
        output_limit,
        input_modalities: parse_preset_modalities(model, "input"),
        output_modalities: parse_preset_modalities(model, "output"),
        reasoning: object.get("reasoning").and_then(Value::as_bool),
        tool_call: object.get("tool_call").and_then(Value::as_bool),
        temperature: object.get("temperature").and_then(Value::as_bool),
        attachment: object.get("attachment").and_then(Value::as_bool),
        cost: parse_preset_cost(object.get("cost")),
        variants: None,
        options: None,
    })
}

fn catalog_completeness(spec: &PresetModelSpec) -> u8 {
    let mut score = 0u8;
    if spec.context_limit.is_some() && spec.output_limit.is_some() {
        score += 1;
    }
    if !spec.name.is_empty() && spec.name != spec.id {
        score += 1;
    }
    if spec.input_modalities.is_some() || spec.output_modalities.is_some() {
        score += 1;
    }
    score
}

fn catalog_entry_rank(
    entry: &CatalogModelEntry,
    preferred_npms: &[&str],
) -> (usize, usize, std::cmp::Reverse<u8>) {
    let preferred_rank = preferred_npms
        .iter()
        .position(|npm| *npm == entry.npm)
        .unwrap_or(usize::MAX);
    let provider_rank = AUTHORITATIVE_PROVIDER_ORDER
        .iter()
        .position(|provider| *provider == entry.provider_id)
        .unwrap_or(usize::MAX);
    (
        preferred_rank,
        provider_rank,
        std::cmp::Reverse(entry.completeness),
    )
}

fn select_canonical_catalog_entry<'a>(
    entries: &'a [CatalogModelEntry],
    preferred_npms: &[&str],
) -> Option<&'a CatalogModelEntry> {
    entries
        .iter()
        .min_by_key(|entry| catalog_entry_rank(entry, preferred_npms))
}

fn curated_has_model_id(indexes: &PresetRuntimeIndexes, model_id: &str) -> bool {
    indexes
        .curated_ids
        .contains(&model_id.trim().to_lowercase())
}

fn catalog_spec_for_model_id<'a>(
    indexes: &'a PresetRuntimeIndexes,
    model_id: &str,
) -> Option<&'a PresetModelSpec> {
    let normalized_id = model_id.trim().to_lowercase();
    indexes
        .catalog_by_id
        .get(&normalized_id)
        .and_then(|entries| select_canonical_catalog_entry(entries, &[]))
        .map(|entry| &entry.spec)
}

// ============================================================================
// Display-name lookup
// ============================================================================

/// Display name the preset models declare for one model id.
///
/// A curated (L1) preset always wins and never falls through to the models.dev
/// catalog (L2). L2 is consulted only when the id is absent from L1. Returns
/// `None` for an unknown or blank id so callers keep their own fallback
/// (normally the raw id).
pub fn display_name_for_model_id(model_id: &str) -> Option<String> {
    display_name_in_indexes(&runtime_indexes(), model_id)
}

fn display_name_in_indexes(indexes: &PresetRuntimeIndexes, model_id: &str) -> Option<String> {
    let normalized_id = model_id.trim().to_ascii_lowercase();
    if normalized_id.is_empty() {
        return None;
    }
    if let Some(name) = indexes.display_names.get(&normalized_id) {
        return Some(name.clone());
    }
    if curated_has_model_id(indexes, model_id) {
        return None;
    }
    catalog_spec_for_model_id(indexes, model_id)
        .map(|spec| spec.name.trim().to_string())
        .filter(|name| !name.is_empty())
}

// ============================================================================
// Input-modality lookup
// ============================================================================

/// Input modalities the preset models declare for one model id.
///
/// Returns `None` for an unknown id or an entry without a usable
/// `modalities.input` array, so callers keep their own fallback (the curated
/// entry for `gpt-5.4-nano`, which ships no modalities at all, lands here too
/// and must not fall through to the models.dev catalog).
pub fn input_modalities_for_model_id(model_id: &str) -> Option<Vec<String>> {
    input_modalities_in_indexes(&runtime_indexes(), model_id)
}

fn input_modalities_in_indexes(
    indexes: &PresetRuntimeIndexes,
    model_id: &str,
) -> Option<Vec<String>> {
    let normalized_id = model_id.trim().to_ascii_lowercase();
    if normalized_id.is_empty() {
        return None;
    }
    if let Some(modalities) = indexes.input_modalities.get(&normalized_id) {
        return Some(modalities.clone());
    }
    if curated_has_model_id(indexes, model_id) {
        return None;
    }
    catalog_spec_for_model_id(indexes, model_id).and_then(|spec| spec.input_modalities.clone())
}

// ============================================================================
// Context-window lookup
// ============================================================================

/// Declared context window the preset models assign to one model id.
///
/// Returns `None` for an unknown id or an entry without a positive
/// `contextLimit`, so callers keep their own fallback (normally Codex's
/// built-in 272k default). Curated entries without a limit stay `None` instead
/// of falling through to models.dev.
pub fn context_limit_for_model_id(model_id: &str) -> Option<u64> {
    context_limit_in_indexes(&runtime_indexes(), model_id)
}

fn context_limit_in_indexes(indexes: &PresetRuntimeIndexes, model_id: &str) -> Option<u64> {
    let normalized_id = model_id.trim().to_ascii_lowercase();
    if normalized_id.is_empty() {
        return None;
    }
    if let Some(context_limit) = indexes.context_limits.get(&normalized_id) {
        return Some(*context_limit);
    }
    if curated_has_model_id(indexes, model_id) {
        return None;
    }
    catalog_spec_for_model_id(indexes, model_id).and_then(|spec| spec.context_limit)
}

/// Declared output-token limit for one model id, used when a provider record
/// does not carry its own value.
pub fn output_limit_for_model_id(model_id: &str) -> Option<u64> {
    output_limit_in_indexes(&runtime_indexes(), model_id)
}

fn output_limit_in_indexes(indexes: &PresetRuntimeIndexes, model_id: &str) -> Option<u64> {
    let normalized_id = model_id.trim().to_ascii_lowercase();
    if normalized_id.is_empty() {
        return None;
    }
    if let Some(extras) = indexes.extras.get(&normalized_id) {
        return extras.output_limit;
    }
    if curated_has_model_id(indexes, model_id) {
        return None;
    }
    catalog_spec_for_model_id(indexes, model_id).and_then(|spec| spec.output_limit)
}

/// Whether the preset declares the model as a reasoning model.
pub fn supports_reasoning_for_model_id(model_id: &str) -> bool {
    supports_reasoning_in_indexes(&runtime_indexes(), model_id)
}

fn supports_reasoning_in_indexes(indexes: &PresetRuntimeIndexes, model_id: &str) -> bool {
    let normalized_id = model_id.trim().to_ascii_lowercase();
    if normalized_id.is_empty() {
        return false;
    }
    if let Some(extras) = indexes.extras.get(&normalized_id) {
        return extras.supports_reasoning;
    }
    if curated_has_model_id(indexes, model_id) {
        return false;
    }
    catalog_spec_for_model_id(indexes, model_id)
        .and_then(|spec| spec.reasoning)
        .unwrap_or(false)
}

// ============================================================================
// File-based cache read / write
// ============================================================================

fn read_cache_file_named(file_name: &str) -> Option<Value> {
    let path = cache_file_path(file_name)?;
    let content = fs::read_to_string(&path).ok()?;
    serde_json::from_str(&content).ok()
}

fn read_cache_file() -> Option<Value> {
    read_cache_file_named(CACHE_FILE_NAME)
}

fn read_non_chat_cache_file() -> Option<Value> {
    read_cache_file_named(NON_CHAT_CACHE_FILE_NAME)
}

/// Atomic write: write to .tmp then rename
fn write_cache_file_to(file_name: &str, data: &Value, label: &str) -> Result<(), String> {
    let path = cache_file_path(file_name)
        .ok_or_else(|| "Cache directory not initialized".to_string())?;

    let unique = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(
        "{}.{}.{}.tmp",
        file_name,
        std::process::id(),
        unique
    ));

    let json = serde_json::to_string(data)
        .map_err(|e| format!("Failed to serialize {} cache: {}", label, e))?;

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

fn write_cache_file(data: &Value) -> Result<(), String> {
    write_cache_file_to(CACHE_FILE_NAME, data, "preset models")
}

fn write_non_chat_cache_file(data: &Value) -> Result<(), String> {
    write_cache_file_to(NON_CHAT_CACHE_FILE_NAME, data, "non-chat preset models")
}

/// Validate that the JSON looks like a preset models map
/// (non-empty object with at least one key).
fn is_valid_preset_models(data: &Value) -> bool {
    data.as_object().map(|m| !m.is_empty()).unwrap_or(false)
}

fn is_non_empty_string(value: &Value) -> bool {
    value
        .as_str()
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false)
}

fn is_non_empty_string_array(value: &Value) -> bool {
    value
        .as_array()
        .map(|items| !items.is_empty() && items.iter().all(is_non_empty_string))
        .unwrap_or(false)
}

/// Validate that the JSON looks like a non-chat preset models array.
///
/// Unknown future fields are tolerated. At least one entry must carry the
/// fields needed to offer it in the model router / custom channel presets.
pub(crate) fn is_valid_non_chat_preset_models(data: &Value) -> bool {
    let Some(items) = data.as_array() else {
        return false;
    };
    items.iter().any(|item| {
        let Some(object) = item.as_object() else {
            return false;
        };
        let required_strings_present = ["id", "name", "developer", "modelType"]
            .iter()
            .all(|field| object.get(*field).is_some_and(is_non_empty_string));
        let protocols_valid = object
            .get("protocols")
            .is_some_and(is_non_empty_string_array);
        let modalities_valid = object
            .get("modalities")
            .and_then(Value::as_object)
            .is_some_and(|modalities| {
                modalities.get("input").is_some_and(is_non_empty_string_array)
                    && modalities.get("output").is_some_and(is_non_empty_string_array)
            });
        required_strings_present && protocols_valid && modalities_valid
    })
}

/// Bundled preset model ids, in file order.
///
/// Test-only: the invariant "every published preset must be priceable" is
/// asserted in `proxy_gateway::usage_stats`, whose pricing matcher is private
/// to that module, so the id list cannot be read through a runtime API without
/// widening it. Reads the same compile-time bundled file as the lookup indexes.
#[cfg(test)]
pub(crate) fn bundled_preset_model_ids() -> Vec<String> {
    let Ok(presets) = serde_json::from_str::<Value>(DEFAULT_PRESET_MODELS_JSON) else {
        return Vec::new();
    };
    let Some(groups) = presets.as_object() else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for models in groups.values() {
        let Some(models) = models.as_array() else {
            continue;
        };
        for model in models {
            let id = model
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty());
            if let Some(id) = id {
                ids.push(id.to_string());
            }
        }
    }
    ids
}

// ============================================================================
// models.dev catalog IPC payloads
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsDevCatalogStatus {
    pub source: String,
    pub updated_at: Option<String>,
    pub provider_count: usize,
    pub model_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPresetModelCost {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPresetModelModalities {
    pub input: Vec<String>,
    pub output: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPresetModel {
    pub id: String,
    pub name: String,
    pub npm: String,
    pub provider_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modalities: Option<CatalogPresetModelModalities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<CatalogPresetModelCost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(rename = "tool_call", skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsDevCatalogPayload {
    pub status: ModelsDevCatalogStatus,
    pub models: Vec<CatalogPresetModel>,
}

fn catalog_payload_modalities(spec: &PresetModelSpec) -> Option<CatalogPresetModelModalities> {
    if spec.input_modalities.is_none() && spec.output_modalities.is_none() {
        return None;
    }
    Some(CatalogPresetModelModalities {
        input: spec.input_modalities.clone().unwrap_or_default(),
        output: spec.output_modalities.clone().unwrap_or_default(),
    })
}

fn count_valid_catalog_providers(providers: &Value) -> usize {
    providers
        .as_object()
        .map(|providers| {
            providers
                .values()
                .filter(|provider| {
                    provider
                        .get("models")
                        .and_then(Value::as_object)
                        .is_some_and(|models| {
                            models.values().any(|model| {
                                model.is_object()
                                    && model.get("status").and_then(Value::as_str)
                                        != Some("deprecated")
                            })
                        })
                })
                .count()
        })
        .unwrap_or(0)
}

fn build_models_dev_catalog_payload(
    catalog: &free_models::EffectiveModelsDevCatalog,
) -> ModelsDevCatalogPayload {
    let catalog_by_id = build_catalog_index_from_value(&catalog.providers);
    let provider_count = count_valid_catalog_providers(&catalog.providers);
    let mut models: Vec<CatalogPresetModel> = catalog_by_id
        .values()
        .filter_map(|entries| select_canonical_catalog_entry(entries, &[]))
        .map(|entry| {
            let spec = &entry.spec;
            CatalogPresetModel {
                id: spec.id.clone(),
                name: spec.name.clone(),
                npm: entry.npm.clone(),
                provider_id: entry.provider_id.clone(),
                context_limit: spec.context_limit,
                output_limit: spec.output_limit,
                modalities: catalog_payload_modalities(spec),
                cost: spec.cost.as_ref().map(|cost| CatalogPresetModelCost {
                    input: cost.input,
                    output: cost.output,
                    cache_read: cost.cache_read,
                    cache_write: cost.cache_write,
                }),
                attachment: spec.attachment,
                reasoning: spec.reasoning,
                tool_call: spec.tool_call,
                temperature: spec.temperature,
            }
        })
        .collect();
    models.sort_by(|left, right| left.id.cmp(&right.id));
    ModelsDevCatalogPayload {
        status: ModelsDevCatalogStatus {
            source: catalog.source.to_string(),
            updated_at: catalog.updated_at.clone(),
            provider_count,
            model_count: models.len(),
        },
        models,
    }
}

fn load_models_dev_catalog_payload() -> Result<ModelsDevCatalogPayload, String> {
    let catalog = free_models::load_effective_models_dev_catalog()
        .ok_or_else(|| "models.dev catalog is unavailable".to_string())?;
    Ok(build_models_dev_catalog_payload(&catalog))
}

// ============================================================================
// Tauri commands
// ============================================================================

/// Load preset models: local cache first, then bundled defaults as fallback.
#[ai_toolbox_rpc_macros::command]
pub fn load_cached_preset_models() -> Result<Option<Value>, String> {
    // Try local cache first
    if let Some(data) = read_cache_file() {
        if is_valid_preset_models(&data) {
            return Ok(Some(data));
        }
    }
    // Fallback to bundled defaults
    Ok(get_bundled_preset_models())
}

async fn fetch_remote_preset_models_json(
    client: &reqwest::Client,
    url: &str,
) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch remote preset models: {}", e))?;

    if !response.status().is_success() {
        return Err(format!(
            "Remote preset models request failed: {}",
            response.status()
        ));
    }

    let json: Value = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse remote preset models JSON: {}", e))?;

    // Only cache valid data
    if !is_valid_preset_models(&json) {
        return Err("Remote preset models JSON is empty or invalid".to_string());
    }

    Ok(json)
}

async fn refresh_remote_preset_models_with_cache_status(
    db: &SqliteDbState,
    url: &str,
) -> Result<(Value, bool), String> {
    let client = http_client::client_with_timeout(db, 30).await?;
    let requested_url = url.trim();
    let json = match fetch_remote_preset_models_json(&client, requested_url).await {
        Ok(json) => json,
        Err(primary_error) => {
            if requested_url != PRESET_MODELS_REMOTE_URL {
                return Err(primary_error);
            }
            log::warn!(
                "[PresetModels] Failed to fetch from {}: {}; falling back to jsDelivr mirror",
                requested_url,
                primary_error
            );
            fetch_remote_preset_models_json(&client, PRESET_MODELS_MIRROR_URL)
                .await
                .map_err(|mirror_error| {
                    format!(
                        "{}; fallback mirror failed: {}",
                        primary_error, mirror_error
                    )
                })?
        }
    };

    let cache_written = match write_cache_file(&json) {
        Ok(()) => {
            log::info!("[PresetModels] Cache updated from remote");
            invalidate_runtime_indexes();
            true
        }
        Err(e) => {
            log::warn!("[PresetModels] Failed to write cache: {}", e);
            false
        }
    };

    Ok((json, cache_written))
}

/// Fetch preset models JSON from a remote URL, save to local cache and
/// invalidate runtime indexes so consumers hot-reload the new L1 catalog.
///
/// Falls back to the jsDelivr mirror when the primary GitHub raw URL fails.
pub async fn refresh_remote_preset_models(
    db: &SqliteDbState,
    url: &str,
) -> Result<Value, String> {
    refresh_remote_preset_models_with_cache_status(db, url)
        .await
        .map(|(json, _)| json)
}

/// Refresh preset models from the canonical GitHub raw URL (with mirror fallback).
///
/// Returns `Ok(true)` only when the refreshed JSON was also persisted to disk.
pub async fn refresh_remote_preset_models_from_default(
    db: &SqliteDbState,
) -> Result<bool, String> {
    refresh_remote_preset_models_with_cache_status(db, PRESET_MODELS_REMOTE_URL)
        .await
        .map(|(_, cache_written)| cache_written)
}

/// Fetch preset models JSON from a remote URL, save to local cache,
/// and return the data to the frontend.
#[ai_toolbox_rpc_macros::command]
pub async fn fetch_remote_preset_models(
    state: crate::host::State<'_, SqliteDbState>,
    url: String,
) -> Result<Value, String> {
    refresh_remote_preset_models(&state, &url).await
}

/// Load non-chat preset models: local cache first, then bundled defaults.
#[ai_toolbox_rpc_macros::command]
pub fn load_cached_non_chat_preset_models() -> Result<Option<Value>, String> {
    if let Some(data) = read_non_chat_cache_file() {
        if is_valid_non_chat_preset_models(&data) {
            return Ok(Some(data));
        }
    }
    Ok(get_bundled_non_chat_preset_models())
}

async fn fetch_non_chat_preset_json(
    client: &reqwest::Client,
    url: &str,
) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch remote non-chat preset models: {}", e))?;

    if !response.status().is_success() {
        return Err(format!(
            "Remote non-chat preset models request failed: {}",
            response.status()
        ));
    }

    let json: Value = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse remote non-chat preset models JSON: {}", e))?;

    if !is_valid_non_chat_preset_models(&json) {
        return Err("Remote non-chat preset models JSON is empty or invalid".to_string());
    }

    Ok(json)
}

async fn refresh_remote_non_chat_preset_models_with_cache_status(
    db: &SqliteDbState,
    url: &str,
) -> Result<(Value, bool), String> {
    let client = http_client::client_with_timeout(db, 30).await?;
    let requested_url = url.trim();
    let json = match fetch_non_chat_preset_json(&client, requested_url).await {
        Ok(json) => json,
        Err(primary_error) => {
            if requested_url != NON_CHAT_PRESET_MODELS_REMOTE_URL {
                return Err(primary_error);
            }
            log::warn!(
                "[NonChatPresetModels] Failed to fetch from {}: {}; falling back to jsDelivr mirror",
                requested_url,
                primary_error
            );
            fetch_non_chat_preset_json(&client, NON_CHAT_PRESET_MODELS_MIRROR_URL)
                .await
                .map_err(|mirror_error| {
                    format!(
                        "{}; fallback mirror failed: {}",
                        primary_error, mirror_error
                    )
                })?
        }
    };

    let cache_written = match write_non_chat_cache_file(&json) {
        Ok(()) => {
            log::info!("[NonChatPresetModels] Cache updated from remote");
            true
        }
        Err(e) => {
            log::warn!("[NonChatPresetModels] Failed to write cache: {}", e);
            false
        }
    };

    Ok((json, cache_written))
}

/// Fetch non-chat preset models JSON from a remote URL, save to local cache,
/// and return the data to the frontend. Falls back to the jsDelivr mirror when
/// the primary GitHub raw URL fails.
pub async fn refresh_remote_non_chat_preset_models(
    db: &SqliteDbState,
    url: &str,
) -> Result<Value, String> {
    refresh_remote_non_chat_preset_models_with_cache_status(db, url)
        .await
        .map(|(json, _)| json)
}

/// Refresh non-chat preset models from the canonical GitHub raw URL (with mirror fallback).
///
/// Returns `Ok(true)` only when the refreshed JSON was also persisted to disk.
pub async fn refresh_remote_non_chat_preset_models_from_default(
    db: &SqliteDbState,
) -> Result<bool, String> {
    refresh_remote_non_chat_preset_models_with_cache_status(
        db,
        NON_CHAT_PRESET_MODELS_REMOTE_URL,
    )
    .await
    .map(|(_, cache_written)| cache_written)
}

#[ai_toolbox_rpc_macros::command]
pub async fn fetch_remote_non_chat_preset_models(
    state: crate::host::State<'_, SqliteDbState>,
    url: String,
) -> Result<Value, String> {
    refresh_remote_non_chat_preset_models(&state, &url).await
}

/// Read the current models.dev catalog status (cache vs bundled fallback,
/// provider count, deduplicated model count).
#[ai_toolbox_rpc_macros::command]
pub fn get_models_dev_catalog_status() -> Result<ModelsDevCatalogStatus, String> {
    load_models_dev_catalog_payload().map(|payload| payload.status)
}

/// Load the deduplicated models.dev catalog presets for the frontend L2 index.
#[ai_toolbox_rpc_macros::command]
pub fn load_models_dev_catalog_presets() -> Result<ModelsDevCatalogPayload, String> {
    load_models_dev_catalog_payload()
}

/// Refresh the models.dev catalog from the remote API, persist it, invalidate
/// backend runtime indexes and return the refreshed payload.
#[ai_toolbox_rpc_macros::command]
pub async fn refresh_models_dev_catalog(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ModelsDevCatalogPayload, String> {
    let catalog = free_models::refresh_models_dev_catalog_cache(&state).await?;
    Ok(build_models_dev_catalog_payload(&catalog))
}

#[cfg(test)]
mod tests {
    use super::context_limit_for_model_id;
    use super::display_name_for_model_id;
    use super::find_in_preset_groups;
    use super::find_preset_model_for_id;
    use super::find_preset_model_for_id_with_npms;
    use super::input_modalities_for_model_id;
    use super::output_limit_for_model_id;
    use super::parse_preset_spec;
    use super::supports_reasoning_for_model_id;
    use super::PresetModelCost;
    use super::PresetModelSpec;
    use super::DEFAULT_PRESET_MODELS_JSON;
    use serde_json::json;
    use serde_json::Value;

    const ADAPTIVE_EFFORT_LEVELS: [&str; 4] = ["low", "medium", "high", "max"];
    const EXTENDED_ADAPTIVE_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
    const LEGACY_THINKING_LEVELS: [(&str, u64); 3] =
        [("low", 5_000), ("medium", 13_000), ("high", 18_000)];

    #[test]
    fn display_name_lookup_covers_bundled_ids_and_rejects_unknown_ones() {
        assert_eq!(
            display_name_for_model_id("gpt-6-astra").as_deref(),
            Some("GPT-6 Astra")
        );
        // Ids are trimmed before lookup.
        assert_eq!(
            display_name_for_model_id(" gpt-5.6-sol ").as_deref(),
            Some("GPT-5.6 Sol")
        );
        // Unknown or blank ids stay unknown so callers keep their own fallback.
        assert_eq!(display_name_for_model_id("no-such-model"), None);
        assert_eq!(display_name_for_model_id("   "), None);

        // Every bundled group's `id`/`name` pairs stay reachable through the
        // index, so a new preset does not silently drop out of the lookup.
        let presets: Value =
            serde_json::from_str(DEFAULT_PRESET_MODELS_JSON).expect("bundled JSON should parse");
        for models in presets.as_object().expect("preset groups").values() {
            for model in models.as_array().expect("group is an array") {
                let (Some(id), Some(name)) = (
                    model.get("id").and_then(Value::as_str),
                    model.get("name").and_then(Value::as_str),
                ) else {
                    continue;
                };
                assert_eq!(display_name_for_model_id(id).as_deref(), Some(name), "{id}");
            }
        }
    }

    #[test]
    fn retired_gemini_4_argon_is_not_published_while_carbon_stays() {
        let presets: Value =
            serde_json::from_str(DEFAULT_PRESET_MODELS_JSON).expect("bundled JSON should parse");
        let google_models = presets["@ai-sdk/google"]
            .as_array()
            .expect("Google preset group");
        let ids: Vec<&str> = google_models
            .iter()
            .filter_map(|model| model.get("id").and_then(Value::as_str))
            .collect();
        assert!(ids.contains(&"gemini-4-carbon"));
        assert!(!ids.contains(&"gemini-4-argon"));
    }

    #[test]
    fn input_modalities_lookup_covers_bundled_declarations_and_rejects_unknown_ones() {
        // A text-only preset stays text-only (the Codex catalog generator uses
        // this as its confirmed-text-only registry).
        assert_eq!(
            input_modalities_for_model_id("deepseek-chat"),
            Some(vec!["text".to_string()])
        );
        // An image-capable preset keeps its full declared set.
        assert_eq!(
            input_modalities_for_model_id("deepseek-v4.1-flash"),
            Some(vec!["text".to_string(), "image".to_string()])
        );
        // Non-text modalities survive verbatim (Gemini presets declare audio).
        let gemini = input_modalities_for_model_id("gemini-2.5-flash")
            .expect("gemini-2.5-flash declares modalities");
        assert!(gemini.contains(&"audio".to_string()), "{gemini:?}");

        // Unknown or blank ids stay unknown so callers keep their own fallback.
        assert_eq!(input_modalities_for_model_id("no-such-model"), None);
        assert_eq!(input_modalities_for_model_id("   "), None);

        // Every bundled group's id with a `modalities.input` array stays
        // reachable through the index; entries without one (gpt-5.4-nano) must
        // stay unknown rather than resolving to an empty set.
        let presets: Value =
            serde_json::from_str(DEFAULT_PRESET_MODELS_JSON).expect("bundled JSON should parse");
        for models in presets.as_object().expect("preset groups").values() {
            for model in models.as_array().expect("group is an array") {
                let Some(id) = model.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let declared: Option<Vec<String>> = model
                    .pointer("/modalities/input")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .filter(|items: &Vec<String>| !items.is_empty());
                assert_eq!(
                    input_modalities_for_model_id(id),
                    declared,
                    "{id} modality lookup must mirror the bundled declaration"
                );
            }
        }
    }

    #[test]
    fn context_limit_lookup_covers_bundled_declarations_and_rejects_unknown_ones() {
        // A known model keeps the window its preset declares; this is the value
        // the Codex catalog generator uses before falling back to the neutral
        // 272k default.
        assert_eq!(
            context_limit_for_model_id("deepseek-v4.1-flash"),
            Some(1_000_000)
        );
        assert_eq!(context_limit_for_model_id("deepseek-chat"), Some(128_000));
        // Ids are trimmed before lookup.
        assert_eq!(context_limit_for_model_id(" gpt-5.6-sol "), Some(1_050_000));
        // Unknown or blank ids stay unknown so callers keep their own fallback.
        assert_eq!(context_limit_for_model_id("no-such-model"), None);
        assert_eq!(context_limit_for_model_id("   "), None);

        // Every bundled declaration with a positive `contextLimit` stays
        // reachable through the index.
        let presets: Value =
            serde_json::from_str(DEFAULT_PRESET_MODELS_JSON).expect("bundled JSON should parse");
        for models in presets.as_object().expect("preset groups").values() {
            for model in models.as_array().expect("group is an array") {
                let Some(id) = model.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let declared = model
                    .get("contextLimit")
                    .and_then(Value::as_u64)
                    .filter(|limit| *limit > 0);
                assert_eq!(context_limit_for_model_id(id), declared, "{id}");
            }
        }
    }

    #[test]
    fn single_field_lookups_match_l1_ids_case_insensitively_without_l2_fallthrough() {
        // Uppercase and mixed-case L1 ids resolve through the normalized keys.
        assert_eq!(
            display_name_for_model_id("GPT-6-ASTRA").as_deref(),
            Some("GPT-6 Astra")
        );
        assert_eq!(
            input_modalities_for_model_id("DEEPSEEK-CHAT"),
            Some(vec!["text".to_string()])
        );
        assert_eq!(context_limit_for_model_id("DEEPSEEK-CHAT"), Some(128_000));
        assert_eq!(output_limit_for_model_id("DeepSeek-Chat"), Some(8_192));
        assert!(supports_reasoning_for_model_id("GPT-6-ASTRA"));
        assert!(!supports_reasoning_for_model_id("DEEPSEEK-CHAT"));

        // Mixed-case lookups for a curated id that declares no modalities or
        // limits still stop at L1 and never fall through to models.dev.
        assert_eq!(display_name_for_model_id("GPT-5.4-NANO").as_deref(), Some("GPT-5.4 nano"));
        assert_eq!(input_modalities_for_model_id("GPT-5.4-NANO"), None);
        assert_eq!(context_limit_for_model_id("GPT-5.4-NANO"), None);
        assert_eq!(output_limit_for_model_id("GPT-5.4-NANO"), None);
        assert!(supports_reasoning_for_model_id("GPT-5.4-NANO"));
    }

    fn bundled_anthropic_models() -> Value {
        let presets: Value = serde_json::from_str(DEFAULT_PRESET_MODELS_JSON)
            .expect("bundled preset models JSON should parse");
        presets
            .get("@ai-sdk/anthropic")
            .cloned()
            .expect("Anthropic preset group should exist")
    }

    fn bundled_openai_models() -> Value {
        let presets: Value = serde_json::from_str(DEFAULT_PRESET_MODELS_JSON)
            .expect("bundled preset models JSON should parse");
        presets
            .get("@ai-sdk/openai")
            .cloned()
            .expect("OpenAI preset group should exist")
    }

    fn bundled_xai_models() -> Value {
        let presets: Value = serde_json::from_str(DEFAULT_PRESET_MODELS_JSON)
            .expect("bundled preset models JSON should parse");
        presets
            .get("@ai-sdk/xai")
            .cloned()
            .expect("xAI preset group should exist")
    }

    #[test]
    fn preset_model_limits_are_always_complete_pairs() {
        let presets: Value = serde_json::from_str(DEFAULT_PRESET_MODELS_JSON)
            .expect("bundled preset models JSON should parse");

        for (provider, models) in presets
            .as_object()
            .expect("preset model root should be an object")
        {
            for preset in models
                .as_array()
                .unwrap_or_else(|| panic!("preset group {provider} should be an array"))
            {
                let model_id = preset
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("<unknown>");
                assert_eq!(
                    preset.get("contextLimit").is_some(),
                    preset.get("outputLimit").is_some(),
                    "preset {provider}/{model_id} must define contextLimit and outputLimit together"
                );
            }
        }
    }

    fn model<'a>(models: &'a Value, model_id: &str) -> &'a Value {
        models
            .as_array()
            .expect("Anthropic preset group should be an array")
            .iter()
            .find(|model| model.get("id").and_then(Value::as_str) == Some(model_id))
            .unwrap_or_else(|| panic!("Anthropic preset model {model_id} should exist"))
    }

    fn assert_adaptive_variants(
        models: &Value,
        model_id: &str,
        effort_levels: &[&str],
        summarized: bool,
    ) {
        let variants = model(models, model_id)
            .get("variants")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{model_id} should define variants"));

        assert_eq!(
            variants.len(),
            effort_levels.len(),
            "{model_id} should expose exactly the supported effort levels"
        );

        for effort_level in effort_levels {
            let variant = variants
                .get(*effort_level)
                .unwrap_or_else(|| panic!("{model_id} should define the {effort_level} variant"));
            assert_eq!(
                variant.get("effort").and_then(Value::as_str),
                Some(*effort_level)
            );

            let thinking = variant
                .get("thinking")
                .and_then(Value::as_object)
                .unwrap_or_else(|| {
                    panic!("{model_id}/{effort_level} should enable adaptive thinking")
                });
            assert_eq!(
                thinking.get("type").and_then(Value::as_str),
                Some("adaptive")
            );
            assert!(
                thinking.get("budgetTokens").is_none(),
                "{model_id}/{effort_level} must not retain a fixed thinking budget"
            );
            assert!(
                thinking.get("effort").is_none(),
                "{model_id}/{effort_level} effort must be a sibling of thinking"
            );

            if summarized {
                assert_eq!(
                    thinking.get("display").and_then(Value::as_str),
                    Some("summarized"),
                    "{model_id}/{effort_level} should request visible thinking summaries"
                );
            } else {
                assert!(thinking.get("display").is_none());
            }
        }
    }

    fn assert_legacy_thinking_variants(models: &Value, model_id: &str) {
        let variants = model(models, model_id)
            .get("variants")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{model_id} should define variants"));

        assert_eq!(variants.len(), LEGACY_THINKING_LEVELS.len());
        for (variant_name, budget_tokens) in LEGACY_THINKING_LEVELS {
            let variant = variants
                .get(variant_name)
                .unwrap_or_else(|| panic!("{model_id} should define the {variant_name} variant"));
            assert!(
                variant.get("effort").is_none(),
                "{model_id}/{variant_name} should use a fixed thinking budget, not effort"
            );
            assert_eq!(
                variant.pointer("/thinking/type").and_then(Value::as_str),
                Some("enabled")
            );
            assert_eq!(
                variant
                    .pointer("/thinking/budgetTokens")
                    .and_then(Value::as_u64),
                Some(budget_tokens)
            );
        }
    }

    #[test]
    fn openai_presets_define_gpt_5_6_family_with_max_reasoning() {
        // The OpenAI preset list opens with the newest GPT-6.3 Astra, then
        // the 6.2 Astra / Sol pair, the previous Astra, then the 6.1
        // generation. GPT-6 Sol and Luna follow with the same capability set.
        const GPT_5_6_FAMILY_MODEL_IDS: [&str; 6] = [
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
        ];
        const LEADING_MODEL_IDS: [&str; 6] = [
            "gpt-6.3-astra",
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6-astra",
            "gpt-6.1-sol",
            "gpt-6.1-terra",
        ];
        const GPT_5_6_REASONING_LEVELS: [&str; 6] =
            ["none", "low", "medium", "high", "xhigh", "max"];

        let models = bundled_openai_models();
        let model_list = models
            .as_array()
            .expect("OpenAI preset group should be an array");
        let leading_model_ids: Vec<&str> = model_list
            .iter()
            .take(LEADING_MODEL_IDS.len())
            .filter_map(|preset| preset.get("id").and_then(Value::as_str))
            .collect();

        assert_eq!(leading_model_ids, LEADING_MODEL_IDS);
        assert!(
            model_list
                .iter()
                .all(|preset| preset.get("id").and_then(Value::as_str) != Some("gpt-5.6")),
            "the gpt-5.6 alias should not duplicate the canonical Sol preset"
        );

        for model_id in GPT_5_6_FAMILY_MODEL_IDS {
            let preset = model_list
                .iter()
                .find(|preset| preset.get("id").and_then(Value::as_str) == Some(model_id))
                .unwrap_or_else(|| panic!("OpenAI preset model {model_id} should exist"));

            assert_eq!(
                preset.get("contextLimit").and_then(Value::as_u64),
                Some(1_050_000)
            );
            assert_eq!(
                preset.get("outputLimit").and_then(Value::as_u64),
                Some(128_000)
            );
            assert_eq!(preset.get("reasoning").and_then(Value::as_bool), Some(true));
            assert_eq!(preset.get("tool_call").and_then(Value::as_bool), Some(true));
            assert_eq!(
                preset.get("temperature").and_then(Value::as_bool),
                Some(false)
            );
            assert_eq!(
                preset.get("attachment").and_then(Value::as_bool),
                Some(true)
            );
            assert_eq!(
                preset.pointer("/options/store").and_then(Value::as_bool),
                Some(false)
            );
            assert_eq!(
                preset.pointer("/modalities/input"),
                Some(&serde_json::json!(["text", "image"]))
            );
            assert_eq!(
                preset.pointer("/modalities/output"),
                Some(&serde_json::json!(["text"]))
            );

            let variants = preset
                .get("variants")
                .and_then(Value::as_object)
                .unwrap_or_else(|| panic!("{model_id} should define reasoning variants"));
            assert_eq!(variants.len(), GPT_5_6_REASONING_LEVELS.len());
            for reasoning_level in GPT_5_6_REASONING_LEVELS {
                let variant = variants.get(reasoning_level).unwrap_or_else(|| {
                    panic!("{model_id} should define the {reasoning_level} variant")
                });
                assert_eq!(
                    variant.get("reasoningEffort").and_then(Value::as_str),
                    Some(reasoning_level)
                );
                assert_eq!(
                    variant.get("reasoningSummary").and_then(Value::as_str),
                    Some("auto")
                );
                assert_eq!(
                    variant.get("textVerbosity").and_then(Value::as_str),
                    Some("medium")
                );
            }
        }
    }

    #[test]
    fn openai_presets_define_gpt_6_3_astra_with_audio_input() {
        // GPT-6.3 Astra is the only GPT-6.3 API id today. It adds native audio
        // input on top of the GPT-6.2 Astra capability set while keeping the
        // non-disableable five-level reasoning effort set.
        const REASONING_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

        let models = bundled_openai_models();
        let model_list = models
            .as_array()
            .expect("OpenAI preset group should be an array");
        let preset = model_list
            .iter()
            .find(|preset| preset.get("id").and_then(Value::as_str) == Some("gpt-6.3-astra"))
            .expect("gpt-6.3-astra preset should exist");

        assert_eq!(
            preset.get("name").and_then(Value::as_str),
            Some("GPT-6.3 Astra")
        );
        assert_eq!(
            preset.get("contextLimit").and_then(Value::as_u64),
            Some(1_050_000)
        );
        assert_eq!(
            preset.get("outputLimit").and_then(Value::as_u64),
            Some(128_000)
        );
        assert_eq!(preset.get("reasoning").and_then(Value::as_bool), Some(true));
        assert_eq!(preset.get("tool_call").and_then(Value::as_bool), Some(true));
        assert_eq!(
            preset.get("temperature").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            preset.get("attachment").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            preset.pointer("/options/store").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            preset.pointer("/modalities/input"),
            Some(&serde_json::json!(["text", "image", "audio"]))
        );
        assert_eq!(
            preset.pointer("/modalities/output"),
            Some(&serde_json::json!(["text"]))
        );

        let variants = preset
            .get("variants")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("gpt-6.3-astra should define reasoning variants"));
        assert_eq!(variants.len(), REASONING_LEVELS.len());
        for reasoning_level in REASONING_LEVELS {
            let variant = variants.get(reasoning_level).unwrap_or_else(|| {
                panic!("gpt-6.3-astra should define the {reasoning_level} variant")
            });
            assert_eq!(
                variant.get("reasoningEffort").and_then(Value::as_str),
                Some(reasoning_level)
            );
            assert_eq!(
                variant.get("reasoningSummary").and_then(Value::as_str),
                Some("auto")
            );
            assert_eq!(
                variant.get("textVerbosity").and_then(Value::as_str),
                Some("medium")
            );
        }
        for unsupported in ["none", "minimal"] {
            assert!(
                !variants.contains_key(unsupported),
                "gpt-6.3-astra does not accept `{unsupported}` as a reasoning effort"
            );
        }
    }

    #[test]
    fn deepseek_v41_flash_snapshots_are_ordered_newest_first() {
        const REASONING_LEVELS: [&str; 3] = ["low", "high", "max"];

        let presets: Value = serde_json::from_str(DEFAULT_PRESET_MODELS_JSON)
            .expect("bundled preset models JSON should parse");
        let models = presets
            .get("@ai-sdk/openai-compatible")
            .and_then(Value::as_array)
            .expect("openai-compatible preset group should be an array");
        let model_ids: Vec<&str> = models
            .iter()
            .filter_map(|preset| preset.get("id").and_then(Value::as_str))
            .collect();
        let find_index = |model_id: &str| {
            model_ids
                .iter()
                .position(|candidate| *candidate == model_id)
                .unwrap_or_else(|| panic!("{model_id} preset should exist"))
        };
        let base_index = find_index("deepseek-v4.1-flash");
        let snapshot_1214_index = find_index("deepseek-v4.1-flash-1214");
        let snapshot_1017_index = find_index("deepseek-v4.1-flash-1017");
        assert!(
            base_index < snapshot_1214_index && snapshot_1214_index < snapshot_1017_index,
            "deepseek-v4.1-flash-1214 must sit between the base preset and the 1017 snapshot"
        );

        let preset = &models[snapshot_1214_index];
        assert_eq!(
            preset.get("name").and_then(Value::as_str),
            Some("DeepSeek V4.1 Flash 1214")
        );
        assert_eq!(
            preset.get("contextLimit").and_then(Value::as_u64),
            Some(1_000_000)
        );
        assert_eq!(
            preset.get("outputLimit").and_then(Value::as_u64),
            Some(384_000)
        );
        assert_eq!(preset.get("reasoning").and_then(Value::as_bool), Some(true));
        assert_eq!(preset.get("tool_call").and_then(Value::as_bool), Some(true));
        assert_eq!(
            preset.get("temperature").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            preset.get("attachment").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            preset.pointer("/modalities/input"),
            Some(&serde_json::json!(["text", "image"]))
        );
        assert_eq!(
            preset.pointer("/modalities/output"),
            Some(&serde_json::json!(["text"]))
        );

        let variants = preset
            .get("variants")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("deepseek-v4.1-flash-1214 should define variants"));
        assert_eq!(variants.len(), REASONING_LEVELS.len());
        for reasoning_level in REASONING_LEVELS {
            let variant = variants.get(reasoning_level).unwrap_or_else(|| {
                panic!("deepseek-v4.1-flash-1214 should define the {reasoning_level} variant")
            });
            assert_eq!(
                variant.get("reasoningEffort").and_then(Value::as_str),
                Some(reasoning_level)
            );
        }
    }

    #[test]
    fn openai_presets_place_gpt_6_1_sol_before_gpt_6_sol_without_none_reasoning() {
        // The GPT-6.1 generation sits in front of the GPT-6 Sol id it
        // supersedes. Its API reasoning effort set excludes `none` and
        // `minimal`, unlike the GPT-6 Sol / 5.6 family.
        const GPT_6_1_SOL_REASONING_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

        let models = bundled_openai_models();
        let model_list = models
            .as_array()
            .expect("OpenAI preset group should be an array");
        let model_ids: Vec<&str> = model_list
            .iter()
            .filter_map(|preset| preset.get("id").and_then(Value::as_str))
            .collect();
        let sol_index = model_ids
            .iter()
            .position(|model_id| *model_id == "gpt-6-sol")
            .expect("gpt-6-sol preset should exist");
        let sol_61_index = model_ids
            .iter()
            .position(|model_id| *model_id == "gpt-6.1-sol")
            .expect("gpt-6.1-sol preset should exist");
        let terra_61_index = model_ids
            .iter()
            .position(|model_id| *model_id == "gpt-6.1-terra")
            .expect("gpt-6.1-terra preset should exist");
        assert!(sol_index > 0, "gpt-6-sol should not lead the OpenAI group");
        assert!(
            sol_61_index < terra_61_index && terra_61_index < sol_index,
            "the GPT-6.1 generation must sit in front of the id it supersedes"
        );

        let preset = model_list
            .iter()
            .find(|preset| preset.get("id").and_then(Value::as_str) == Some("gpt-6.1-sol"))
            .expect("gpt-6.1-sol preset should exist");
        assert_eq!(
            preset.get("name").and_then(Value::as_str),
            Some("GPT-6.1 Sol")
        );
        assert_eq!(
            preset.get("contextLimit").and_then(Value::as_u64),
            Some(1_050_000)
        );
        assert_eq!(
            preset.get("outputLimit").and_then(Value::as_u64),
            Some(128_000)
        );
        assert_eq!(preset.get("reasoning").and_then(Value::as_bool), Some(true));
        assert_eq!(preset.get("tool_call").and_then(Value::as_bool), Some(true));
        assert_eq!(
            preset.get("temperature").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            preset.get("attachment").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            preset.pointer("/options/store").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            preset.pointer("/modalities/input"),
            Some(&serde_json::json!(["text", "image"]))
        );
        assert_eq!(
            preset.pointer("/modalities/output"),
            Some(&serde_json::json!(["text"]))
        );

        let variants = preset
            .get("variants")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("gpt-6.1-sol should define reasoning variants"));
        assert_eq!(variants.len(), GPT_6_1_SOL_REASONING_LEVELS.len());
        for reasoning_level in GPT_6_1_SOL_REASONING_LEVELS {
            let variant = variants.get(reasoning_level).unwrap_or_else(|| {
                panic!("gpt-6.1-sol should define the {reasoning_level} variant")
            });
            assert_eq!(
                variant.get("reasoningEffort").and_then(Value::as_str),
                Some(reasoning_level)
            );
            assert_eq!(
                variant.get("reasoningSummary").and_then(Value::as_str),
                Some("auto")
            );
            assert_eq!(
                variant.get("textVerbosity").and_then(Value::as_str),
                Some("medium")
            );
        }
        for unsupported in ["none", "minimal"] {
            assert!(
                !variants.contains_key(unsupported),
                "gpt-6.1-sol does not accept `{unsupported}` as a reasoning effort"
            );
        }
    }

    #[test]
    fn xai_presets_define_canonical_grok_4_6_and_4_5_with_supported_reasoning() {
        const GROK_4_5_REASONING_LEVELS: [&str; 3] = ["low", "medium", "high"];
        const GROK_4_6_REASONING_LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];

        let models = bundled_xai_models();
        let model_list = models
            .as_array()
            .expect("xAI preset group should be an array");
        let model_ids: Vec<&str> = model_list
            .iter()
            .filter_map(|preset| preset.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(model_ids, ["grok-4.7", "grok-4.6", "grok-4.5"]);

        let assert_shared_grok_fields = |model_id: &str, reasoning_levels: &[&str]| {
            let preset = model_list
                .iter()
                .find(|preset| preset.get("id").and_then(Value::as_str) == Some(model_id))
                .unwrap_or_else(|| panic!("{model_id} preset should exist"));
            assert_eq!(
                preset.get("contextLimit").and_then(Value::as_u64),
                Some(500_000)
            );
            assert_eq!(
                preset.get("outputLimit").and_then(Value::as_u64),
                Some(500_000)
            );
            assert_eq!(preset.get("reasoning").and_then(Value::as_bool), Some(true));
            assert_eq!(preset.get("tool_call").and_then(Value::as_bool), Some(true));
            assert_eq!(
                preset.get("attachment").and_then(Value::as_bool),
                Some(true)
            );
            assert!(preset.get("temperature").is_none());
            assert_eq!(
                preset.pointer("/modalities/input"),
                Some(&serde_json::json!(["text", "image"]))
            );
            assert_eq!(
                preset.pointer("/modalities/output"),
                Some(&serde_json::json!(["text"]))
            );

            let variants = preset
                .get("variants")
                .and_then(Value::as_object)
                .unwrap_or_else(|| panic!("{model_id} should define reasoning variants"));
            assert_eq!(variants.len(), reasoning_levels.len());
            for reasoning_level in reasoning_levels {
                let variant = variants.get(*reasoning_level).unwrap_or_else(|| {
                    panic!("{model_id} should define the {reasoning_level} variant")
                });
                assert_eq!(
                    variant.get("reasoningEffort").and_then(Value::as_str),
                    Some(*reasoning_level)
                );
            }
        };

        assert_shared_grok_fields("grok-4.7", &GROK_4_6_REASONING_LEVELS);
        assert_shared_grok_fields("grok-4.6", &GROK_4_6_REASONING_LEVELS);
        assert_shared_grok_fields("grok-4.5", &GROK_4_5_REASONING_LEVELS);

        for alias in [
            "grok-4.7-latest",
            "grok-4.6-latest",
            "grok-4.5-latest",
            "grok-build-latest",
        ] {
            assert!(
                model_list
                    .iter()
                    .all(|model| model.get("id").and_then(Value::as_str) != Some(alias)),
                "{alias} should not duplicate a canonical Grok preset"
            );
        }
    }

    #[test]
    fn anthropic_presets_use_adaptive_thinking_for_claude_4_6_and_later() {
        let models = bundled_anthropic_models();

        for model_id in ["claude-opus-4-6", "claude-sonnet-4-6"] {
            assert_adaptive_variants(&models, model_id, &ADAPTIVE_EFFORT_LEVELS, false);
            assert_eq!(
                model(&models, model_id)
                    .get("contextLimit")
                    .and_then(Value::as_u64),
                Some(1_000_000)
            );
            assert_eq!(
                model(&models, model_id)
                    .get("outputLimit")
                    .and_then(Value::as_u64),
                Some(128_000)
            );
        }

        for model_id in [
            "claude-fable-5",
            "claude-sonnet-5-6",
            "claude-sonnet-5-5",
            "claude-sonnet-5",
            "claude-haiku-5-5",
            "claude-opus-5-6",
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
        ] {
            assert_adaptive_variants(&models, model_id, &EXTENDED_ADAPTIVE_EFFORT_LEVELS, true);
        }
    }

    #[test]
    fn claude_5_6_presets_are_ordered_above_5_5_with_adaptive_variants() {
        let models = bundled_anthropic_models();
        let model_ids: Vec<&str> = models
            .as_array()
            .expect("Anthropic preset group should be an array")
            .iter()
            .filter_map(|preset| preset.get("id").and_then(Value::as_str))
            .collect();
        let find_index = |model_id: &str| {
            model_ids
                .iter()
                .position(|candidate| *candidate == model_id)
                .unwrap_or_else(|| panic!("{model_id} preset should exist"))
        };
        assert_eq!(
            find_index("claude-opus-5-6") + 1,
            find_index("claude-opus-5-5"),
            "claude-opus-5-6 must sit directly before claude-opus-5-5"
        );
        assert_eq!(
            find_index("claude-sonnet-5-6") + 1,
            find_index("claude-sonnet-5-5"),
            "claude-sonnet-5-6 must sit directly before claude-sonnet-5-5"
        );

        for (model_id, name) in [
            ("claude-opus-5-6", "Claude Opus 5.6"),
            ("claude-sonnet-5-6", "Claude Sonnet 5.6"),
        ] {
            let preset = model(&models, model_id);
            assert_eq!(preset.get("name").and_then(Value::as_str), Some(name));
            assert_eq!(
                preset.get("contextLimit").and_then(Value::as_u64),
                Some(1_000_000)
            );
            assert_eq!(
                preset.get("outputLimit").and_then(Value::as_u64),
                Some(128_000)
            );
            assert_eq!(
                preset.pointer("/modalities/input"),
                Some(&json!(["text", "image", "pdf"]))
            );
            assert_eq!(
                preset.pointer("/modalities/output"),
                Some(&json!(["text"]))
            );
            assert_eq!(preset.get("reasoning").and_then(Value::as_bool), Some(true));
            assert_eq!(preset.get("tool_call").and_then(Value::as_bool), Some(true));
            assert_eq!(
                preset.get("temperature").and_then(Value::as_bool),
                Some(false)
            );
            assert_eq!(
                preset.get("attachment").and_then(Value::as_bool),
                Some(true)
            );

            let variants = preset
                .get("variants")
                .and_then(Value::as_object)
                .unwrap_or_else(|| panic!("{model_id} should define variants"));
            assert_eq!(variants.len(), EXTENDED_ADAPTIVE_EFFORT_LEVELS.len());
            for unsupported in ["none", "minimal"] {
                assert!(
                    !variants.contains_key(unsupported),
                    "{model_id} must not expose `{unsupported}`"
                );
            }
            for effort_level in EXTENDED_ADAPTIVE_EFFORT_LEVELS {
                let variant = variants
                    .get(effort_level)
                    .unwrap_or_else(|| panic!("{model_id} should define {effort_level}"));
                assert_eq!(
                    variant.pointer("/thinking/type").and_then(Value::as_str),
                    Some("adaptive")
                );
                assert_eq!(
                    variant.pointer("/thinking/display").and_then(Value::as_str),
                    Some("summarized")
                );
                assert_eq!(
                    variant.get("effort").and_then(Value::as_str),
                    Some(effort_level)
                );
            }
        }
    }

    #[test]
    fn kimi_k3_2_flash_preset_is_ordered_above_k3_1_pro_with_five_effort_levels() {
        let presets: Value = serde_json::from_str(DEFAULT_PRESET_MODELS_JSON)
            .expect("bundled preset models JSON should parse");
        let models = presets
            .get("@ai-sdk/openai-compatible")
            .and_then(Value::as_array)
            .expect("openai-compatible preset group should be an array");
        let model_ids: Vec<&str> = models
            .iter()
            .filter_map(|preset| preset.get("id").and_then(Value::as_str))
            .collect();
        let find_index = |model_id: &str| {
            model_ids
                .iter()
                .position(|candidate| *candidate == model_id)
                .unwrap_or_else(|| panic!("{model_id} preset should exist"))
        };
        let flash_index = find_index("kimi-k3.2-flash");
        assert_eq!(
            flash_index + 1,
            find_index("kimi-k3.1-pro"),
            "kimi-k3.2-flash must sit directly before kimi-k3.1-pro"
        );

        let preset = &models[flash_index];
        assert_eq!(
            preset.get("name").and_then(Value::as_str),
            Some("Kimi K3.2 Flash")
        );
        assert_eq!(
            preset.get("contextLimit").and_then(Value::as_u64),
            Some(1_048_576)
        );
        assert_eq!(
            preset.get("outputLimit").and_then(Value::as_u64),
            Some(1_048_576)
        );
        assert_eq!(
            preset.pointer("/modalities/input"),
            Some(&json!(["text", "image", "video"]))
        );
        assert_eq!(preset.pointer("/modalities/output"), Some(&json!(["text"])));
        assert_eq!(preset.get("reasoning").and_then(Value::as_bool), Some(true));
        assert_eq!(preset.get("tool_call").and_then(Value::as_bool), Some(true));
        assert_eq!(
            preset.get("attachment").and_then(Value::as_bool),
            Some(true)
        );
        assert!(
            preset.get("temperature").is_none(),
            "kimi-k3.2-flash fixes temperature at 1.0 and must not declare a temperature field"
        );

        let variants = preset
            .get("variants")
            .and_then(Value::as_object)
            .expect("kimi-k3.2-flash should define variants");
        assert_eq!(variants.len(), 5);
        assert!(!variants.contains_key("none"));
        for effort_level in ["low", "medium", "high", "xhigh", "max"] {
            let variant = variants
                .get(effort_level)
                .unwrap_or_else(|| panic!("kimi-k3.2-flash should define {effort_level}"));
            assert_eq!(
                variant.get("reasoningEffort").and_then(Value::as_str),
                Some(effort_level)
            );
        }
    }

    #[test]
    fn anthropic_presets_keep_legacy_thinking_budgets_on_older_models() {
        let models = bundled_anthropic_models();

        for model_id in [
            "claude-sonnet-4-5-20250929",
            "claude-haiku-4-5-20251001",
            "claude-opus-4-1",
            "claude-sonnet-4-0",
            "claude-3-7-sonnet-latest",
        ] {
            assert_legacy_thinking_variants(&models, model_id);
        }
    }

    #[test]
    fn structured_lookup_matches_ids_case_insensitively_and_trims_input() {
        let preset = find_preset_model_for_id("CLAUDE-SONNET-5-5", None)
            .expect("case-insensitive lookup should hit the bundled preset");
        // The preset keeps its own id casing; callers must not copy it upstream.
        assert_eq!(preset.id, "claude-sonnet-5-5");
        assert_eq!(preset.name, "Claude Sonnet 5.5");

        let trimmed = find_preset_model_for_id("  Gemini-2.5-Flash  ", None)
            .expect("trimmed lookup should hit the bundled preset");
        assert_eq!(trimmed.id, "gemini-2.5-flash");

        assert_eq!(find_preset_model_for_id("no-such-model", None), None);
        assert_eq!(find_preset_model_for_id("   ", None), None);
    }

    #[test]
    fn structured_lookup_prefers_the_requested_group_then_falls_back() {
        // The bundled groups have no duplicate ids today, so preference order is
        // exercised on a synthetic table where the same id exists twice.
        let groups = vec![
            (
                "@ai-sdk/openai".to_string(),
                vec![PresetModelSpec {
                    id: "shared-model".to_string(),
                    name: "OpenAI Shared".to_string(),
                    context_limit: Some(1),
                    ..PresetModelSpec::default()
                }],
            ),
            (
                "@ai-sdk/anthropic".to_string(),
                vec![PresetModelSpec {
                    id: "shared-model".to_string(),
                    name: "Anthropic Shared".to_string(),
                    context_limit: Some(2),
                    ..PresetModelSpec::default()
                }],
            ),
        ];

        let preferred = find_in_preset_groups(&groups, "shared-model", &["@ai-sdk/anthropic"])
            .expect("preferred group should win");
        assert_eq!(preferred.name, "Anthropic Shared");

        let fallback = find_in_preset_groups(&groups, "shared-model", &["@ai-sdk/xai"])
            .expect("unknown preferred group should fall back to file order");
        assert_eq!(fallback.name, "OpenAI Shared");

        // A known bundled id is still found when the preferred group misses.
        let bundled = find_preset_model_for_id_with_npms(
            "claude-sonnet-5-5",
            &["@ai-sdk/openai", "@ai-sdk/openai-compatible"],
        )
        .expect("global fallback should reach the Anthropic group");
        assert_eq!(bundled.name, "Claude Sonnet 5.5");
    }

    #[test]
    fn structured_lookup_parses_every_capability_field() {
        let preset =
            find_preset_model_for_id("gemini-2.5-flash", None).expect("bundled Gemini preset");
        assert_eq!(preset.context_limit, Some(1_048_576));
        assert_eq!(preset.output_limit, Some(65_536));
        assert_eq!(
            preset.input_modalities,
            Some(vec![
                "text".to_string(),
                "image".to_string(),
                "audio".to_string(),
                "video".to_string(),
                "pdf".to_string(),
            ])
        );
        assert_eq!(preset.output_modalities, Some(vec!["text".to_string()]));
        assert_eq!(preset.reasoning, Some(true));
        assert_eq!(preset.tool_call, Some(true));
        assert_eq!(preset.temperature, Some(true));
        assert_eq!(preset.attachment, Some(true));
        assert_eq!(preset.cost, None, "the bundled file carries no pricing");

        let variants = preset.variants.expect("variants object");
        assert_eq!(
            variants["no-thinking"]["thinkingConfig"]["thinkingBudget"],
            json!(0)
        );

        // A preset without limits/modalities leaves those fields unset rather
        // than materialising zeros or empty lists.
        let sparse = find_preset_model_for_id("gpt-5.4-nano", None).expect("bundled preset");
        assert_eq!(sparse.context_limit, None);
        assert_eq!(sparse.output_limit, None);
        assert_eq!(sparse.input_modalities, None);
        assert_eq!(sparse.attachment, None);
        assert!(sparse.options.is_some());
    }

    #[test]
    fn structured_lookup_parses_snake_case_cache_costs() {
        let preset = parse_preset_spec(&json!({
            "id": "cost-model",
            "name": "Cost Model",
            "cost": {
                "input": 1.5,
                "output": 2,
                "cache_read": 0.15,
                "cache_write": 1.8
            }
        }))
        .expect("cost preset parses");
        assert_eq!(
            preset.cost,
            Some(PresetModelCost {
                input: Some(1.5),
                output: Some(2.0),
                cache_read: Some(0.15),
                cache_write: Some(1.8),
            })
        );

        let camel = parse_preset_spec(&json!({
            "id": "camel-cost-model",
            "cost": { "cacheRead": 0.1, "cacheWrite": 0.2 }
        }))
        .expect("camelCost preset parses");
        assert_eq!(
            camel.cost,
            Some(PresetModelCost {
                input: None,
                output: None,
                cache_read: Some(0.1),
                cache_write: Some(0.2),
            })
        );
    }

    #[test]
    fn anthropic_opus_4_5_uses_effort_without_adaptive_thinking() {
        let models = bundled_anthropic_models();
        let variants = model(&models, "claude-opus-4-5-20251101")
            .get("variants")
            .and_then(Value::as_object)
            .expect("Claude Opus 4.5 should define variants");

        assert_eq!(variants.len(), 3);
        for effort_level in ["low", "medium", "high"] {
            let variant = variants
                .get(effort_level)
                .unwrap_or_else(|| panic!("Claude Opus 4.5 should define {effort_level}"));
            assert_eq!(
                variant.get("effort").and_then(Value::as_str),
                Some(effort_level)
            );
            assert!(variant.get("thinking").is_none());
        }
    }

    // ------------------------------------------------------------------------
    // L2 models.dev catalog fallback + hot-refreshable runtime indexes
    // ------------------------------------------------------------------------

    fn synthetic_indexes(curated: Option<&Value>, catalog: Option<&Value>) -> super::PresetRuntimeIndexes {
        super::build_runtime_indexes_from_parts(
            super::parse_curated_groups(curated),
            catalog,
        )
    }

    #[test]
    fn models_dev_only_model_resolves_from_l2_catalog() {
        // `kimi-k2-0905-preview` ships only in models.dev, not in the curated
        // preset_models.json. Canonical provider selection must prefer the
        // whitelisted `moonshotai` over the third-party `302ai` duplicate.
        let preset = find_preset_model_for_id("kimi-k2-0905-preview", None)
            .expect("L2 catalog model should resolve");
        assert_eq!(preset.id, "kimi-k2-0905-preview");
        assert_eq!(preset.name, "Kimi K2 0905");
        assert_eq!(preset.context_limit, Some(262_144));
        assert_eq!(preset.output_limit, Some(262_144));
        assert_eq!(preset.input_modalities, Some(vec!["text".to_string()]));
        assert_eq!(preset.output_modalities, Some(vec!["text".to_string()]));
        assert_eq!(preset.reasoning, Some(false));
        assert_eq!(preset.tool_call, Some(true));
        assert_eq!(preset.temperature, Some(true));
        assert_eq!(preset.attachment, Some(false));
        assert_eq!(
            preset.cost,
            Some(PresetModelCost {
                input: Some(0.6),
                output: Some(2.5),
                cache_read: Some(0.15),
                cache_write: None,
            })
        );

        // Single-field lookups use the same L2 catalog for ids absent from L1.
        assert_eq!(
            context_limit_for_model_id("gemini-flash-lite-latest"),
            Some(1_048_576)
        );
        assert_eq!(
            super::output_limit_for_model_id("gemini-flash-lite-latest"),
            Some(65_536)
        );
        assert_eq!(
            display_name_for_model_id("gemini-flash-lite-latest").as_deref(),
            Some("Gemini Flash-Lite Latest")
        );
        assert!(super::supports_reasoning_for_model_id(
            "gemini-flash-lite-latest"
        ));
        assert!(input_modalities_for_model_id("gemini-flash-lite-latest")
            .expect("catalog modalities")
            .contains(&"image".to_string()));
    }

    #[test]
    fn curated_presets_never_fall_through_to_models_dev_catalog() {
        // Real bundled regression guard: gpt-5.4-nano intentionally declares
        // no modalities in L1 even though models.dev lists image input.
        assert_eq!(input_modalities_for_model_id("gpt-5.4-nano"), None);

        let curated = json!({
            "@ai-sdk/openai": [
                { "id": "gpt-5.4-nano", "name": "Curated Nano", "reasoning": true }
            ]
        });
        let catalog = json!({
            "openai": {
                "npm": "@ai-sdk/openai",
                "models": {
                    "gpt-5.4-nano": {
                        "name": "Catalog Nano",
                        "limit": { "context": 400000, "output": 128000 },
                        "modalities": { "input": ["text", "image"], "output": ["text"] },
                        "reasoning": false,
                        "tool_call": true,
                        "temperature": false,
                        "attachment": true,
                        "cost": { "input": 1.0, "output": 4.0, "cache_read": 0.1, "cache_write": 0.2 }
                    },
                    "catalog-only": {
                        "name": "Catalog Only",
                        "limit": { "context": 200000, "output": 64000 },
                        "modalities": { "input": ["text", "image"], "output": ["text"] },
                        "reasoning": true,
                        "tool_call": true,
                        "temperature": true,
                        "attachment": false,
                        "cost": { "input": 0.5, "output": 1.5 }
                    }
                }
            }
        });
        let indexes = synthetic_indexes(Some(&curated), Some(&catalog));

        assert_eq!(
            super::display_name_in_indexes(&indexes, "gpt-5.4-nano").as_deref(),
            Some("Curated Nano")
        );
        assert_eq!(
            super::input_modalities_in_indexes(&indexes, "gpt-5.4-nano"),
            None
        );
        assert_eq!(
            super::context_limit_in_indexes(&indexes, "gpt-5.4-nano"),
            None
        );
        assert_eq!(
            super::output_limit_in_indexes(&indexes, "gpt-5.4-nano"),
            None
        );
        assert!(super::supports_reasoning_in_indexes(&indexes, "gpt-5.4-nano"));

        // The curated spec keeps L1 fields and never borrows L2-only fields.
        let resolved = find_in_preset_groups(&indexes.groups, "gpt-5.4-nano", &[])
            .expect("L1 spec");
        assert_eq!(resolved.name, "Curated Nano");
        assert_eq!(resolved.context_limit, None);
        assert_eq!(resolved.input_modalities, None);
        assert_eq!(resolved.reasoning, Some(true));
        // L1-first resolution returns the curated spec, never the L2 entry.
        let l1_first = find_in_preset_groups(&indexes.groups, "gpt-5.4-nano", &[])
            .or_else(|| super::find_in_catalog(&indexes, "gpt-5.4-nano", &[]))
            .expect("L1-first spec");
        assert_eq!(l1_first.name, "Curated Nano");
        assert_eq!(l1_first.context_limit, None);

        // Catalog-only ids still resolve from L2 with every parsed field.
        let catalog_spec =
            super::find_in_catalog(&indexes, "catalog-only", &[]).expect("L2 spec");
        assert_eq!(catalog_spec.name, "Catalog Only");
        assert_eq!(catalog_spec.context_limit, Some(200_000));
        assert_eq!(catalog_spec.output_limit, Some(64_000));
        assert_eq!(catalog_spec.tool_call, Some(true));
        assert_eq!(catalog_spec.temperature, Some(true));
        assert_eq!(
            super::input_modalities_in_indexes(&indexes, "catalog-only"),
            Some(vec!["text".to_string(), "image".to_string()])
        );
        assert_eq!(
            super::context_limit_in_indexes(&indexes, "catalog-only"),
            Some(200_000)
        );
        assert_eq!(
            super::output_limit_in_indexes(&indexes, "catalog-only"),
            Some(64_000)
        );
        assert!(super::supports_reasoning_in_indexes(&indexes, "catalog-only"));
        // Lookup is case-insensitive and preserves the catalog's own id casing.
        assert_eq!(
            super::catalog_spec_for_model_id(&indexes, "CATALOG-ONLY")
                .expect("case-insensitive L2 lookup")
                .id,
            "catalog-only"
        );
    }

    #[test]
    fn models_dev_catalog_selects_authoritative_provider_for_duplicate_ids() {
        let catalog = json!({
            "302ai": {
                "npm": "@ai-sdk/openai-compatible",
                "models": {
                    "claude-sonnet-4-6": {
                        "name": "Claude Sonnet 4.6",
                        "limit": { "context": 1000000, "output": 64000 },
                        "modalities": { "input": ["text", "image"], "output": ["text"] }
                    }
                }
            },
            "openai": {
                "npm": "@ai-sdk/openai",
                "models": {
                    "shared-official": { "name": "Shared" }
                }
            },
            "anthropic": {
                "npm": "@ai-sdk/anthropic",
                "models": {
                    "claude-sonnet-4-6": {
                        "name": "Claude Sonnet 4.6",
                        "limit": { "context": 200000, "output": 64000 },
                        "modalities": { "input": ["text", "image", "pdf"], "output": ["text"] }
                    },
                    "shared-official": { "name": "Shared" }
                }
            },
            "aggregator-a": {
                "npm": "@ai-sdk/openai-compatible",
                "models": {
                    "tie-model": { "name": "tie-model" }
                }
            },
            "aggregator-b": {
                "npm": "@ai-sdk/openai-compatible",
                "models": {
                    "tie-model": {
                        "name": "Readable Tie Model",
                        "limit": { "context": 128000, "output": 16000 },
                        "modalities": { "input": ["text", "image"], "output": ["text"] }
                    }
                }
            }
        });
        let indexes = synthetic_indexes(None, Some(&catalog));

        // Official provider order wins: anthropic beats 302ai, and anthropic
        // sits before openai in the authoritative list.
        let canonical = super::find_in_catalog(&indexes, "claude-sonnet-4-6", &[])
            .expect("canonical duplicate");
        assert_eq!(canonical.context_limit, Some(200_000));
        assert_eq!(
            super::select_canonical_catalog_entry(
                indexes.catalog_by_id.get("claude-sonnet-4-6").unwrap(),
                &[]
            )
            .unwrap()
            .provider_id,
            "anthropic"
        );
        assert_eq!(
            super::select_canonical_catalog_entry(
                indexes.catalog_by_id.get("shared-official").unwrap(),
                &[]
            )
            .unwrap()
            .provider_id,
            "anthropic"
        );

        // Caller preferred npms take precedence over official ordering.
        assert_eq!(
            super::select_canonical_catalog_entry(
                indexes.catalog_by_id.get("claude-sonnet-4-6").unwrap(),
                &["@ai-sdk/openai-compatible"]
            )
            .unwrap()
            .provider_id,
            "302ai"
        );
        // Preferred npm order is honored.
        assert_eq!(
            super::select_canonical_catalog_entry(
                indexes.catalog_by_id.get("claude-sonnet-4-6").unwrap(),
                &["@ai-sdk/openai", "@ai-sdk/anthropic"]
            )
            .unwrap()
            .provider_id,
            "anthropic"
        );

        // No preferred npms and no whitelisted provider: completeness decides.
        assert_eq!(
            super::select_canonical_catalog_entry(
                indexes.catalog_by_id.get("tie-model").unwrap(),
                &[]
            )
            .unwrap()
            .provider_id,
            "aggregator-b"
        );
    }

    #[test]
    fn models_dev_catalog_payload_dedupes_and_serializes_contract() {
        let catalog = json!({
            "302ai": {
                "npm": "@ai-sdk/openai-compatible",
                "models": {
                    "claude-sonnet-4-6": {
                        "name": "Claude Sonnet 4.6",
                        "limit": { "context": 1000000, "output": 64000 },
                        "modalities": { "input": ["text", "image"], "output": ["text"] },
                        "reasoning": true,
                        "tool_call": true,
                        "temperature": true,
                        "attachment": true,
                        "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.3, "cache_write": 3.75 }
                    },
                    "deprecated-model": { "status": "deprecated" },
                    "zeta-model": {
                        "name": "Zeta",
                        "limit": { "context": 1000, "output": 100 }
                    }
                }
            },
            "anthropic": {
                "npm": "@ai-sdk/anthropic",
                "models": {
                    "claude-sonnet-4-6": {
                        "name": "Claude Sonnet 4.6",
                        "limit": { "context": 1000000, "output": 128000 },
                        "modalities": { "input": ["text", "image", "pdf"], "output": ["text"] },
                        "reasoning": true,
                        "tool_call": true,
                        "temperature": true,
                        "attachment": true,
                        "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.3, "cache_write": 3.75 }
                    }
                }
            },
            "empty-provider": { "npm": "@ai-sdk/openai-compatible", "models": {} }
        });
        let payload = super::build_models_dev_catalog_payload(
            &crate::coding::open_code::free_models::EffectiveModelsDevCatalog {
                providers: catalog,
                source: "cache",
                updated_at: Some("2026-12-16T00:00:00Z".to_string()),
            },
        );

        assert_eq!(payload.status.source, "cache");
        assert_eq!(
            payload.status.updated_at.as_deref(),
            Some("2026-12-16T00:00:00Z")
        );
        assert_eq!(payload.status.provider_count, 2);
        assert_eq!(payload.status.model_count, 2);
        assert_eq!(
            payload
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["claude-sonnet-4-6", "zeta-model"]
        );

        let sonnet = &payload.models[0];
        assert_eq!(sonnet.provider_id, "anthropic");
        assert_eq!(sonnet.npm, "@ai-sdk/anthropic");
        assert_eq!(sonnet.output_limit, Some(128_000));
        let modalities = sonnet.modalities.as_ref().expect("modalities");
        assert_eq!(modalities.input, vec!["text", "image", "pdf"]);

        let serialized = serde_json::to_value(sonnet).expect("serialize catalog model");
        assert_eq!(serialized["providerId"], "anthropic");
        assert_eq!(serialized["contextLimit"], 1_000_000u64);
        assert_eq!(serialized["tool_call"], true);
        assert!(serialized.get("toolCall").is_none());
        assert_eq!(serialized["cost"]["cacheRead"], 0.3);
        assert_eq!(serialized["cost"]["cacheWrite"], 3.75);
        // Optional fields stay omitted when the catalog does not declare them.
        let zeta = serde_json::to_value(&payload.models[1]).expect("serialize zeta");
        assert!(zeta.get("modalities").is_none());
        assert!(zeta.get("cost").is_none());
        assert!(zeta.get("tool_call").is_none());
    }

    #[test]
    fn bundled_models_dev_catalog_payload_is_deduped_and_sorted() {
        let payload = super::load_models_dev_catalog_payload().expect("bundled catalog payload");
        assert_eq!(payload.status.source, "bundled");
        assert!(payload.status.updated_at.is_none());
        assert!(!payload.models.is_empty());
        assert_eq!(payload.status.model_count, payload.models.len());
        assert!(payload.status.provider_count > 100);

        assert!(payload
            .models
            .windows(2)
            .all(|pair| pair[0].id <= pair[1].id));
        let mut seen_lowercase = std::collections::HashSet::new();
        for model in &payload.models {
            assert!(
                seen_lowercase.insert(model.id.to_lowercase()),
                "duplicate catalog id {}",
                model.id
            );
            assert!(!model.npm.trim().is_empty(), "{} lacks npm", model.id);
        }

        let sonnet = payload
            .models
            .iter()
            .find(|model| model.id == "claude-sonnet-4-6")
            .expect("canonical Claude Sonnet 4.6 entry");
        assert_eq!(sonnet.provider_id, "anthropic");
        let nano = payload
            .models
            .iter()
            .find(|model| model.id == "gpt-5.4-nano")
            .expect("gpt-5.4-nano entry");
        assert_eq!(nano.provider_id, "openai");

        let status = super::get_models_dev_catalog_status().expect("catalog status");
        assert_eq!(status.source, payload.status.source);
        assert_eq!(status.provider_count, payload.status.provider_count);
        assert_eq!(status.model_count, payload.status.model_count);
        assert_eq!(status.updated_at, payload.status.updated_at);
    }

    #[test]
    fn invalidate_runtime_indexes_rebuilds_on_next_lookup() {
        let first = super::runtime_indexes();
        let cached = super::runtime_indexes();
        assert!(std::sync::Arc::ptr_eq(&first, &cached));

        super::invalidate_runtime_indexes();

        let rebuilt = super::runtime_indexes();
        assert!(!std::sync::Arc::ptr_eq(&first, &rebuilt));
    }
    fn valid_non_chat_preset_entry() -> Value {
        json!({
            "id": "unit-test-embedding",
            "name": "Unit Test Embedding",
            "developer": "openai",
            "modelType": "embedding",
            "protocols": ["openai-embeddings"],
            "modalities": { "input": ["text"], "output": ["text"] },
            "futureField": { "nested": true }
        })
    }

    #[test]
    fn bundled_non_chat_preset_models_is_valid_and_unique() {
        let data: Value = serde_json::from_str(super::DEFAULT_NON_CHAT_PRESET_MODELS_JSON)
            .expect("bundled non-chat preset models JSON should parse");
        assert!(super::is_valid_non_chat_preset_models(&data));

        let items = data
            .as_array()
            .expect("non-chat preset models should be an array");
        assert_eq!(items.len(), 151);

        let mut seen_ids = std::collections::HashSet::new();
        let mut covered_protocols = std::collections::HashSet::new();
        let mut covered_types = std::collections::HashSet::new();
        for item in items {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .expect("entry id should be a string");
            assert!(
                seen_ids.insert(id.to_lowercase()),
                "duplicate non-chat preset id: {id}"
            );

            let model_type = item
                .get("modelType")
                .and_then(Value::as_str)
                .expect("entry modelType should be a string");
            covered_types.insert(model_type.to_string());
            for compatible in item
                .get("compatibleModelTypes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                covered_types.insert(
                    compatible
                        .as_str()
                        .expect("compatible model type should be a string")
                        .to_string(),
                );
            }

            for protocol in item
                .get("protocols")
                .and_then(Value::as_array)
                .expect("entry protocols should be an array")
            {
                covered_protocols.insert(
                    protocol
                        .as_str()
                        .expect("protocol should be a string")
                        .to_string(),
                );
            }
        }

        for protocol in [
            "openai-embeddings",
            "jina-embeddings",
            "gemini-embeddings",
            "jina-rerank",
            "typesafe-systemone",
            "openai-decisions",
            "openai-image-generation",
            "openai-image-edit",
            "openai-video",
            "seedance-video",
            "openai-audio-speech",
            "openai-audio-transcriptions",
            "openai-audio-translations",
        ] {
            assert!(
                covered_protocols.contains(protocol),
                "missing non-chat protocol coverage: {protocol}"
            );
        }

        for model_type in [
            "embedding",
            "rerank",
            "image",
            "video",
            "audio",
            "systemone",
            "decisions",
        ] {
            assert!(
                covered_types.contains(model_type),
                "missing non-chat model type coverage: {model_type}"
            );
        }
    }

    #[test]
    fn non_chat_preset_models_validator_rejects_empty_and_invalid_payloads() {
        assert!(super::is_valid_non_chat_preset_models(
            &json!([valid_non_chat_preset_entry()])
        ));
        // At least one valid entry is required; malformed siblings are ignored.
        assert!(super::is_valid_non_chat_preset_models(&json!([
            "not-an-object",
            { "id": "partial" },
            valid_non_chat_preset_entry()
        ])));

        assert!(!super::is_valid_non_chat_preset_models(&json!(null)));
        assert!(!super::is_valid_non_chat_preset_models(&json!({})));
        assert!(!super::is_valid_non_chat_preset_models(&json!([])));
        assert!(!super::is_valid_non_chat_preset_models(&json!([
            "not-an-object"
        ])));
        assert!(!super::is_valid_non_chat_preset_models(&json!([{}])));

        for field in ["id", "name", "developer", "modelType"] {
            let mut entry = valid_non_chat_preset_entry();
            entry
                .as_object_mut()
                .expect("entry should be an object")
                .insert(field.to_string(), json!(""));
            assert!(
                !super::is_valid_non_chat_preset_models(&json!([entry])),
                "blank {field} should be rejected"
            );

            let mut entry = valid_non_chat_preset_entry();
            entry
                .as_object_mut()
                .expect("entry should be an object")
                .remove(field);
            assert!(
                !super::is_valid_non_chat_preset_models(&json!([entry])),
                "missing {field} should be rejected"
            );
        }

        for invalid_protocols in [
            json!(null),
            json!([]),
            json!([""]),
            json!(["   "]),
            json!([1]),
            json!("openai-embeddings"),
        ] {
            let mut entry = valid_non_chat_preset_entry();
            entry
                .as_object_mut()
                .expect("entry should be an object")
                .insert("protocols".to_string(), invalid_protocols);
            assert!(!super::is_valid_non_chat_preset_models(&json!([
                entry
            ])));
        }

        for (input, output) in [
            (json!([]), json!(["text"])),
            (json!(["text"]), json!([])),
            (json!([" "]), json!(["text"])),
            (json!(["text"]), json!([1])),
            (json!("text"), json!(["text"])),
        ] {
            let mut entry = valid_non_chat_preset_entry();
            entry
                .as_object_mut()
                .expect("entry should be an object")
                .insert(
                    "modalities".to_string(),
                    json!({ "input": input, "output": output }),
                );
            assert!(!super::is_valid_non_chat_preset_models(&json!([
                entry
            ])));
        }

        let mut entry = valid_non_chat_preset_entry();
        entry
            .as_object_mut()
            .expect("entry should be an object")
            .remove("modalities");
        assert!(!super::is_valid_non_chat_preset_models(&json!([entry])));
    }

    #[test]
    fn load_cached_non_chat_preset_models_falls_back_to_bundled() {
        let loaded = super::load_cached_non_chat_preset_models()
            .expect("loading non-chat presets should not fail");
        let expected: Value = serde_json::from_str(super::DEFAULT_NON_CHAT_PRESET_MODELS_JSON)
            .expect("bundled non-chat JSON should parse");
        assert_eq!(loaded, Some(expected));
    }

}
