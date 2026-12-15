use indexmap::IndexMap;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use crate::host::Emitter;

use super::adapter;
use super::types::*;
use super::v2_migration;
use crate::coding::all_api_hub;
use crate::coding::db_id::db_new_id;
use crate::coding::prompt_file::{read_prompt_content_file, write_prompt_content_file};
use crate::coding::runtime_location;
use crate::coding::skills::commands::resync_all_skills_if_tool_path_changed;
use crate::db::helpers::{
    db_count, db_delete, db_get, db_list, db_max_i64, db_patch_fields, db_put,
    db_update_applied_status,
};
use crate::db::schema::{
    Cli, CliConfigKind, DbTable, JsonFieldPath, OrderDirection, OrderField, OrderSpec,
};
use crate::db::SqliteDbState;

// ============================================================================
// Helper Functions
// ============================================================================

const OMO_CANONICAL_PLUGIN: &str = "oh-my-openagent";
const OMO_LEGACY_PLUGIN: &str = "oh-my-opencode";
const OMO_SLIM_PLUGIN: &str = "oh-my-opencode-slim";

pub(crate) fn opencode_plugin_package_name(plugin_name: &str) -> &str {
    let trimmed_plugin_name = plugin_name.trim();
    if trimmed_plugin_name.is_empty() {
        return trimmed_plugin_name;
    }

    if !trimmed_plugin_name.starts_with('@') {
        return trimmed_plugin_name
            .rsplit_once('@')
            .map(|(package_name, _)| package_name)
            .filter(|package_name| !package_name.is_empty())
            .unwrap_or(trimmed_plugin_name);
    }

    let Some(scope_separator_index) = trimmed_plugin_name.find('/') else {
        return trimmed_plugin_name;
    };
    let package_and_suffix = &trimmed_plugin_name[scope_separator_index + 1..];
    let Some(version_separator_index) = package_and_suffix.rfind('@') else {
        return trimmed_plugin_name;
    };

    &trimmed_plugin_name[..scope_separator_index + 1 + version_separator_index]
}

pub(crate) fn normalize_opencode_plugin_name(plugin_name: &str) -> String {
    let trimmed_plugin_name = plugin_name.trim();
    if trimmed_plugin_name == OMO_LEGACY_PLUGIN {
        return "oh-my-openagent".to_string();
    }

    if let Some(version_suffix) = trimmed_plugin_name.strip_prefix("oh-my-opencode@") {
        return format!("oh-my-openagent@{}", version_suffix);
    }

    trimmed_plugin_name.to_string()
}

fn has_opencode_plugin_version_suffix(plugin_name: &str) -> bool {
    opencode_plugin_package_name(plugin_name) != plugin_name.trim()
}

fn normalize_opencode_plugin_entry(plugin_entry: &OpenCodePluginEntry) -> OpenCodePluginEntry {
    match plugin_entry {
        OpenCodePluginEntry::Name(plugin_name) => {
            OpenCodePluginEntry::Name(normalize_opencode_plugin_name(plugin_name))
        }
        OpenCodePluginEntry::NameWithOptions((plugin_name, plugin_options)) => {
            OpenCodePluginEntry::NameWithOptions((
                normalize_opencode_plugin_name(plugin_name),
                plugin_options.clone(),
            ))
        }
    }
}

fn plugin_entry_options(
    plugin_entry: &OpenCodePluginEntry,
) -> Option<&serde_json::Map<String, serde_json::Value>> {
    match plugin_entry {
        OpenCodePluginEntry::Name(_) => None,
        OpenCodePluginEntry::NameWithOptions((_, plugin_options)) => Some(plugin_options),
    }
}

fn build_opencode_plugin_entry(
    plugin_name: String,
    plugin_options: Option<serde_json::Map<String, serde_json::Value>>,
) -> OpenCodePluginEntry {
    match plugin_options {
        Some(plugin_options) => OpenCodePluginEntry::NameWithOptions((plugin_name, plugin_options)),
        None => OpenCodePluginEntry::Name(plugin_name),
    }
}

fn merged_opencode_plugin_entry(
    existing_entry: &OpenCodePluginEntry,
    candidate_entry: OpenCodePluginEntry,
) -> OpenCodePluginEntry {
    let existing_name = existing_entry.name();
    let candidate_name = candidate_entry.name();

    let merged_name = if existing_name != candidate_name
        && canonical_omo_plugin_package_name(existing_name) == Some(OMO_CANONICAL_PLUGIN)
        && canonical_omo_plugin_package_name(candidate_name) == Some(OMO_CANONICAL_PLUGIN)
    {
        match (
            has_opencode_plugin_version_suffix(existing_name),
            has_opencode_plugin_version_suffix(candidate_name),
        ) {
            (true, false) => existing_name.to_string(),
            (false, true) => candidate_name.to_string(),
            _ => candidate_name.to_string(),
        }
    } else {
        existing_name.to_string()
    };

    let merged_options = plugin_entry_options(existing_entry)
        .cloned()
        .or_else(|| plugin_entry_options(&candidate_entry).cloned());

    build_opencode_plugin_entry(merged_name, merged_options)
}

fn canonical_omo_plugin_package_name(plugin_name: &str) -> Option<&'static str> {
    match opencode_plugin_package_name(plugin_name) {
        OMO_CANONICAL_PLUGIN | OMO_LEGACY_PLUGIN => Some(OMO_CANONICAL_PLUGIN),
        OMO_SLIM_PLUGIN => Some(OMO_SLIM_PLUGIN),
        _ => None,
    }
}

pub(crate) fn is_opencode_plugin_equivalent(
    left_plugin_name: &str,
    right_plugin_name: &str,
) -> bool {
    let normalized_left = normalize_opencode_plugin_name(left_plugin_name);
    let normalized_right = normalize_opencode_plugin_name(right_plugin_name);

    match (
        canonical_omo_plugin_package_name(&normalized_left),
        canonical_omo_plugin_package_name(&normalized_right),
    ) {
        (Some(left_omo_package), Some(right_omo_package)) => left_omo_package == right_omo_package,
        _ => normalized_left == normalized_right,
    }
}

pub(crate) fn sanitize_opencode_plugin_list(
    plugin_entries: &[OpenCodePluginEntry],
) -> Vec<OpenCodePluginEntry> {
    let mut sanitized_plugin_entries: Vec<OpenCodePluginEntry> = Vec::new();

    for plugin_entry in plugin_entries {
        let normalized_plugin_entry = normalize_opencode_plugin_entry(plugin_entry);
        let normalized_plugin_name = normalized_plugin_entry.name().trim();
        if normalized_plugin_name.is_empty() {
            continue;
        }

        if let Some(existing_index) = sanitized_plugin_entries.iter().position(|existing_plugin| {
            is_opencode_plugin_equivalent(existing_plugin.name(), normalized_plugin_name)
        }) {
            let merged_plugin_entry = merged_opencode_plugin_entry(
                &sanitized_plugin_entries[existing_index],
                normalized_plugin_entry,
            );
            sanitized_plugin_entries[existing_index] = merged_plugin_entry;
            continue;
        }

        sanitized_plugin_entries.push(normalized_plugin_entry);
    }

    sanitized_plugin_entries
}

fn normalize_favorite_plugin_name(plugin_name: &str) -> String {
    normalize_opencode_plugin_name(plugin_name)
}

fn favorite_plugin_aliases(plugin_name: &str) -> Vec<String> {
    let normalized_plugin_name = normalize_favorite_plugin_name(plugin_name);
    if let Some(version_suffix) = normalized_plugin_name
        .strip_prefix("oh-my-openagent@")
        .map(|suffix| suffix.to_string())
    {
        return vec![
            normalized_plugin_name,
            format!("oh-my-opencode@{}", version_suffix),
        ];
    }

    if normalized_plugin_name == "oh-my-openagent" {
        return vec![normalized_plugin_name, "oh-my-opencode".to_string()];
    }

    vec![normalized_plugin_name]
}

fn favorite_plugin_record_name(record: &Value) -> String {
    record
        .get("plugin_name")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string()
}

fn favorite_plugin_record_created_at(record: &Value) -> &str {
    record
        .get("created_at")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
}

fn is_canonical_favorite_plugin_name(plugin_name: &str) -> bool {
    normalize_favorite_plugin_name(plugin_name) == plugin_name
}

fn should_replace_favorite_plugin_record(existing: &Value, candidate: &Value) -> bool {
    let existing_is_canonical =
        is_canonical_favorite_plugin_name(&favorite_plugin_record_name(existing));
    let candidate_is_canonical =
        is_canonical_favorite_plugin_name(&favorite_plugin_record_name(candidate));

    if existing_is_canonical != candidate_is_canonical {
        return candidate_is_canonical;
    }

    favorite_plugin_record_created_at(candidate) > favorite_plugin_record_created_at(existing)
}

fn dedupe_favorite_plugin_records(records: Vec<Value>) -> Vec<Value> {
    let mut records_by_plugin_name: IndexMap<String, Value> = IndexMap::new();

    for record in records {
        let normalized_plugin_name =
            normalize_favorite_plugin_name(&favorite_plugin_record_name(&record));

        if let Some(existing_record) = records_by_plugin_name.get(&normalized_plugin_name) {
            if should_replace_favorite_plugin_record(existing_record, &record) {
                records_by_plugin_name.insert(normalized_plugin_name, record);
            }
            continue;
        }

        records_by_plugin_name.insert(normalized_plugin_name, record);
    }

    let mut deduped_records: Vec<Value> = records_by_plugin_name.into_values().collect();
    deduped_records.sort_by(|left, right| {
        favorite_plugin_record_created_at(left).cmp(favorite_plugin_record_created_at(right))
    });
    deduped_records
}

/// npm package whose request schema only understands `reasoningEffort`.
const OPENAI_COMPATIBLE_NPM: &str = "@ai-sdk/openai-compatible";

/// Reasoning effort spellings that OpenCode and `@ai-sdk/openai-compatible`
/// upstreams understand. Anything else has no `reasoningEffort` equivalent and
/// must not be invented.
fn canonical_reasoning_effort(value: &str) -> Option<String> {
    let normalized = value.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "none" | "off" | "disabled" => Some("none".to_string()),
        "minimal" | "min" => Some("minimal".to_string()),
        "low" | "medium" | "high" | "xhigh" | "max" => Some(normalized),
        _ => None,
    }
}

/// Gemini thinking budgets only partly map onto `reasoningEffort`: `0` disables
/// thinking, positive budgets use the same thresholds as the gateway
/// transformer, and negative budgets mean dynamic thinking, which has no
/// equivalent and must stay unset.
fn reasoning_effort_from_thinking_budget(budget: i64) -> Option<&'static str> {
    Some(match budget {
        0 => "none",
        1..=1024 => "minimal",
        1025..=4096 => "low",
        4097..=10240 => "medium",
        10241..=32768 => "high",
        32769.. => "xhigh",
        _ => return None,
    })
}

/// Effort level implied by one variant, preferring explicit labels
/// (`thinkingLevel`, then the variant name the user picks in the UI) over the
/// derived thinking budget. Returns `None` when nothing equivalent can be
/// derived, so callers keep the variant untouched instead of inventing a value.
fn variant_reasoning_effort(variant_name: &str, thinking: &Value) -> Option<String> {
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
        .map(str::to_string)
}

/// Rewrite Google-SDK-style `thinkingConfig` variant options into the
/// `reasoningEffort` spelling on `@ai-sdk/openai-compatible` providers.
///
/// `thinkingConfig` is the `@ai-sdk/google` package's option and never reaches
/// an OpenAI-compatible upstream. OpenCode 1.x masked the mistake by merging
/// auto-generated `reasoningEffort` variants with the configured ones, but
/// OpenCode 2.x uses configured variants verbatim and silently drops
/// `thinkingConfig` on the OpenAI-compatible path, so the thinking level
/// disappeared from upstream requests. Variants without a derivable equivalent
/// (budget-only dynamic-thinking variants) stay untouched.
fn normalize_openai_compatible_variants(config: &mut OpenCodeConfig) {
    let Some(providers) = config.provider.as_mut() else {
        return;
    };
    for provider in providers.values_mut() {
        if provider.npm.as_deref() != Some(OPENAI_COMPATIBLE_NPM) {
            continue;
        }
        for model in provider.models.values_mut() {
            let Some(variants) = model.variants.as_mut().and_then(Value::as_object_mut) else {
                continue;
            };
            for (variant_name, options) in variants.iter_mut() {
                let Some(options) = options.as_object_mut() else {
                    continue;
                };
                let Some(thinking) = options.get("thinkingConfig") else {
                    continue;
                };
                let Some(effort) = variant_reasoning_effort(variant_name, thinking) else {
                    continue;
                };
                options.remove("thinkingConfig");
                options.insert("reasoningEffort".to_string(), Value::String(effort));
            }
        }
    }
}

/// Sanitize a config before it is written to disk or mirrored into the
/// favorite-provider snapshot, so both carry the same normalized spellings.
fn sanitize_opencode_config(config: &OpenCodeConfig) -> OpenCodeConfig {
    let mut sanitized_config = config.clone();
    normalize_openai_compatible_variants(&mut sanitized_config);
    sanitized_config.plugin = sanitized_config
        .plugin
        .as_ref()
        .map(|plugin_names| sanitize_opencode_plugin_list(plugin_names))
        .filter(|plugin_names| !plugin_names.is_empty());
    sanitized_config
}

async fn write_opencode_config_file(
    state: crate::host::State<'_, SqliteDbState>,
    config: &OpenCodeConfig,
) -> Result<(), String> {
    let config_path_str = get_opencode_config_path(state).await?;
    write_opencode_config_at(Path::new(&config_path_str), config)
}

/// Write a typed OpenCode config to an explicit path, honoring the V2 on-disk
/// shape. Shared with the gateway plugin integration.
pub(crate) fn write_opencode_config_at(
    config_path: &Path,
    config: &OpenCodeConfig,
) -> Result<(), String> {
    if let Some(parent) = config_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create config directory: {}", e))?;
        }
    }

    let mut config_value = serde_json::to_value(sanitize_opencode_config(config))
        .map_err(|e| format!("Failed to serialize config: {}", e))?;
    if v2_migration::is_active(config_path) {
        config_value = v2_migration::v1_to_v2_value(config_value)?;
    }
    let json_content = serde_json::to_string_pretty(&config_value)
        .map_err(|e| format!("Failed to serialize config: {}", e))?;

    fs::write(config_path, json_content)
        .map_err(|e| format!("Failed to write config file: {}", e))?;

    Ok(())
}

/// Read a typed OpenCode config from an explicit path, converting the V2 disk
/// shape back to the editor shape first.
pub(crate) fn read_opencode_config_at(config_path: &Path) -> Result<OpenCodeConfig, String> {
    if !config_path.exists() {
        return Ok(
            serde_json::from_value(serde_json::json!({})).expect("empty OpenCode config is valid")
        );
    }
    let content = fs::read_to_string(config_path)
        .map_err(|e| format!("Failed to read config file: {}", e))?;
    let mut value: serde_json::Value =
        json5::from_str(&content).map_err(|error| error.to_string())?;
    if v2_migration::is_active(config_path) {
        value = v2_migration::v2_to_v1_value(value)?;
    }
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// Upsert one `provider.<key>` entry, preserving every other provider, unknown
/// top-level field and key order before writing through the V2-aware writer.
pub(crate) fn upsert_opencode_provider_at(
    config_path: &Path,
    provider_key: &str,
    provider: serde_json::Value,
) -> Result<(), String> {
    let mut config = read_opencode_config_at(config_path)?;
    let provider = serde_json::from_value(provider)
        .map_err(|error| format!("Invalid OpenCode provider config: {error}"))?;
    config
        .provider
        .get_or_insert_with(IndexMap::new)
        .insert(provider_key.to_string(), provider);
    write_opencode_config_at(config_path, &config)
}

/// Upsert a provider and refresh the favorite-provider mirror, mirroring
/// `apply_config_internal`'s side effects for non-command callers.
pub(crate) async fn upsert_opencode_plugin_provider(
    db: &SqliteDbState,
    config_path: &Path,
    provider_key: &str,
    provider: serde_json::Value,
) -> Result<(), String> {
    upsert_opencode_provider_at(config_path, provider_key, provider)?;
    let config = read_opencode_config_at(config_path)?;
    sync_providers_from_config(db, &config).await
}

/// Read one `provider.<key>` entry as JSON for in-place model refreshes.
pub(crate) fn read_opencode_provider_at(
    config_path: &Path,
    provider_key: &str,
) -> Result<Option<serde_json::Value>, String> {
    Ok(read_opencode_config_at(config_path)?
        .provider
        .and_then(|providers| providers.get(provider_key).cloned())
        .and_then(|provider| serde_json::to_value(provider).ok()))
}

#[cfg(test)]
mod tests {
    use super::{
        is_opencode_plugin_equivalent, normalize_openai_compatible_variants,
        opencode_plugin_package_name, sanitize_opencode_plugin_list,
    };
    use crate::coding::open_code::types::OpenCodePluginEntry;
    use serde_json::json;

    #[test]
    fn normalize_variants_rewrite_thinking_config_for_openai_compatible_providers() {
        let config = json!({
            "provider": {
                "cpa": {
                    "npm": "@ai-sdk/openai-compatible",
                    "models": {
                        "gemini-3.8-flash-high": {
                            "name": "Gemini 3.8 Flash",
                            "reasoning": true,
                            "variants": {
                                "low": { "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "low" } },
                                "high": { "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "high" } },
                                "max": { "thinkingConfig": { "includeThoughts": true, "thinkingBudget": 32768 } }
                            }
                        }
                    }
                },
                "google": {
                    "npm": "@ai-sdk/google",
                    "models": {
                        "gemini-3.7-flash": {
                            "variants": {
                                "high": { "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "high" } }
                            }
                        }
                    }
                }
            }
        });
        let mut config: crate::coding::open_code::types::OpenCodeConfig =
            serde_json::from_value(config).expect("config should deserialize");

        normalize_openai_compatible_variants(&mut config);

        let serialized = serde_json::to_value(&config).expect("config should serialize");
        let variants =
            &serialized["provider"]["cpa"]["models"]["gemini-3.8-flash-high"]["variants"];
        assert_eq!(
            variants["low"],
            json!({ "reasoningEffort": "low" }),
            "thinkingLevel is carried over as reasoningEffort"
        );
        assert_eq!(variants["high"], json!({ "reasoningEffort": "high" }));
        assert_eq!(
            variants["max"],
            json!({ "reasoningEffort": "max" }),
            "budget-only variants fall back to the variant name"
        );
        assert_eq!(
            serialized["provider"]["google"]["models"]["gemini-3.7-flash"]["variants"]["high"],
            json!({ "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "high" } }),
            "native Google package providers keep thinkingConfig"
        );
    }

    #[test]
    fn normalize_variants_keep_other_options_and_handle_missing_thinking_level() {
        let config = json!({
            "provider": {
                "cpa": {
                    "npm": "@ai-sdk/openai-compatible",
                    "models": {
                        "gemini-flash": {
                            "variants": {
                                "high": { "thinkingConfig": { "includeThoughts": true }, "reasoningSummary": "auto" },
                                "custom": "not-an-object"
                            }
                        }
                    }
                }
            }
        });
        let mut config: crate::coding::open_code::types::OpenCodeConfig =
            serde_json::from_value(config).expect("config should deserialize");

        normalize_openai_compatible_variants(&mut config);

        let serialized = serde_json::to_value(&config).expect("config should serialize");
        let variants = &serialized["provider"]["cpa"]["models"]["gemini-flash"]["variants"];
        assert_eq!(
            variants["high"],
            json!({ "reasoningEffort": "high", "reasoningSummary": "auto" }),
            "sibling options survive and a missing thinkingLevel falls back to the variant name"
        );
        assert_eq!(variants["custom"], json!("not-an-object"));
    }

    #[test]
    fn normalize_variants_map_budget_only_variants_to_effort() {
        let config = json!({
            "provider": {
                "cpa": {
                    "npm": "@ai-sdk/openai-compatible",
                    "models": {
                        "gemini-2.5-flash": {
                            "variants": {
                                "no-thinking": { "thinkingConfig": { "thinkingBudget": 0 } },
                                "custom": { "thinkingConfig": { "thinkingBudget": 4096 } },
                                "auto": { "thinkingConfig": { "includeThoughts": true, "thinkingBudget": -1 } }
                            }
                        }
                    }
                }
            }
        });
        let mut config: crate::coding::open_code::types::OpenCodeConfig =
            serde_json::from_value(config).expect("config should deserialize");

        normalize_openai_compatible_variants(&mut config);

        let serialized = serde_json::to_value(&config).expect("config should serialize");
        let variants = &serialized["provider"]["cpa"]["models"]["gemini-2.5-flash"]["variants"];
        assert_eq!(
            variants["no-thinking"],
            json!({ "reasoningEffort": "none" }),
            "a zero thinking budget disables thinking"
        );
        assert_eq!(
            variants["custom"],
            json!({ "reasoningEffort": "low" }),
            "positive thinking budgets reuse the gateway thresholds"
        );
        assert_eq!(
            variants["auto"],
            json!({ "thinkingConfig": { "includeThoughts": true, "thinkingBudget": -1 } }),
            "dynamic thinking has no effort equivalent and stays untouched"
        );
    }

    #[test]
    fn normalize_variants_leave_unknown_spellings_untouched() {
        let config = json!({
            "provider": {
                "cpa": {
                    "npm": "@ai-sdk/openai-compatible",
                    "models": {
                        "gemini-3.7-flash": {
                            "variants": {
                                "turbo": { "thinkingConfig": { "thinkingLevel": "turbo" } }
                            }
                        }
                    }
                }
            }
        });
        let mut config: crate::coding::open_code::types::OpenCodeConfig =
            serde_json::from_value(config).expect("config should deserialize");

        normalize_openai_compatible_variants(&mut config);

        let serialized = serde_json::to_value(&config).expect("config should serialize");
        assert_eq!(
            serialized["provider"]["cpa"]["models"]["gemini-3.7-flash"]["variants"]["turbo"],
            json!({ "thinkingConfig": { "thinkingLevel": "turbo" } }),
            "an unknown effort must not be rewritten into an invented reasoningEffort"
        );
    }

    #[test]
    fn normalize_variants_without_provider_or_variants_is_noop() {
        let config = json!({
            "model": "cpa/gemini-flash",
            "provider": {
                "cpa": {
                    "npm": "@ai-sdk/openai-compatible",
                    "models": {
                        "gpt-5.5": {
                            "variants": {
                                "high": { "reasoningEffort": "high" }
                            }
                        }
                    }
                }
            }
        });
        let before = config.clone();
        let mut config: crate::coding::open_code::types::OpenCodeConfig =
            serde_json::from_value(config).expect("config should deserialize");

        normalize_openai_compatible_variants(&mut config);

        let serialized = serde_json::to_value(&config).expect("config should serialize");
        assert_eq!(
            serialized, before,
            "reasoningEffort-style variants must stay untouched"
        );
    }

    #[test]
    fn normalize_is_noop_without_providers() {
        let config = json!({ "model": "opencode/gpt-5.5" });
        let mut config: crate::coding::open_code::types::OpenCodeConfig =
            serde_json::from_value(config).expect("config should deserialize");
        assert!(config.provider.is_none());
        normalize_openai_compatible_variants(&mut config);
    }

    #[test]
    fn opencode_plugin_package_name_keeps_scoped_package_name() {
        assert_eq!(
            opencode_plugin_package_name("@movemama/opencode-legacy@latest"),
            "@movemama/opencode-legacy"
        );
        assert_eq!(
            opencode_plugin_package_name("superpowers@git+https://github.com/obra/superpowers.git"),
            "superpowers"
        );
    }

    #[test]
    fn opencode_plugin_equivalence_handles_scoped_and_legacy_plugins() {
        assert!(is_opencode_plugin_equivalent(
            "@movemama/opencode-legacy@latest",
            "@movemama/opencode-legacy@latest"
        ));
        assert!(!is_opencode_plugin_equivalent(
            "@movemama/opencode-legacy@latest",
            "@mohak34/opencode-notifier@latest"
        ));
        assert!(!is_opencode_plugin_equivalent(
            "@movemama/opencode-legacy@latest",
            "@movemama/opencode-legacy"
        ));
        assert!(is_opencode_plugin_equivalent(
            "oh-my-opencode",
            "oh-my-openagent@latest"
        ));
        assert!(is_opencode_plugin_equivalent(
            "oh-my-opencode-slim",
            "oh-my-opencode-slim@latest"
        ));
    }

    #[test]
    fn sanitize_opencode_plugin_list_dedupes_scoped_duplicates_and_canonicalizes_omo() {
        let plugin_names = vec![
            OpenCodePluginEntry::Name("@movemama/opencode-legacy@latest".to_string()),
            OpenCodePluginEntry::Name("@movemama/opencode-legacy@latest".to_string()),
            OpenCodePluginEntry::Name("@mohak34/opencode-notifier@latest".to_string()),
            OpenCodePluginEntry::Name("oh-my-opencode".to_string()),
            OpenCodePluginEntry::Name("oh-my-openagent@latest".to_string()),
        ];

        assert_eq!(
            sanitize_opencode_plugin_list(&plugin_names),
            vec![
                OpenCodePluginEntry::Name("@movemama/opencode-legacy@latest".to_string()),
                OpenCodePluginEntry::Name("@mohak34/opencode-notifier@latest".to_string()),
                OpenCodePluginEntry::Name("oh-my-openagent@latest".to_string()),
            ]
        );
    }

    #[test]
    fn sanitize_opencode_plugin_list_preserves_tuple_plugin_options() {
        let plugin_names = vec![
            OpenCodePluginEntry::Name("oh-my-opencode".to_string()),
            OpenCodePluginEntry::NameWithOptions((
                "custom-plugin".to_string(),
                json!({ "enabled": true }).as_object().cloned().unwrap(),
            )),
        ];

        assert_eq!(
            sanitize_opencode_plugin_list(&plugin_names),
            vec![
                OpenCodePluginEntry::Name("oh-my-openagent".to_string()),
                OpenCodePluginEntry::NameWithOptions((
                    "custom-plugin".to_string(),
                    json!({ "enabled": true }).as_object().cloned().unwrap(),
                )),
            ]
        );
    }

    #[test]
    fn sanitize_opencode_plugin_list_keeps_existing_options_when_canonical_name_changes() {
        let plugin_names = vec![
            OpenCodePluginEntry::NameWithOptions((
                "oh-my-opencode".to_string(),
                json!({ "enabled": true }).as_object().cloned().unwrap(),
            )),
            OpenCodePluginEntry::Name("oh-my-openagent@latest".to_string()),
        ];

        assert_eq!(
            sanitize_opencode_plugin_list(&plugin_names),
            vec![OpenCodePluginEntry::NameWithOptions((
                "oh-my-openagent@latest".to_string(),
                json!({ "enabled": true }).as_object().cloned().unwrap(),
            ))]
        );
    }

    #[test]
    fn sanitize_opencode_plugin_list_prefers_richer_entry_for_equivalent_plugins() {
        let plugin_names = vec![
            OpenCodePluginEntry::Name("custom-plugin".to_string()),
            OpenCodePluginEntry::NameWithOptions((
                "custom-plugin".to_string(),
                json!({ "mode": "strict" }).as_object().cloned().unwrap(),
            )),
        ];

        assert_eq!(
            sanitize_opencode_plugin_list(&plugin_names),
            vec![OpenCodePluginEntry::NameWithOptions((
                "custom-plugin".to_string(),
                json!({ "mode": "strict" }).as_object().cloned().unwrap(),
            ))]
        );
    }
}

async fn get_opencode_prompt_file_path(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<std::path::PathBuf, String> {
    let config_path_str = get_opencode_config_path(state).await?;
    let config_path = Path::new(&config_path_str);
    let base_dir = config_path
        .parent()
        .map(|path| path.to_path_buf())
        .ok_or_else(|| "Failed to determine OpenCode config directory".to_string())?;

    Ok(base_dir.join("AGENTS.md"))
}

async fn get_local_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Option<OpenCodePromptConfig>, String> {
    let prompt_path = get_opencode_prompt_file_path(state).await?;
    let Some(prompt_content) = read_prompt_content_file(&prompt_path, "OpenCode")? else {
        return Ok(None);
    };

    let now = chrono::Local::now().to_rfc3339();
    Ok(Some(OpenCodePromptConfig {
        id: crate::coding::local_bridge::LOCAL_CONFIG_ID.to_string(),
        name: "default".to_string(),
        content: prompt_content,
        is_applied: true,
        sort_index: None,
        created_at: Some(now.clone()),
        updated_at: Some(now),
    }))
}

async fn write_prompt_content_to_file(
    state: crate::host::State<'_, SqliteDbState>,
    prompt_content: Option<&str>,
) -> Result<(), String> {
    let prompt_path = get_opencode_prompt_file_path(state).await?;
    write_prompt_content_file(&prompt_path, prompt_content, "OpenCode")
}

fn emit_prompt_sync_requests<R: crate::host::Runtime>(_app: &crate::host::AppHandle<R>) {
    #[cfg(target_os = "windows")]
    let _ = _app.emit("wsl-sync-request-opencode", ());
}

fn opencode_prompt_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("name", OrderDirection::Asc)?,
    ]))
}

fn list_opencode_prompts_from_sqlite(
    sqlite_state: &SqliteDbState,
) -> Result<Vec<OpenCodePromptConfig>, String> {
    let order = opencode_prompt_order()?;
    sqlite_state.with_conn(|conn| {
        Ok(db_list(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Prompt),
            Some(&order),
        )?
        .into_iter()
        .map(adapter::from_db_value_prompt_config)
        .collect())
    })
}

fn get_opencode_prompt_from_sqlite(
    sqlite_state: &SqliteDbState,
    config_id: &str,
) -> Result<Option<OpenCodePromptConfig>, String> {
    sqlite_state.with_conn(|conn| {
        Ok(db_get(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Prompt),
            config_id,
        )?
        .map(adapter::from_db_value_prompt_config))
    })
}

fn put_opencode_prompt_to_sqlite(
    sqlite_state: &SqliteDbState,
    config_id: &str,
    content: &OpenCodePromptConfigContent,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Prompt),
            config_id,
            &adapter::to_db_value_prompt_config(content),
        )
    })
}

// ============================================================================
// OpenCode Commands
// ============================================================================

/// Get OpenCode config file path with priority: common config > system env > shell config > default
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_config_path(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<String, String> {
    get_opencode_config_path_from_db(&state)
}

/// Path resolution shared with non-command callers (gateway plugin
/// integration): common config > `OPENCODE_CONFIG` > shell profile > default.
pub(crate) fn get_opencode_config_path_from_db(db: &SqliteDbState) -> Result<String, String> {
    // 1. Check common config (highest priority)
    let common_config = db.with_conn(|conn| {
        Ok(db_get(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Common),
            "common",
        )?
        .map(adapter::from_db_value))
    })?;
    if let Some(custom_path) =
        common_config.and_then(|config: OpenCodeCommonConfig| config.config_path)
    {
        if !custom_path.is_empty() {
            return Ok(custom_path);
        }
    }

    // 2. Check system environment variable (second priority)
    if let Ok(env_path) = std::env::var("OPENCODE_CONFIG") {
        if !env_path.is_empty() {
            return Ok(env_path);
        }
    }

    // 3. Check shell configuration files (third priority)
    if let Some(shell_path) = super::shell_env::get_env_from_shell_config("OPENCODE_CONFIG") {
        if !shell_path.is_empty() {
            return Ok(shell_path);
        }
    }

    // 4. Return default path (honors OPENCODE_CONFIG_DIR)
    get_default_config_path()
}

/// Whether the active OpenCode config is currently stored in the V2 format.
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_v2_config_mode(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<bool, String> {
    let config_path = get_opencode_config_path(state).await?;
    Ok(v2_migration::is_active(Path::new(&config_path)))
}

/// Convert the active OpenCode config to V2, or restore its original V1 backup.
#[ai_toolbox_rpc_macros::command]
pub async fn set_opencode_v2_config_mode<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle<R>,
    enabled: bool,
) -> Result<bool, String> {
    let path_info = get_opencode_config_path_info(state.clone()).await?;
    // OpenCode 2.x only discovers `opencode.json`/`opencode.jsonc`. A legacy
    // default `config.json` is renamed first; explicit paths stay untouched
    // because the CLI loads them verbatim.
    let resolved_path = if enabled && path_info.source == "default" {
        v2_migration::rename_legacy_default_config(Path::new(&path_info.path))?
    } else {
        PathBuf::from(&path_info.path)
    };
    let config_path = resolved_path.as_path();
    let was_enabled = v2_migration::is_active(config_path);
    let is_enabled = v2_migration::set_mode(config_path, enabled)?;

    if was_enabled != is_enabled {
        let _ = app.emit("config-changed", "window");
        #[cfg(target_os = "windows")]
        let _ = app.emit("wsl-sync-request-opencode", ());
    }

    Ok(is_enabled)
}

/// Get OpenCode config path info including source
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_config_path_info(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ConfigPathInfo, String> {
    // 1. Check common config (highest priority)
    if let Some(common_config) = get_opencode_common_config(state.clone()).await? {
        if let Some(custom_path) = common_config.config_path {
            if !custom_path.is_empty() {
                return Ok(ConfigPathInfo {
                    path: custom_path,
                    source: "custom".to_string(),
                });
            }
        }
    }

    // 2. Check system environment variable (second priority)
    if let Ok(env_path) = std::env::var("OPENCODE_CONFIG") {
        if !env_path.is_empty() {
            return Ok(ConfigPathInfo {
                path: env_path,
                source: "env".to_string(),
            });
        }
    }

    // 3. Check shell configuration files (third priority)
    if let Some(shell_path) = super::shell_env::get_env_from_shell_config("OPENCODE_CONFIG") {
        if !shell_path.is_empty() {
            return Ok(ConfigPathInfo {
                path: shell_path,
                source: "shell".to_string(),
            });
        }
    }

    // 4. Return default path (honors OPENCODE_CONFIG_DIR)
    let default_path = get_default_config_path()?;
    Ok(ConfigPathInfo {
        path: default_path,
        source: "default".to_string(),
    })
}

/// Helper function to get default config path
/// Returns the actual config file path (checks .jsonc first, then .json,
/// then the legacy V1 `config.json`)
pub fn get_default_config_path() -> Result<String, String> {
    default_config_dir().map(|config_dir| {
        // V1 also accepted the legacy `config.json` name, in the same order.
        let candidates = ["opencode.jsonc", "opencode.json", "config.json"];
        for candidate in candidates {
            let path = config_dir.join(candidate);
            if path.exists() {
                return path.to_string_lossy().to_string();
            }
        }
        // Return default path for new file
        config_dir.join(candidates[0]).to_string_lossy().to_string()
    })
}

/// The directory holding the global OpenCode config, shared by the config
/// reader and the MCP/backup path resolvers.
///
/// `OPENCODE_CONFIG_DIR` relocates the whole directory (official
/// `Global.layer` override); otherwise OpenCode roots it at
/// `$XDG_CONFIG_HOME/opencode`, defaulting to `~/.config/opencode`.
pub(crate) fn default_config_dir() -> Result<PathBuf, String> {
    if let Ok(config_dir) = std::env::var("OPENCODE_CONFIG_DIR") {
        if !config_dir.trim().is_empty() {
            return Ok(PathBuf::from(config_dir));
        }
    }
    let config_home = match std::env::var("XDG_CONFIG_HOME") {
        Ok(config_home) if !config_home.trim().is_empty() => PathBuf::from(config_home),
        _ => {
            let home_dir = std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .map_err(|_| "Failed to get home directory".to_string())?;
            Path::new(&home_dir).join(".config")
        }
    };
    Ok(config_home.join("opencode"))
}

/// Read OpenCode configuration file with detailed result
#[ai_toolbox_rpc_macros::command]
pub async fn read_opencode_config(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ReadConfigResult, String> {
    let config_path_str = get_opencode_config_path(state).await?;
    let config_path = Path::new(&config_path_str);

    if !config_path.exists() {
        return Ok(ReadConfigResult::NotFound {
            path: config_path_str,
        });
    }

    let content = match fs::read_to_string(config_path) {
        Ok(c) => c,
        Err(e) => {
            return Ok(ReadConfigResult::Error {
                error: format!("Failed to read config file: {}", e),
            });
        }
    };

    let v2_active = v2_migration::is_active(config_path);
    let parsed_config = json5::from_str::<Value>(&content)
        .map_err(|error| error.to_string())
        .and_then(|mut value| {
            if v2_active {
                value = v2_migration::v2_to_v1_value(value)?;
            }
            // 语法合法但结构不匹配时，最常见的原因是 V2 配置缺少
            // `openvode_v1.<ext>` 标记（例如从只备份了配置文件的机器恢复，
            // 或手工替换了配置文件）。把判断依据写进错误里，避免用户被
            // 引导去「修复 JSON」，那会写出 V1/V2 混合的文件。
            let missing_v2_marker = !v2_active && v2_migration::looks_like_v2_config(&value);
            serde_json::from_value::<OpenCodeConfig>(value).map_err(|error| {
                if missing_v2_marker {
                    format!(
                        "{error}（该文件具有 OpenCode V2 结构，但旁边没有 V2 模式标记 \
                         `{}`；请把源机器配置目录里的该标记文件一起复制过来）",
                        v2_migration::v1_backup_path(config_path).display()
                    )
                } else {
                    error.to_string()
                }
            })
        });

    match parsed_config {
        Ok(mut config) => {
            // Initialize provider if missing
            if config.provider.is_none() {
                config.provider = Some(IndexMap::<String, OpenCodeProvider>::new());
            }
            config.plugin = config
                .plugin
                .as_ref()
                .map(|plugin_names| sanitize_opencode_plugin_list(plugin_names))
                .filter(|plugin_names| !plugin_names.is_empty());

            // Legacy V1 configs need editor defaults. Do not inject those defaults
            // into native V2 entries: an absent `package` may intentionally inherit
            // the provider catalog runtime, and adding an inferred npm package on
            // an unrelated save would change that runtime.
            if !v2_active {
                if let Some(ref mut providers) = config.provider {
                    for (key, provider) in providers.iter_mut() {
                        if provider.name.is_none() {
                            provider.name = Some(key.clone());
                        }
                        if provider.npm.is_none() {
                            // Smart npm inference based on provider key or name (case-insensitive)
                            let key_lower = key.to_lowercase();
                            let name_lower = provider
                                .name
                                .as_ref()
                                .map(|n| n.to_lowercase())
                                .unwrap_or_default();

                            let inferred_npm = if key_lower.contains("google")
                                || key_lower.contains("gemini")
                                || name_lower.contains("google")
                                || name_lower.contains("gemini")
                            {
                                "@ai-sdk/google"
                            } else if key_lower.contains("anthropic")
                                || key_lower.contains("claude")
                                || name_lower.contains("anthropic")
                                || name_lower.contains("claude")
                            {
                                "@ai-sdk/anthropic"
                            } else {
                                "@ai-sdk/openai-compatible"
                            };

                            provider.npm = Some(inferred_npm.to_string());
                        }
                    }
                }
            }

            Ok(ReadConfigResult::Success { config })
        }
        Err(e) => {
            // Truncate content preview safely on a UTF-8 char boundary (first 500 chars)
            let preview = if content.chars().count() > 500 {
                format!("{}...", content.chars().take(500).collect::<String>())
            } else {
                content
            };

            Ok(ReadConfigResult::ParseError {
                path: config_path_str,
                error: e.to_string(),
                content_preview: Some(preview),
            })
        }
    }
}

/// Read raw config + auth.json file contents for the file-based preview modal.
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_preview(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<OpenCodePreviewData, String> {
    let config_path_str = get_opencode_config_path(state).await?;
    let auth_path_str = super::free_models::get_opencode_auth_config_path()?;
    Ok(OpenCodePreviewData {
        config_path: config_path_str.clone(),
        config_content: fs::read_to_string(&config_path_str).ok(),
        auth_path: auth_path_str.clone(),
        auth_content: fs::read_to_string(&auth_path_str).ok(),
    })
}

/// 保存 `auth.json`（OpenCode 的官方渠道凭据文件）。
///
/// 「官方Auth认证渠道」标题栏的 `auth.json` 入口用它——本应用是配置管理器，
/// 密钥要能在应用内**查看并编辑**，而不是只丢一个「用资源管理器打开」的入口
/// （2026-10-07 用户要求，与 OmO Native 的同类入口一致）。
///
/// ⚠️ **条目级合并，不是整份覆盖**：`original` 是编辑器打开那一刻的内容，
/// `config` 是提交内容。以磁盘当前内容为基底合并：
/// - 提交里有、打开时也有的条目：用户没改过的保留磁盘现值（CLI 在弹窗打开
///   期间刷新的 OAuth token 不被旧快照覆盖），改过的写提交值；
/// - 打开时有、提交里没有的条目：用户在编辑器里删掉它——移除；
/// - 磁盘有、打开时没有的条目：打开后才出现（如 CLI 新登录），保留。
/// `original` 为空对象时退化为整份覆盖（新建文件或旧版调用方语义）。
///
/// ⚠️ **不做 config value 转义**（与 OmO 不同）：OpenCode 的 `auth.json` 值按
/// 字面量使用，`$` 不会被插值，写进去什么就是什么。
#[ai_toolbox_rpc_macros::command]
pub async fn save_opencode_auth_config(
    app: crate::host::AppHandle,
    config: Value,
    original: Value,
) -> Result<(), String> {
    if !config.is_object() {
        return Err("auth.json must be a JSON object".to_string());
    }
    let auth_path_str = super::free_models::get_opencode_auth_config_path()?;
    let auth_path = Path::new(&auth_path_str);
    if let Some(parent) = auth_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;
    }

    let original_object = original.as_object().filter(|object| !object.is_empty());
    let submitted_object = config
        .as_object()
        .ok_or("auth.json must be a JSON object".to_string())?;
    let current: Value = fs::read_to_string(auth_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let merged = if original_object.is_some() {
        let mut merged = current.clone();
        let merged_object = merged
            .as_object_mut()
            .ok_or("auth.json must be a JSON object".to_string())?;
        for key in merged_object.keys().cloned().collect::<Vec<_>>() {
            let disk_value = merged_object.get(&key).cloned();
            let opened_value = original_object.and_then(|object| object.get(&key));
            match submitted_object.get(&key) {
                Some(submitted) => {
                    // The user kept this entry as it opened; prefer the disk
                    // value so a token the CLI refreshed mid-edit survives.
                    let untouched = opened_value.is_some_and(|opened| opened == submitted);
                    if untouched {
                        if let Some(value) = disk_value {
                            merged_object.insert(key, value);
                        }
                    } else {
                        merged_object.insert(key, submitted.clone());
                    }
                }
                None => {
                    // Deleted in the editor; entries the CLI added after open
                    // were never shown, so they stay.
                    if opened_value.is_some() {
                        merged_object.remove(&key);
                    }
                }
            }
        }
        for (key, value) in submitted_object {
            merged_object
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        merged
    } else {
        config.clone()
    };

    let text =
        serde_json::to_string_pretty(&merged).map_err(|e| format!("Failed to serialize: {e}"))?;
    crate::coding::mcp::yaml_sync::atomic_write_bytes(auth_path, format!("{text}\n").as_bytes())
        .map_err(|e| format!("Failed to write auth.json: {e}"))?;

    let _ = app.emit("config-changed", "opencode");
    #[cfg(target_os = "windows")]
    let _ = app.emit("wsl-sync-request-opencode", ());
    Ok(())
}

/// Backup OpenCode configuration file by renaming it with .bak.{timestamp} suffix
#[ai_toolbox_rpc_macros::command]
pub async fn backup_opencode_config(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<String, String> {
    let config_path_str = get_opencode_config_path(state).await?;
    let config_path = Path::new(&config_path_str);

    if !config_path.exists() {
        return Err("Config file does not exist".to_string());
    }

    // Generate backup path with timestamp
    let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let backup_path_str = format!("{}.bak.{}", config_path_str, timestamp);
    let backup_path = Path::new(&backup_path_str);

    // Rename the file to backup
    fs::rename(config_path, backup_path)
        .map_err(|e| format!("Failed to backup config file: {}", e))?;

    Ok(backup_path_str.to_string())
}

/// Save OpenCode configuration file
#[ai_toolbox_rpc_macros::command]
pub async fn save_opencode_config<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle<R>,
    config: OpenCodeConfig,
) -> Result<(), String> {
    apply_config_internal(state, &app, config, false).await
}

/// Internal function to save config and emit events
pub async fn apply_config_internal<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: &crate::host::AppHandle<R>,
    config: OpenCodeConfig,
    from_tray: bool,
) -> Result<(), String> {
    write_opencode_config_file(state.clone(), &config).await?;

    // Notify based on source
    let payload = if from_tray { "tray" } else { "window" };
    let _ = app.emit("config-changed", payload);

    // Trigger WSL sync via event (Windows only)
    #[cfg(target_os = "windows")]
    let _ = app.emit("wsl-sync-request-opencode", ());

    // Async sync providers to favorite DB in background (non-blocking). Use the
    // same sanitized config that was written to disk so the snapshot cannot
    // reintroduce spellings the file has already normalized away.
    let favorite_provider_config = sanitize_opencode_config(&config);
    let db = state.db().clone();
    crate::host::async_runtime::spawn(async move {
        if let Err(e) = sync_providers_from_config(&db, &favorite_provider_config).await {
            eprintln!("Background sync_providers_from_config failed: {}", e);
        }
    });

    Ok(())
}

// ============================================================================
// OpenCode Prompt Config Commands
// ============================================================================

#[ai_toolbox_rpc_macros::command]
pub async fn list_opencode_prompt_configs(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<OpenCodePromptConfig>, String> {
    let prompts = list_opencode_prompts_from_sqlite(&state)?;
    if prompts.is_empty() {
        if let Some(local_config) = get_local_prompt_config(state).await? {
            return Ok(vec![local_config]);
        }
    }
    Ok(prompts)
}

#[ai_toolbox_rpc_macros::command]
pub async fn create_opencode_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: OpenCodePromptConfigInput,
) -> Result<OpenCodePromptConfig, String> {
    let now = chrono::Local::now().to_rfc3339();
    let next_sort_index = state.with_conn(|conn| {
        Ok(db_max_i64(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Prompt),
            &JsonFieldPath::new("sort_index")?,
        )?
        .map(|value| value as i32 + 1)
        .unwrap_or(0))
    })?;

    let content = OpenCodePromptConfigContent {
        name: input.name,
        content: input.content,
        is_applied: false,
        sort_index: Some(next_sort_index),
        created_at: now.clone(),
        updated_at: now,
    };

    let prompt_id = db_new_id();
    put_opencode_prompt_to_sqlite(&state, &prompt_id, &content)?;

    let _ = app.emit("config-changed", "window");

    Ok(OpenCodePromptConfig {
        id: prompt_id,
        name: content.name,
        content: content.content,
        is_applied: content.is_applied,
        sort_index: content.sort_index,
        created_at: Some(content.created_at),
        updated_at: Some(content.updated_at),
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn update_opencode_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: OpenCodePromptConfigInput,
) -> Result<OpenCodePromptConfig, String> {
    let config_id = input
        .id
        .ok_or_else(|| "ID is required for update".to_string())?;
    let existing_prompt = get_opencode_prompt_from_sqlite(&state, &config_id)?;

    let (created_at, is_applied, sort_index) = if let Some(prompt) = existing_prompt {
        (
            prompt
                .created_at
                .unwrap_or_else(|| chrono::Local::now().to_rfc3339()),
            prompt.is_applied,
            prompt.sort_index,
        )
    } else {
        return Err(format!("Prompt config '{}' not found", config_id));
    };

    let now = chrono::Local::now().to_rfc3339();
    let content = OpenCodePromptConfigContent {
        name: input.name,
        content: input.content.clone(),
        is_applied,
        sort_index,
        created_at,
        updated_at: now.clone(),
    };
    put_opencode_prompt_to_sqlite(&state, &config_id, &content)?;

    if is_applied {
        write_prompt_content_to_file(state.clone(), Some(input.content.as_str())).await?;
        emit_prompt_sync_requests(&app);
    }

    let _ = app.emit("config-changed", "window");

    Ok(OpenCodePromptConfig {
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
pub async fn delete_opencode_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    state.with_conn(|conn| {
        db_delete(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Prompt),
            &id,
        )
        .map(|_| ())
    })?;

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
    if config_id == crate::coding::local_bridge::LOCAL_CONFIG_ID {
        let local_prompt = get_local_prompt_config(state.clone())
            .await?
            .ok_or_else(|| "Local default prompt not found".to_string())?;
        write_prompt_content_to_file(state, Some(local_prompt.content.as_str())).await?;

        if emit_events {
            let payload = if from_tray { "tray" } else { "window" };
            let _ = app.emit("config-changed", payload);
            emit_prompt_sync_requests(app);
        }

        return Ok(());
    }

    let prompt_config = get_opencode_prompt_from_sqlite(&state, config_id)?
        .ok_or_else(|| format!("Prompt config '{}' not found", config_id))?;

    let now = chrono::Local::now().to_rfc3339();

    state.with_conn_mut(|conn| {
        db_update_applied_status(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Prompt),
            Some(config_id),
            &now,
        )
    })?;

    write_prompt_content_to_file(state.clone(), Some(prompt_config.content.as_str())).await?;

    if emit_events {
        let payload = if from_tray { "tray" } else { "window" };
        let _ = app.emit("config-changed", payload);
        emit_prompt_sync_requests(app);
    }

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn apply_opencode_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    config_id: String,
) -> Result<(), String> {
    apply_prompt_config_internal(state, &app, &config_id, false).await
}

/// Disable the applied OpenCode prompt: clear every applied flag and empty
/// the prompt file, while keeping the DB record so it can be re-applied later.
#[ai_toolbox_rpc_macros::command]
pub async fn disable_opencode_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    config_id: String,
) -> Result<(), String> {
    get_opencode_prompt_from_sqlite(&state, &config_id)?
        .ok_or_else(|| format!("Prompt config '{}' not found", config_id))?;

    let now = chrono::Local::now().to_rfc3339();
    state.with_conn_mut(|conn| {
        db_update_applied_status(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Prompt),
            None,
            &now,
        )
    })?;
    write_prompt_content_to_file(state.clone(), Some("")).await?;

    let _ = app.emit("config-changed", "window");
    emit_prompt_sync_requests(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn reorder_opencode_prompt_configs(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    ids: Vec<String>,
) -> Result<(), String> {
    for (index, id) in ids.iter().enumerate() {
        state.with_conn(|conn| {
            db_patch_fields(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Prompt),
                id,
                &[(
                    "sort_index",
                    serde_json::Value::Number((index as i64).into()),
                )],
            )
            .map(|_| ())
        })?;
    }
    let _ = app.emit("config-changed", "window");

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn save_opencode_local_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: OpenCodePromptConfigInput,
) -> Result<OpenCodePromptConfig, String> {
    let prompt_content = if input.content.trim().is_empty() {
        get_local_prompt_config(state.clone())
            .await?
            .map(|config| config.content)
            .unwrap_or_default()
    } else {
        input.content
    };

    let created = create_opencode_prompt_config(
        state.clone(),
        app.clone(),
        OpenCodePromptConfigInput {
            id: None,
            name: input.name,
            content: prompt_content,
        },
    )
    .await?;

    apply_prompt_config_internal(state.clone(), &app, &created.id, false).await?;

    Ok(get_opencode_prompt_from_sqlite(&state, &created.id)?.unwrap_or(created))
}

// ============================================================================
// OpenCode Common Config Commands
// ============================================================================

/// Get OpenCode common config
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_common_config(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Option<OpenCodeCommonConfig>, String> {
    state.with_conn(|conn| {
        Ok(db_get(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Common),
            "common",
        )?
        .map(adapter::from_db_value))
    })
}

/// Save OpenCode common config
#[ai_toolbox_rpc_macros::command]
pub async fn save_opencode_common_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    config: OpenCodeCommonConfig,
) -> Result<(), String> {
    let existing_config = get_opencode_common_config(state.clone()).await?;
    let existing_path = existing_config
        .and_then(|existing| existing.config_path)
        .filter(|path| !path.trim().is_empty());
    let next_path = config
        .config_path
        .as_ref()
        .filter(|path| !path.trim().is_empty());
    if existing_path.as_deref() != next_path.map(String::as_str) {
        let active_config_path = get_opencode_config_path(state.clone()).await?;
        if v2_migration::is_active(Path::new(&active_config_path)) {
            return Err(
                "Disable V2 config migration before changing the OpenCode config path".to_string(),
            );
        }
    }

    let db = state.db();
    let previous_skills_path = runtime_location::get_tool_skills_path_async(&db, "opencode").await;

    let json_data = adapter::to_db_value(&config);

    db.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::Common),
            "common",
            &json_data,
        )
    })?;
    runtime_location::refresh_runtime_location_cache_for_module_async(&db, "opencode").await?;

    resync_all_skills_if_tool_path_changed(app, state.inner(), "opencode", previous_skills_path)
        .await;

    Ok(())
}

// ============================================================================
// OpenCode Runtime Restart Mode Commands
// ============================================================================

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeRuntimeRestartModeInput {
    pub mode: String,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeRuntimeRestartModeUpdateResult {
    pub mode: String,
}

/// Persist what to do after applying an OpenCode provider while a local
/// runtime (background service or desktop app) still holds the previous config:
/// `prompt` shows the restart notification, `auto` restarts without asking,
/// `off` does neither.
#[ai_toolbox_rpc_macros::command]
pub async fn set_opencode_runtime_restart_mode(
    state: crate::host::State<'_, SqliteDbState>,
    input: OpenCodeRuntimeRestartModeInput,
) -> Result<OpenCodeRuntimeRestartModeUpdateResult, String> {
    // Reject unknown values instead of silently persisting something the
    // frontend cannot interpret; the reader would fall back to `prompt` and the
    // user's choice would appear to be forgotten.
    if !matches!(input.mode.as_str(), "prompt" | "auto" | "off") {
        return Err(format!("未知的重启模式: {}", input.mode));
    }

    let db = state.db();
    let mut settings = crate::settings::store::load_settings_from_sqlite_state(&db)?;
    if settings.opencode_runtime_restart_mode == input.mode {
        return Ok(OpenCodeRuntimeRestartModeUpdateResult {
            mode: input.mode,
        });
    }
    settings.opencode_runtime_restart_mode = input.mode.clone();
    crate::settings::store::save_settings_to_sqlite_state(&db, &settings)?;

    Ok(OpenCodeRuntimeRestartModeUpdateResult { mode: input.mode })
}

// ============================================================================
// Free Models Commands
// ============================================================================

/// Get OpenCode free models from opencode channel
/// Returns free models where cost.input and cost.output are both 0
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_free_models(
    state: crate::host::State<'_, SqliteDbState>,
    force_refresh: Option<bool>,
) -> Result<GetFreeModelsResponse, String> {
    let (free_models, from_cache, updated_at) =
        super::free_models::get_free_models(&state, force_refresh.unwrap_or(false)).await?;
    let total = free_models.len();

    Ok(GetFreeModelsResponse {
        free_models,
        total,
        from_cache,
        updated_at,
    })
}

/// Get provider models data by provider_id
/// Returns the complete model information for a specific provider
#[ai_toolbox_rpc_macros::command]
pub async fn get_provider_models(
    state: crate::host::State<'_, SqliteDbState>,
    provider_id: String,
) -> Result<Option<ProviderModelsData>, String> {
    super::free_models::get_provider_models_internal(&state, &provider_id).await
}

// ============================================================================
// Unified Models Commands
// ============================================================================

/// Get unified model list combining custom providers and official providers from auth.json
/// Returns all available models sorted by display name
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_unified_models(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<UnifiedModelOption>, String> {
    // Read auth.json to get official provider ids
    let auth_channels = super::free_models::read_auth_channels();

    // Read config to get custom providers
    let result = read_opencode_config(state.clone()).await?;
    let custom_providers = match result {
        ReadConfigResult::Success { config } => config.provider,
        _ => None,
    };

    // Get unified model list
    let models =
        super::free_models::get_unified_models(&state, custom_providers.as_ref(), &auth_channels)
            .await;

    Ok(models)
}

// ============================================================================
// Official Auth Providers Commands
// ============================================================================

/// Get official auth providers data from auth.json
/// Returns providers split into standalone (not in custom config) and merged (models only)
#[ai_toolbox_rpc_macros::command]
pub async fn get_opencode_auth_providers(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<GetAuthProvidersResponse, String> {
    // Read config to get custom providers
    let result = read_opencode_config(state.clone()).await?;
    let custom_providers = match result {
        ReadConfigResult::Success { config } => config.provider,
        _ => None,
    };

    // Get auth providers data
    let response =
        super::free_models::get_auth_providers_data(&state, custom_providers.as_ref()).await;

    Ok(response)
}

// ============================================================================
// Favorite Plugin Commands
// ============================================================================

/// Default favorite plugins to initialize on first use
const DEFAULT_FAVORITE_PLUGINS: &[&str] = &[
    "oh-my-openagent@latest",
    "oh-my-opencode-slim",
    "@cortexkit/opencode-magic-context",
    "opencode-antigravity-auth",
    "opencode-openai-codex-auth",
    "opencode-omit-max-tokens",
    "opencode-axonhub-tracing",
];

/// Initialize default favorite plugins if database is empty
async fn init_default_favorite_plugins(db: &crate::db::SqliteDbState) -> Result<(), String> {
    let now = chrono::Local::now().to_rfc3339();

    for plugin_name in DEFAULT_FAVORITE_PLUGINS {
        let normalized_plugin_name = normalize_favorite_plugin_name(plugin_name);
        let existing = db.with_conn(|conn| {
            db_get(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoritePlugin),
                &normalized_plugin_name,
            )
        })?;
        if existing.is_some() {
            continue;
        }
        let payload = serde_json::json!({
            "plugin_name": normalized_plugin_name,
            "created_at": now,
        });
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoritePlugin),
                payload
                    .get("plugin_name")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                &payload,
            )
        })?;
    }

    Ok(())
}

fn favorite_plugin_order() -> OrderSpec {
    OrderSpec::single(
        OrderField::json_text("created_at", OrderDirection::Asc)
            .expect("valid favorite plugin order field"),
    )
}

fn favorite_provider_order() -> OrderSpec {
    OrderSpec::single(
        OrderField::json_text("created_at", OrderDirection::Asc)
            .expect("valid favorite provider order field"),
    )
}

fn list_favorite_plugin_records(db: &crate::db::SqliteDbState) -> Result<Vec<Value>, String> {
    let order = favorite_plugin_order();
    db.with_conn(|conn| {
        db_list(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoritePlugin),
            Some(&order),
        )
    })
}

fn list_favorite_provider_records(db: &crate::db::SqliteDbState) -> Result<Vec<Value>, String> {
    let order = favorite_provider_order();
    db.with_conn(|conn| {
        db_list(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoriteProvider),
            Some(&order),
        )
    })
}

fn favorite_plugin_payload(plugin_name: &str, created_at: &str) -> Value {
    serde_json::json!({
        "plugin_name": plugin_name,
        "created_at": created_at,
    })
}

fn favorite_provider_payload(
    provider_id: &str,
    provider_config: &OpenCodeProvider,
    diagnostics: Option<OpenCodeDiagnosticsConfig>,
    created_at: &str,
    updated_at: &str,
) -> Result<Value, String> {
    let npm = provider_config.npm.clone().unwrap_or_default();
    let base_url = provider_config
        .options
        .as_ref()
        .and_then(|options| options.base_url.clone())
        .unwrap_or_default();
    let provider_config_json = serde_json::to_value(provider_config)
        .map_err(|error| format!("Failed to serialize provider config: {}", error))?;

    Ok(serde_json::json!({
        "provider_id": provider_id,
        "npm": npm,
        "base_url": base_url,
        "provider_config": provider_config_json,
        "diagnostics": diagnostics,
        "created_at": created_at,
        "updated_at": updated_at,
    }))
}

fn find_favorite_plugin_record(
    db: &crate::db::SqliteDbState,
    aliases: &[String],
) -> Result<Option<Value>, String> {
    let records = list_favorite_plugin_records(db)?;
    Ok(dedupe_favorite_plugin_records(records)
        .into_iter()
        .find(|record| {
            let plugin_name = favorite_plugin_record_name(record);
            aliases
                .iter()
                .any(|alias| is_opencode_plugin_equivalent(alias, &plugin_name))
        }))
}

fn find_favorite_provider_record(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<Option<Value>, String> {
    Ok(list_favorite_provider_records(db)?
        .into_iter()
        .find(|record| record.get("provider_id").and_then(Value::as_str) == Some(provider_id)))
}

/// List all favorite plugins
/// Auto-initializes default plugins if database is empty
#[ai_toolbox_rpc_macros::command]
pub async fn list_opencode_favorite_plugins(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<OpenCodeFavoritePlugin>, String> {
    let db = state.db();

    let is_empty = db.with_conn(|conn| {
        db_count(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoritePlugin),
        )
    })? == 0;

    // Initialize default plugins if empty
    if is_empty {
        init_default_favorite_plugins(db).await?;
    }

    let plugins = dedupe_favorite_plugin_records(list_favorite_plugin_records(db)?)
        .into_iter()
        .map(adapter::from_db_value_favorite_plugin)
        .collect();
    Ok(plugins)
}

/// Add a favorite plugin
/// Returns the created plugin, or existing one if already exists
#[ai_toolbox_rpc_macros::command]
pub async fn add_opencode_favorite_plugin(
    state: crate::host::State<'_, SqliteDbState>,
    plugin_name: String,
) -> Result<OpenCodeFavoritePlugin, String> {
    let db = state.db();
    let now = chrono::Local::now().to_rfc3339();
    let normalized_plugin_name = normalize_favorite_plugin_name(&plugin_name);
    let plugin_aliases = favorite_plugin_aliases(&plugin_name);

    if let Some(record) = find_favorite_plugin_record(db, &plugin_aliases)? {
        return Ok(adapter::from_db_value_favorite_plugin(record));
    }

    let payload = favorite_plugin_payload(&normalized_plugin_name, &now);
    db.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoritePlugin),
            &normalized_plugin_name,
            &payload,
        )
    })?;

    let record = db
        .with_conn(|conn| {
            db_get(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoritePlugin),
                &normalized_plugin_name,
            )
        })?
        .ok_or_else(|| "Failed to find favorite plugin after insert".to_string())?;
    Ok(adapter::from_db_value_favorite_plugin(record))
}

/// Delete a favorite plugin by plugin name
#[ai_toolbox_rpc_macros::command]
pub async fn delete_opencode_favorite_plugin(
    state: crate::host::State<'_, SqliteDbState>,
    plugin_name: String,
) -> Result<(), String> {
    let db = state.db();
    let plugin_aliases = favorite_plugin_aliases(&plugin_name);
    let records = list_favorite_plugin_records(db)?;
    for record in records {
        let record_plugin_name = favorite_plugin_record_name(&record);
        let should_delete = plugin_aliases
            .iter()
            .any(|alias| is_opencode_plugin_equivalent(alias, &record_plugin_name));
        if !should_delete {
            continue;
        }
        let Some(id) = record.get("id").and_then(Value::as_str) else {
            continue;
        };
        db.with_conn(|conn| {
            db_delete(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoritePlugin),
                id,
            )
            .map(|_| ())
        })?;
    }

    Ok(())
}

// ============================================================================
// Favorite Provider Commands
// ============================================================================

/// Sync providers from config file to database with diff comparison.
/// - Identical records are skipped
/// - Changed records are updated
/// - New providers are inserted
async fn sync_providers_from_config(
    db: &crate::db::SqliteDbState,
    config: &OpenCodeConfig,
) -> Result<(), String> {
    let providers = match config.provider {
        Some(ref p) => p,
        None => return Ok(()),
    };

    // Fetch all existing favorite providers in one query
    let existing_records = list_favorite_provider_records(db)?;

    // Build a lookup map: provider_id -> (npm, base_url, provider_config_json)
    let mut existing_map: std::collections::HashMap<String, (String, String, Value)> =
        std::collections::HashMap::new();
    for record in &existing_records {
        if let Some(provider_id) = record.get("provider_id").and_then(|v| v.as_str()) {
            let npm = record
                .get("npm")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let base_url = record
                .get("base_url")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let provider_config_val = record
                .get("provider_config")
                .cloned()
                .unwrap_or(Value::Null);
            existing_map.insert(
                provider_id.to_string(),
                (npm, base_url, provider_config_val),
            );
        }
    }

    let now = chrono::Local::now().to_rfc3339();

    for (provider_id, provider_config) in providers.iter() {
        let npm = provider_config.npm.clone().unwrap_or_default();
        let base_url = provider_config
            .options
            .as_ref()
            .and_then(|o| o.base_url.clone())
            .unwrap_or_default();
        let provider_config_json = serde_json::to_value(provider_config)
            .map_err(|e| format!("Failed to serialize provider config: {}", e))?;

        if let Some((existing_npm, existing_base_url, existing_config)) =
            existing_map.get(provider_id)
        {
            // Record exists - check if anything changed
            if *existing_npm == npm
                && *existing_base_url == base_url
                && *existing_config == provider_config_json
            {
                // Identical, skip
                continue;
            }
        }

        let existing_record = find_favorite_provider_record(db, provider_id)?;
        let created_at = existing_record
            .as_ref()
            .and_then(|record| record.get("created_at"))
            .and_then(Value::as_str)
            .unwrap_or(&now)
            .to_string();
        let record_id = existing_record
            .as_ref()
            .and_then(|record| record.get("id"))
            .and_then(Value::as_str)
            .unwrap_or(provider_id)
            .to_string();
        let payload = serde_json::json!({
            "provider_id": provider_id,
            "npm": npm,
            "base_url": base_url,
            "provider_config": provider_config_json,
            "created_at": created_at,
            "updated_at": now,
        });
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoriteProvider),
                &record_id,
                &payload,
            )
        })?;
    }

    Ok(())
}

/// List all favorite providers
/// Pure SELECT query - sync is handled by apply_config_internal on config save
#[ai_toolbox_rpc_macros::command]
pub async fn list_opencode_favorite_providers(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<OpenCodeFavoriteProvider>, String> {
    let db = state.db();

    let providers = list_favorite_provider_records(db)?
        .into_iter()
        .filter_map(adapter::from_db_value_favorite_provider)
        .collect();
    Ok(providers)
}

/// Upsert (create or update) a favorite provider
/// Called automatically when user adds/modifies a provider
#[ai_toolbox_rpc_macros::command]
pub async fn upsert_opencode_favorite_provider(
    state: crate::host::State<'_, SqliteDbState>,
    provider_id: String,
    provider_config: OpenCodeProvider,
    diagnostics: Option<OpenCodeDiagnosticsConfig>,
) -> Result<OpenCodeFavoriteProvider, String> {
    let db = state.db();
    let now = chrono::Local::now().to_rfc3339();

    // Read existing record to preserve created_at and diagnostics if not provided
    let existing_record = find_favorite_provider_record(db, &provider_id)?
        .and_then(adapter::from_db_value_favorite_provider);
    let created_at = existing_record
        .as_ref()
        .map(|record| record.created_at.clone())
        .unwrap_or_else(|| now.clone());
    let diagnostics_to_save = diagnostics.or_else(|| {
        existing_record
            .as_ref()
            .and_then(|record| record.diagnostics.clone())
    });
    let record_id = existing_record
        .as_ref()
        .map(|record| record.id.clone())
        .unwrap_or_else(|| provider_id.clone());
    let payload = favorite_provider_payload(
        &provider_id,
        &provider_config,
        diagnostics_to_save,
        &created_at,
        &now,
    )?;

    db.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoriteProvider),
            &record_id,
            &payload,
        )
    })?;

    // Fetch and return the record
    let record = db
        .with_conn(|conn| {
            db_get(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoriteProvider),
                &record_id,
            )
        })?
        .ok_or_else(|| "Failed to find favorite provider after upsert".to_string())?;
    adapter::from_db_value_favorite_provider(record)
        .ok_or_else(|| "Failed to parse favorite provider".to_string())
}

/// Delete a favorite provider from database
#[ai_toolbox_rpc_macros::command]
pub async fn delete_opencode_favorite_provider(
    state: crate::host::State<'_, SqliteDbState>,
    provider_id: String,
) -> Result<(), String> {
    let db = state.db();

    let records = list_favorite_provider_records(db)?;
    for record in records {
        if record.get("provider_id").and_then(Value::as_str) != Some(&provider_id) {
            continue;
        }
        let Some(id) = record.get("id").and_then(Value::as_str) else {
            continue;
        };
        db.with_conn(|conn| {
            db_delete(
                conn,
                DbTable::CliConfig(Cli::OpenCode, CliConfigKind::FavoriteProvider),
                id,
            )
            .map(|_| ())
        })?;
    }

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_opencode_all_api_hub_providers(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<OpenCodeAllApiHubProvidersResult, String> {
    let _ = state;
    let discovery = all_api_hub::list_provider_candidates()?;

    let providers = discovery
        .providers
        .iter()
        .map(|candidate| OpenCodeAllApiHubProvider {
            provider_id: candidate.provider_id.clone(),
            name: candidate.name.clone(),
            npm: candidate.npm.clone(),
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
            provider_config: all_api_hub::candidate_to_opencode_provider(candidate),
        })
        .collect();

    Ok(OpenCodeAllApiHubProvidersResult {
        found: discovery.found,
        profiles: discovery.profiles,
        providers,
        message: discovery.message,
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn resolve_opencode_all_api_hub_providers(
    state: crate::host::State<'_, SqliteDbState>,
    request: ResolveOpenCodeAllApiHubProvidersRequest,
) -> Result<Vec<OpenCodeAllApiHubProvider>, String> {
    let providers =
        all_api_hub::resolve_provider_candidates_with_keys(&state, &request.provider_ids).await?;

    Ok(providers
        .iter()
        .map(|candidate| OpenCodeAllApiHubProvider {
            provider_id: candidate.provider_id.clone(),
            name: candidate.name.clone(),
            npm: candidate.npm.clone(),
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
            provider_config: all_api_hub::candidate_to_opencode_provider(candidate),
        })
        .collect())
}
