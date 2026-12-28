//! Per-tool builders for portable provider imports.

use serde_json::{json, Map, Value};

use super::parser::DeepLinkImportRequest;
use super::portable::{
    model_catalog, static_headers, uses_bearer_auth, SharedModel, CLAUDE_TIER_ROLES,
};
use crate::coding::preset_models::{
    find_preset_model_for_id_with_npms, PresetModelSpec,
};

fn preferred_npms_for_api_format(api_format: Option<&str>) -> &'static [&'static str] {
    match api_format.unwrap_or("openai_chat") {
        "anthropic_messages" => &["@ai-sdk/anthropic"],
        "openai_responses" => &["@ai-sdk/openai"],
        "gemini_native" => &["@ai-sdk/google"],
        _ => &["@ai-sdk/openai-compatible"],
    }
}

fn preset_for_model(model_id: &str, api_format: Option<&str>) -> Option<PresetModelSpec> {
    find_preset_model_for_id_with_npms(model_id, preferred_npms_for_api_format(api_format))
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.trim().is_empty())
}

fn resolved_name(model: &SharedModel, preset: Option<&PresetModelSpec>) -> Option<String> {
    non_empty(model.name.as_deref())
        .map(str::to_string)
        .or_else(|| {
            preset
                .and_then(|preset| non_empty(Some(preset.name.as_str())))
                .map(str::to_string)
        })
}

fn resolved_context_window(model: &SharedModel, preset: Option<&PresetModelSpec>) -> Option<u32> {
    model.context_window.or_else(|| {
        preset.and_then(|preset| {
            preset
                .context_limit
                .and_then(|limit| u32::try_from(limit).ok())
        })
    })
}

fn resolved_max_tokens(model: &SharedModel, preset: Option<&PresetModelSpec>) -> Option<u32> {
    model.max_tokens.or_else(|| {
        preset.and_then(|preset| {
            preset
                .output_limit
                .and_then(|limit| u32::try_from(limit).ok())
        })
    })
}

fn resolved_reasoning(model: &SharedModel, preset: Option<&PresetModelSpec>) -> Option<bool> {
    model.reasoning.or_else(|| preset.and_then(|preset| preset.reasoning))
}

fn resolved_input_modalities(
    model: &SharedModel,
    preset: Option<&PresetModelSpec>,
) -> Option<Vec<String>> {
    model
        .input
        .as_ref()
        .filter(|items| !items.is_empty())
        .cloned()
        .or_else(|| {
            preset
                .and_then(|preset| preset.input_modalities.clone())
                .filter(|items| !items.is_empty())
        })
}

/// Claude Code role → (model env field, display-name env field). Subagent has
/// no display-name variable: Claude Code never reads one for that slot.
const CLAUDE_ROLE_MODEL_ENV_FIELDS: [(&str, &str, Option<&str>); 6] = [
    (
        "haiku",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        Some("ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"),
    ),
    (
        "sonnet",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        Some("ANTHROPIC_DEFAULT_SONNET_MODEL_NAME"),
    ),
    (
        "opus",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        Some("ANTHROPIC_DEFAULT_OPUS_MODEL_NAME"),
    ),
    (
        "fable",
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        Some("ANTHROPIC_DEFAULT_FABLE_MODEL_NAME"),
    ),
    ("subagent", "CLAUDE_CODE_SUBAGENT_MODEL", None),
    (
        "custom",
        "ANTHROPIC_CUSTOM_MODEL_OPTION",
        Some("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"),
    ),
];

/// `{"env": {ANTHROPIC_AUTH_TOKEN?, ANTHROPIC_BASE_URL?, ANTHROPIC_MODEL?}}`.
/// If `config` is provided, it overrides the built `settings_config` verbatim.
/// `extra` (decoded) becomes `extra_settings_config`, defaulting to `"{}"`.
pub(super) fn build_claude_settings(
    request: &DeepLinkImportRequest,
) -> Result<(String, Option<String>), String> {
    let settings_config = match request.config.as_deref() {
        Some(cfg) if !cfg.trim().is_empty() => cfg.to_string(),
        _ => {
            let mut env = Map::new();
            if let Some(api_key) = &request.api_key {
                env.insert(
                    if request
                        .connection
                        .api_key_field
                        .as_deref()
                        .is_some_and(|field| {
                            matches!(
                                field.to_ascii_lowercase().as_str(),
                                "x-api-key" | "api_key" | "anthropic_api_key"
                            )
                        })
                    {
                        "ANTHROPIC_API_KEY"
                    } else {
                        "ANTHROPIC_AUTH_TOKEN"
                    }
                    .to_string(),
                    Value::String(api_key.clone()),
                );
            }
            if let Some(base_url) = &request.base_url {
                env.insert(
                    "ANTHROPIC_BASE_URL".to_string(),
                    Value::String(base_url.clone()),
                );
            }
            if let Some(model) = &request.model {
                env.insert("ANTHROPIC_MODEL".to_string(), Value::String(model.clone()));
            }
            if request.extra.is_none() {
                let fallback = if request.connection.model_roles.is_empty() {
                    request.model.as_ref()
                } else {
                    None
                };
                for (role, model_field, name_field) in CLAUDE_ROLE_MODEL_ENV_FIELDS {
                    // Claude Desktop has no subagent/custom bindings; only
                    // Claude Code reads those env variables.
                    if request.app != "claude" && !CLAUDE_TIER_ROLES.contains(&role) {
                        continue;
                    }
                    // Only tier roles inherit the provider-wide default model.
                    let fallback_model = if CLAUDE_TIER_ROLES.contains(&role) {
                        fallback
                    } else {
                        None
                    };
                    let Some(model) = request.connection.model_roles.get(role).or(fallback_model)
                    else {
                        continue;
                    };
                    env.insert(model_field.to_string(), json!(model));
                    if let Some(name_field) = name_field {
                        let name = request
                            .connection
                            .models
                            .iter()
                            .find(|entry| &entry.id == model)
                            .and_then(|entry| entry.name.as_deref())
                            .map(str::trim)
                            .filter(|name| !name.is_empty());
                        if let Some(name) = name {
                            env.insert(name_field.to_string(), json!(name));
                        }
                    }
                }
            }
            serde_json::to_string(&json!({ "env": Value::Object(env) }))
                .map_err(|e| format!("deep-link: failed to serialize claude settings: {e}"))?
        }
    };

    let extra_settings_config = match request.extra.as_deref() {
        Some(extra) if !extra.trim().is_empty() => Some(extra.to_string()),
        _ => Some("{}".to_string()),
    };

    Ok((settings_config, extra_settings_config))
}

const CODEX_REASONING_EFFORTS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent",
];
const CODEX_INPUT_MODALITIES: &[&str] = &["text", "image", "audio"];

/// Codex deep-link `config` payload after decoding JSON wrapper shape.
struct CodexConfigPayload {
    /// TOML text to store in `settings_config.config`; `None` means build the
    /// standard template from the URL fields and catalog default.
    toml: Option<String>,
    /// Raw `modelCatalog` from a JSON config wrapper, validated separately.
    raw_model_catalog: Option<Value>,
    /// `auth.OPENAI_API_KEY` fallback for self-contained settings wrappers.
    auth_api_key: Option<String>,
}

fn codex_single_line_str<'a>(value: &'a Value, what: &str) -> Result<&'a str, String> {
    let Some(text) = value.as_str() else {
        return Err(format!("Codex modelCatalog {what} must be a string"));
    };
    if text.chars().any(char::is_control) {
        return Err(format!(
            "Codex modelCatalog {what} must not contain control characters"
        ));
    }
    Ok(text)
}

/// Parse the decoded Codex `config` string. Raw TOML stays verbatim (legacy
/// links); a JSON object may be a settings wrapper (`config` string +
/// `modelCatalog`), a catalog-only payload, or a JSON rendering of `config.toml`.
fn parse_codex_config_payload(raw: Option<&str>) -> Result<CodexConfigPayload, String> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(CodexConfigPayload {
            toml: None,
            raw_model_catalog: None,
            auth_api_key: None,
        });
    };
    if !raw.starts_with('{') {
        return Ok(CodexConfigPayload {
            toml: Some(raw.to_string()),
            raw_model_catalog: None,
            auth_api_key: None,
        });
    }
    let parsed: Value = serde_json::from_str(raw)
        .map_err(|_| "Legacy Codex config must be valid JSON or TOML".to_string())?;
    let Some(object) = parsed.as_object() else {
        return Err("Legacy Codex config must be a JSON object or TOML".to_string());
    };
    let raw_model_catalog = object.get("modelCatalog").cloned();
    let auth_api_key = object
        .get("auth")
        .and_then(|auth| auth.get("OPENAI_API_KEY"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let Some(text) = object.get("config").and_then(Value::as_str) {
        return Ok(CodexConfigPayload {
            toml: Some(text.to_string()),
            raw_model_catalog,
            auth_api_key,
        });
    }
    if object.is_empty()
        || object.contains_key("auth")
        || object.contains_key("config")
        || object.contains_key("modelCatalog")
    {
        return Ok(CodexConfigPayload {
            toml: None,
            raw_model_catalog,
            auth_api_key,
        });
    }
    let value: toml::Value = serde_json::from_value(Value::Object(object.clone()))
        .map_err(|error| format!("Invalid Codex config: {error}"))?;
    let toml_text =
        toml::to_string(&value).map_err(|error| format!("Invalid Codex config: {error}"))?;
    Ok(CodexConfigPayload {
        toml: Some(toml_text),
        raw_model_catalog: None,
        auth_api_key,
    })
}

/// Validate and normalize `config.modelCatalog` into this app's Codex provider
/// `settings_config.modelCatalog` shape, returning the default (first) model
/// id plus the normalized catalog. Only display/capability declarations are
/// imported; `baseInstructions` and other unsupported fields are dropped.
fn codex_model_catalog(
    raw: Option<&Value>,
    explicit_default: Option<&str>,
) -> Result<Option<(String, Value)>, String> {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let Some(catalog) = raw.as_object() else {
        return Err("Codex config/modelCatalog must be an object".to_string());
    };
    let Some(models) = catalog.get("models").and_then(Value::as_array) else {
        return Err("Codex modelCatalog.models must be an array".to_string());
    };
    let explicit_default = match explicit_default.map(str::trim).filter(|value| !value.is_empty()) {
        Some(model) if model.chars().any(char::is_control) => {
            return Err("Codex model must not contain control characters".to_string());
        }
        other => other,
    };

    let mut seen_models = std::collections::HashSet::new();
    let mut entries: Vec<Value> = Vec::new();
    for item in models {
        let Some(object) = item.as_object() else {
            return Err("Codex modelCatalog.models entries must be objects".to_string());
        };
        let Some(model_value) = object.get("model") else {
            return Err("Codex modelCatalog entry is missing 'model'".to_string());
        };
        let model = codex_single_line_str(model_value, "model")?.trim();
        if model.is_empty() {
            return Err("Codex modelCatalog 'model' must not be empty".to_string());
        }
        if model.starts_with("ccs-") {
            return Err(format!(
                "Codex modelCatalog model '{model}' uses reserved 'ccs-' prefix"
            ));
        }
        if !seen_models.insert(model.to_string()) {
            continue;
        }

        let mut row = Map::new();
        row.insert("model".to_string(), Value::String(model.to_string()));

        if let Some(value) = object
            .get("displayName")
            .or_else(|| object.get("display_name"))
            .filter(|value| !value.is_null())
        {
            let name = codex_single_line_str(value, "displayName")?.trim();
            if !name.is_empty() {
                row.insert("displayName".to_string(), Value::String(name.to_string()));
            }
        }

        if let Some(value) = object
            .get("contextWindow")
            .or_else(|| object.get("context_window"))
            .filter(|value| !value.is_null())
        {
            let Some(window) = value.as_u64().filter(|window| *window > 0) else {
                return Err(format!(
                    "Codex modelCatalog model '{model}': contextWindow must be a positive integer"
                ));
            };
            row.insert("contextWindow".to_string(), json!(window));
        }

        if let Some(value) = object
            .get("supportsParallelToolCalls")
            .or_else(|| object.get("supports_parallel_tool_calls"))
            .filter(|value| !value.is_null())
        {
            if value.as_bool().is_none() {
                return Err(format!(
                    "Codex modelCatalog model '{model}': supportsParallelToolCalls must be a boolean"
                ));
            }
            // This repo's Codex catalog storage does not carry this flag yet;
            // validate it for link compatibility but do not persist an unknown key.
        }

        if let Some(value) = object
            .get("inputModalities")
            .or_else(|| object.get("input_modalities"))
            .or_else(|| {
                object
                    .get("modalities")
                    .and_then(|modalities| modalities.get("input"))
            })
            .filter(|value| !value.is_null())
        {
            let Some(items) = value.as_array() else {
                return Err(format!(
                    "Codex modelCatalog model '{model}': inputModalities must be an array"
                ));
            };
            let mut parsed: Vec<String> = Vec::new();
            for item in items {
                let modality = codex_single_line_str(item, "inputModalities")?.trim();
                if !CODEX_INPUT_MODALITIES.contains(&modality) {
                    return Err(format!(
                        "Codex modelCatalog model '{model}': unsupported input modality '{modality}'"
                    ));
                }
                if !parsed.iter().any(|existing| existing.as_str() == modality) {
                    parsed.push(modality.to_string());
                }
            }
            if parsed.is_empty() {
                return Err(format!(
                    "Codex modelCatalog model '{model}': inputModalities must not be empty"
                ));
            }
            row.insert("modalities".to_string(), json!({ "input": parsed }));
        }

        let mut canonical_levels: Option<Vec<String>> = None;
        if let Some(value) = object
            .get("reasoningLevels")
            .or_else(|| object.get("reasoning_levels"))
            .filter(|value| !value.is_null())
        {
            let Some(items) = value.as_array() else {
                return Err(format!(
                    "Codex modelCatalog model '{model}': reasoningLevels must be an array"
                ));
            };
            let mut declared = Vec::new();
            for item in items {
                let level = codex_single_line_str(item, "reasoningLevels")?.trim();
                if !CODEX_REASONING_EFFORTS.contains(&level) {
                    return Err(format!(
                        "Codex modelCatalog model '{model}': unsupported reasoning level '{level}'"
                    ));
                }
                declared.push(level);
            }
            let ordered: Vec<String> = CODEX_REASONING_EFFORTS
                .iter()
                .filter(|effort| declared.contains(effort))
                .map(|effort| (*effort).to_string())
                .collect();
            if ordered.is_empty() {
                return Err(format!(
                    "Codex modelCatalog model '{model}': reasoningLevels must not be empty"
                ));
            }
            row.insert("reasoningLevels".to_string(), json!(ordered));
            canonical_levels = Some(ordered);
        }

        if let Some(value) = object
            .get("defaultReasoningLevel")
            .or_else(|| object.get("default_reasoning_level"))
            .filter(|value| !value.is_null())
        {
            let level = codex_single_line_str(value, "defaultReasoningLevel")?.trim();
            if !level.is_empty() {
                if !CODEX_REASONING_EFFORTS.contains(&level) {
                    return Err(format!(
                        "Codex modelCatalog model '{model}': unsupported defaultReasoningLevel '{level}'"
                    ));
                }
                if let Some(levels) = &canonical_levels {
                    if !levels.iter().any(|item| item == level) {
                        return Err(format!(
                            "Codex modelCatalog model '{model}': defaultReasoningLevel '{level}' is not in reasoningLevels"
                        ));
                    }
                }
                row.insert(
                    "defaultReasoningLevel".to_string(),
                    Value::String(level.to_string()),
                );
            }
        }

        entries.push(Value::Object(row));
    }

    if let Some(default_id) = explicit_default {
        if default_id.starts_with("ccs-") {
            return Err(format!(
                "Codex model '{default_id}' uses reserved 'ccs-' prefix"
            ));
        }
        match entries.iter().position(|entry| {
            entry.get("model").and_then(Value::as_str) == Some(default_id)
        }) {
            Some(0) => {}
            Some(index) => {
                let first = entries.remove(index);
                entries.insert(0, first);
            }
            None if !entries.is_empty() => {
                entries.insert(0, json!({ "model": default_id }));
            }
            None => {}
        }
    }

    let Some(first) = entries
        .first()
        .and_then(|entry| entry.get("model"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Ok(None);
    };
    Ok(Some((first, json!({ "models": entries }))))
}

/// Top-level `model_reasoning_effort` for a generated config.toml follows the
/// default model's own declared effort instead of overriding it with `high`.
fn default_reasoning_effort(catalog: Option<&Value>) -> &str {
    let row = catalog.and_then(|catalog| catalog.pointer("/models/0"));
    if let Some(level) = row
        .and_then(|row| row.get("defaultReasoningLevel"))
        .and_then(Value::as_str)
    {
        return level;
    }
    let levels = row
        .and_then(|row| row.get("reasoningLevels"))
        .and_then(Value::as_array);
    match levels {
        Some(levels) if !levels.iter().any(|level| level.as_str() == Some("high")) => levels
            .last()
            .and_then(Value::as_str)
            .unwrap_or("high"),
        _ => "high",
    }
}

/// `{"auth": {"OPENAI_API_KEY"?}, "config": "<TOML string>", "modelCatalog"?: {...}}`.
/// The TOML contains `model_provider = "custom"`, optional `model`, and a
/// `[model_providers.custom]` table whose `name` is the provider display name.
/// Reusing the shared `custom` id keeps imported records on the same provider
/// bucket as every other AI Toolbox-managed Codex channel, so resuming one of
/// their sessions never trips Codex's provider lookup. Raw TOML configs are
/// kept verbatim; JSON configs may carry `modelCatalog.models`, which is
/// validated and written back as the provider's catalog.
pub(super) fn build_codex_settings(request: &DeepLinkImportRequest) -> Result<String, String> {
    let payload = parse_codex_config_payload(request.config.as_deref())?;
    let explicit_default = request
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_string)
        .or_else(|| {
            payload.toml.as_deref().and_then(
                crate::coding::proxy_gateway::provider_protocol::codex_model_from_config,
            )
        });
    let catalog = codex_model_catalog(
        payload.raw_model_catalog.as_ref(),
        explicit_default.as_deref(),
    )?;
    let config_toml = match payload.toml {
        Some(config) => config,
        None => {
            let mut root = toml::map::Map::new();
            root.insert(
                "model_provider".to_string(),
                toml::Value::String("custom".to_string()),
            );
            let model = explicit_default
                .clone()
                .or_else(|| catalog.as_ref().map(|(first, _)| first.clone()));
            if let Some(model) = model {
                root.insert("model".to_string(), toml::Value::String(model));
            }
            if let Some((_, catalog_value)) = catalog.as_ref() {
                root.insert(
                    "model_reasoning_effort".to_string(),
                    toml::Value::String(default_reasoning_effort(Some(catalog_value)).to_string()),
                );
            }

            let mut provider_table = toml::map::Map::new();
            provider_table.insert(
                "wire_api".to_string(),
                toml::Value::String("responses".to_string()),
            );
            provider_table.insert(
                "name".to_string(),
                toml::Value::String(request.name.clone()),
            );
            if let Some(base_url) = &request.base_url {
                provider_table.insert(
                    "base_url".to_string(),
                    toml::Value::String(base_url.clone()),
                );
            }
            let mut model_providers = toml::map::Map::new();
            model_providers.insert("custom".to_string(), toml::Value::Table(provider_table));
            root.insert(
                "model_providers".to_string(),
                toml::Value::Table(model_providers),
            );

            toml::to_string(&toml::Value::Table(root))
                .map_err(|e| format!("deep-link: failed to serialize codex TOML: {e}"))?
        }
    };

    let mut auth = Map::new();
    if let Some(api_key) = request.api_key.as_deref().or(payload.auth_api_key.as_deref()) {
        auth.insert("OPENAI_API_KEY".to_string(), Value::String(api_key.to_string()));
    }

    let mut settings = json!({
        "auth": Value::Object(auth),
        "config": config_toml,
    });
    if let Some((_, catalog_value)) = catalog {
        settings["modelCatalog"] = catalog_value;
    } else if !request.connection.models.is_empty() {
        let api_format = request.connection.api_format.as_deref();
        let enriched_models: Vec<SharedModel> = request
            .connection
            .models
            .iter()
            .map(|model| {
                let preset = preset_for_model(&model.id, api_format);
                let preset_ref = preset.as_ref();
                let mut enriched = model.clone();
                if let Some(name) = resolved_name(model, preset_ref) {
                    enriched.name = Some(name);
                }
                enriched.context_window = resolved_context_window(model, preset_ref);
                enriched.input = resolved_input_modalities(model, preset_ref)
                    .map(|items| {
                        items
                            .into_iter()
                            .filter(|kind| matches!(kind.as_str(), "text" | "image" | "audio"))
                            .collect::<Vec<_>>()
                    })
                    .filter(|items| !items.is_empty());
                enriched
            })
            .collect();
        settings["modelCatalog"] = json!({ "models": model_catalog(&enriched_models) });
    }
    serde_json::to_string(&settings)
        .map_err(|e| format!("deep-link: failed to serialize codex settings: {e}"))
}

/// `{"env": {GEMINI_API_KEY?, GOOGLE_GEMINI_BASE_URL?, GEMINI_MODEL?}, "config": {}}`.
/// If `config` is provided, it overrides the built `settings_config` verbatim.
pub(super) fn build_gemini_settings(request: &DeepLinkImportRequest) -> Result<String, String> {
    let settings_config = match request.config.as_deref() {
        Some(cfg) if !cfg.trim().is_empty() => cfg.to_string(),
        _ => {
            let mut env = Map::new();
            if let Some(api_key) = &request.api_key {
                env.insert("GEMINI_API_KEY".to_string(), Value::String(api_key.clone()));
            }
            if let Some(base_url) = &request.base_url {
                env.insert(
                    "GOOGLE_GEMINI_BASE_URL".to_string(),
                    Value::String(base_url.clone()),
                );
            }
            if let Some(model) = &request.model {
                env.insert("GEMINI_MODEL".to_string(), Value::String(model.clone()));
            }
            if let Some(version) = &request.connection.api_version {
                env.insert("GOOGLE_GENAI_API_VERSION".to_string(), json!(version));
            }
            if uses_bearer_auth(request.connection.api_key_field.as_deref()) {
                env.insert("GEMINI_API_KEY_AUTH_MECHANISM".to_string(), json!("bearer"));
            }
            serde_json::to_string(&json!({
                "env": Value::Object(env),
                "config": Value::Object(Map::new()),
            }))
            .map_err(|e| format!("deep-link: failed to serialize gemini settings: {e}"))?
        }
    };
    Ok(settings_config)
}

pub(super) fn build_desktop_routes(request: &DeepLinkImportRequest) -> Value {
    let mut routes = Map::new();
    for (index, model) in request.connection.models.iter().enumerate() {
        let id = if crate::coding::claude_desktop::config_writer::is_claude_safe_model_id(&model.id)
        {
            model.id.clone()
        } else {
            format!("claude-sonnet-share-{}", index + 1)
        };
        let mut route =
            json!({ "model": model.id, "labelOverride": model.name.as_ref().unwrap_or(&model.id) });
        // Desktop only understands tier aliases; subagent/custom stay plain
        // routes so the desktop config never receives an alias it rejects.
        let role = CLAUDE_TIER_ROLES
            .iter()
            .find(|role| request.connection.model_roles.get(**role) == Some(&model.id))
            .copied()
            .or_else(|| (request.model.as_ref() == Some(&model.id)).then_some("sonnet"));
        if let Some(role) = role {
            route["tierAlias"] = json!(role);
        }
        routes.insert(id, route);
    }
    Value::Object(routes)
}

/// Lowercase, replace non-[a-z0-9] runs with `-`, trim leading/trailing `-`.
/// Used as the codex `model_provider` id and `[model_providers.<id>]` key.
pub(super) fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true; // suppress leading dashes
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "provider".to_string()
    } else {
        slug
    }
}

pub(super) fn build_catalog_settings(request: &DeepLinkImportRequest) -> Result<String, String> {
    let format = request
        .connection
        .api_format
        .as_deref()
        .unwrap_or("openai_chat");
    let models: Vec<Value> = request
        .connection
        .models
        .iter()
        .enumerate()
        .map(|(index, model)| {
            let key = format!("model-{}", index + 1);
            let mut entry = json!({ "key": key, "model": model.id });
            let preset = preset_for_model(&model.id, Some(format));
            let preset_ref = preset.as_ref();
            if let Some(name) = resolved_name(model, preset_ref) {
                entry["displayName"] = json!(name);
            }
            if request.app == "kimi" {
                entry["provider"] = json!("custom");
                let max_context = model
                    .context_window
                    .map(u64::from)
                    .or_else(|| preset_ref.and_then(|preset| preset.context_limit))
                    .unwrap_or(262_144);
                entry["maxContextSize"] = json!(max_context);
                let input_modalities = resolved_input_modalities(model, preset_ref);
                let mut capabilities = Vec::new();
                if let Some(input) = &input_modalities {
                    if input.iter().any(|kind| kind == "image") {
                        capabilities.push("image_in");
                    }
                    if input.iter().any(|kind| kind == "video") {
                        capabilities.push("video_in");
                    }
                }
                if preset_ref
                    .and_then(|preset| preset.tool_call)
                    .unwrap_or(false)
                {
                    capabilities.push("tool_use");
                }
                if resolved_reasoning(model, preset_ref) == Some(true) {
                    capabilities.push("thinking");
                }
                if !capabilities.is_empty() {
                    entry["capabilities"] = json!(capabilities);
                }
            } else {
                entry["apiBackend"] = json!(match format {
                    "openai_responses" => "responses",
                    "anthropic_messages" => "messages",
                    _ => "chat_completions",
                });
                if let Some(url) = &request.base_url {
                    entry["baseUrl"] = json!(url);
                }
                if let Some(window) = resolved_context_window(model, preset_ref) {
                    entry["contextWindow"] = json!(window);
                }
                if let Some(input) = resolved_input_modalities(model, preset_ref) {
                    entry["modalities"] = json!({ "input": input });
                }
            }
            entry
        })
        .collect();
    let default_key = request
        .model
        .as_ref()
        .and_then(|default| {
            models
                .iter()
                .find(|model| model["model"].as_str() == Some(default))
        })
        .or_else(|| models.first())
        .and_then(|model| model["key"].as_str());
    let mut settings = json!({ "auth": {}, "modelCatalog": { "models": models } });
    if let Some(key) = &request.api_key {
        settings["auth"]["API_KEY"] = json!(key);
    }
    if let Some(key) = default_key {
        settings["defaultModelKey"] = json!(key);
    }
    if request.app == "grok" {
        // Channel-level Base URL SoT. Grok's live `[model.<key>]` tables are the channel
        // config, so an import whose model list is empty would otherwise land without any
        // address: the frontend keeps this field across model-list edits, and a shared
        // link has to restore it (issue #391). Kimi keeps the equivalent value in
        // `providerConfigs.<key>.base_url`, written by its own branch below.
        if let Some(url) = &request.base_url {
            settings["baseUrl"] = json!(url);
        }
    }
    if request.app == "kimi" {
        settings["providerConfigs"] = json!({ "custom": { "type": "openai_legacy" } });
        if let Some(url) = &request.base_url {
            settings["providerConfigs"]["custom"]["base_url"] = json!(url);
        }
    }
    serde_json::to_string(&settings).map_err(|error| error.to_string())
}

pub(super) fn build_native_provider(request: &DeepLinkImportRequest) -> Result<Value, String> {
    let format = request
        .connection
        .api_format
        .as_deref()
        .unwrap_or("openai_chat");
    let api = match format {
        "anthropic_messages" => "anthropic-messages",
        "openai_responses" => "openai-responses",
        "gemini_native" => "google-generative-ai",
        _ => "openai-completions",
    };
    let headers = static_headers(&request.connection.headers)?;
    if request.app == "opencode" {
        let npm = match format {
            "anthropic_messages" => "@ai-sdk/anthropic",
            "openai_responses" => "@ai-sdk/openai",
            "gemini_native" => "@ai-sdk/google",
            _ => "@ai-sdk/openai-compatible",
        };
        let mut provider = json!({ "name": request.name, "npm": npm, "options": {}, "models": {} });
        if let Some(url) = &request.base_url {
            provider["options"]["baseURL"] = json!(url);
        }
        if let Some(key) = &request.api_key {
            let field = if format == "anthropic_messages"
                && uses_bearer_auth(request.connection.api_key_field.as_deref())
            {
                "authToken"
            } else {
                "apiKey"
            };
            provider["options"][field] = json!(key);
        }
        if !headers.is_empty() {
            provider["options"]["headers"] = json!(headers);
        }
        for model in &request.connection.models {
            let preset = preset_for_model(&model.id, Some(format));
            let preset_ref = preset.as_ref();
            let mut entry = json!({
                "name": resolved_name(model, preset_ref).unwrap_or_else(|| model.id.clone())
            });
            if let (Some(context), Some(output)) = (
                resolved_context_window(model, preset_ref),
                resolved_max_tokens(model, preset_ref),
            ) {
                entry["limit"] = json!({ "context": context, "output": output });
            }
            if let Some(input) = resolved_input_modalities(model, preset_ref) {
                let output = preset_ref
                    .and_then(|preset| preset.output_modalities.clone())
                    .filter(|items| !items.is_empty())
                    .unwrap_or_else(|| vec!["text".to_string()]);
                entry["modalities"] = json!({ "input": input, "output": output });
            }
            if let Some(reasoning) = resolved_reasoning(model, preset_ref) {
                entry["reasoning"] = json!(reasoning);
            }
            if let Some(preset) = preset_ref {
                if let Some(tool_call) = preset.tool_call {
                    entry["tool_call"] = json!(tool_call);
                }
                if let Some(attachment) = preset.attachment {
                    entry["attachment"] = json!(attachment);
                }
                if let Some(temperature) = preset.temperature {
                    entry["temperature"] = json!(temperature);
                }
                if let Some(options) = preset.options.as_ref().filter(|map| !map.is_empty()) {
                    entry["options"] = Value::Object(options.clone());
                }
                if let Some(variants) = preset.variants.as_ref().filter(|map| !map.is_empty()) {
                    entry["variants"] = Value::Object(variants.clone());
                }
            }
            provider["models"][&model.id] = entry;
        }
        return Ok(provider);
    }
    if request.app == "hermes" {
        let mode = match format {
            "anthropic_messages" => "anthropic",
            "openai_responses" => "openai-responses",
            "gemini_native" => "google",
            _ => "openai",
        };
        let mut models = request.connection.models.clone();
        if let Some(default) = &request.model {
            if let Some(index) = models.iter().position(|model| &model.id == default) {
                let model = models.remove(index);
                models.insert(0, model);
            }
        }
        let models: Vec<Value> = models
            .iter()
            .map(|model| {
                let preset = preset_for_model(&model.id, Some(format));
                let preset_ref = preset.as_ref();
                let mut entry = json!({ "id": model.id });
                if let Some(context) = resolved_context_window(model, preset_ref) {
                    entry["context_length"] = json!(context);
                }
                if let Some(tokens) = resolved_max_tokens(model, preset_ref) {
                    entry["max_tokens"] = json!(tokens);
                }
                if let Some(name) = resolved_name(model, preset_ref) {
                    entry["name"] = json!(name);
                }
                if resolved_reasoning(model, preset_ref) == Some(true) {
                    entry["reasoning"] = json!(true);
                }
                entry
            })
            .collect();
        let mut provider =
            json!({ "api_mode": mode, "models": models, "display_name": request.name });
        if let Some(url) = &request.base_url {
            provider["base_url"] = json!(url);
        }
        if let Some(key) = &request.api_key {
            provider["api_key"] = json!(key);
        }
        return Ok(provider);
    }
    let mut models = Vec::with_capacity(request.connection.models.len());
    for model in &request.connection.models {
        let preset = preset_for_model(&model.id, Some(format));
        let preset_ref = preset.as_ref();
        let mut filled = model.clone();
        filled.name = resolved_name(model, preset_ref);
        filled.context_window = resolved_context_window(model, preset_ref);
        filled.max_tokens = resolved_max_tokens(model, preset_ref);
        filled.reasoning = resolved_reasoning(model, preset_ref);
        filled.input = resolved_input_modalities(model, preset_ref)
            .map(|items| {
                items
                    .into_iter()
                    .filter(|kind| matches!(kind.as_str(), "text" | "image"))
                    .collect::<Vec<_>>()
            })
            .filter(|items| !items.is_empty());
        models.push(filled);
    }
    let mut provider = json!({ "api": api, "models": models });
    if let Some(url) = &request.base_url {
        provider[if request.app == "dsh" {
            "baseURL"
        } else {
            "baseUrl"
        }] = json!(url);
    }
    if request.app != "dsh" {
        if let Some(key) = &request.api_key {
            provider["apiKey"] = json!(key);
        }
    }
    if !headers.is_empty() {
        provider["headers"] = json!(headers);
    }
    if format == "anthropic_messages"
        && uses_bearer_auth(request.connection.api_key_field.as_deref())
    {
        provider["authHeader"] = json!(true);
    }
    if request.app == "dsh" {
        provider["displayName"] = json!(request.name);
    }
    Ok(provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::deeplink::parser::parse_deeplink_url;

    fn req_for(app: &str) -> DeepLinkImportRequest {
        parse_deeplink_url(&format!(
            "aitoolbox://v1/import?resource=provider&app={app}&name=My%20Provider&category=custom&apiKey=sk-x&baseUrl=https%3A%2F%2Fapi.example.com&model=m1"
        ))
        .unwrap()
    }

    #[test]
    fn claude_env_shape() {
        let req = req_for("claude");
        let (settings, extra) = build_claude_settings(&req).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(v["env"]["ANTHROPIC_AUTH_TOKEN"], "sk-x");
        assert_eq!(v["env"]["ANTHROPIC_BASE_URL"], "https://api.example.com");
        assert_eq!(v["env"]["ANTHROPIC_MODEL"], "m1");
        assert_eq!(extra.as_deref(), Some("{}"));
    }

    #[test]
    fn claude_config_override() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;
        let cfg = URL_SAFE_NO_PAD.encode(r#"{"env":{"X":"1"}}"#);
        let req = parse_deeplink_url(&format!(
            "aitoolbox://v1/import?resource=provider&app=claude&name=T&category=custom&config={cfg}"
        ))
        .unwrap();
        let (settings, _) = build_claude_settings(&req).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(v["env"]["X"], "1");
        assert!(v["env"].get("ANTHROPIC_AUTH_TOKEN").is_none());
    }

    #[test]
    fn claude_role_names_and_env_only_bindings_are_written() {
        let mut request = req_for("claude");
        request.connection.models = serde_json::from_value(json!([
            { "id": "sonnet-upstream", "name": "GLM-5.3-Flash" },
            { "id": "sub-upstream" },
            { "id": "custom-upstream", "name": "DeepSeek V4 Pro" }
        ]))
        .unwrap();
        request.connection.model_roles = serde_json::from_value(json!({
            "sonnet": "sonnet-upstream",
            "subagent": "sub-upstream",
            "custom": "custom-upstream"
        }))
        .unwrap();
        let (settings, _) = build_claude_settings(&request).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(
            v["env"]["ANTHROPIC_DEFAULT_SONNET_MODEL"],
            "sonnet-upstream"
        );
        assert_eq!(
            v["env"]["ANTHROPIC_DEFAULT_SONNET_MODEL_NAME"],
            "GLM-5.3-Flash"
        );
        assert_eq!(v["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "sub-upstream");
        assert!(v["env"].get("CLAUDE_CODE_SUBAGENT_MODEL_NAME").is_none());
        assert_eq!(v["env"]["ANTHROPIC_CUSTOM_MODEL_OPTION"], "custom-upstream");
        assert_eq!(
            v["env"]["ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"],
            "DeepSeek V4 Pro"
        );
        // The default model must not leak into the env-only bindings.
        assert!(v["env"].get("ANTHROPIC_DEFAULT_OPUS_MODEL").is_none());
        assert!(v["env"].get("ANTHROPIC_DEFAULT_FABLE_MODEL").is_none());
        assert!(v["env"].get("ANTHROPIC_DEFAULT_HAIKU_MODEL").is_none());
    }

    #[test]
    fn desktop_imports_skip_claude_code_env_only_bindings() {
        let mut request = req_for("claudedesktop");
        request.connection.models = serde_json::from_value(json!([
            { "id": "sub-upstream" },
            { "id": "custom-upstream" }
        ]))
        .unwrap();
        request.connection.model_roles = serde_json::from_value(json!({
            "subagent": "sub-upstream",
            "custom": "custom-upstream"
        }))
        .unwrap();
        let (settings, _) = build_claude_settings(&request).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        assert!(v["env"].get("CLAUDE_CODE_SUBAGENT_MODEL").is_none());
        assert!(v["env"].get("ANTHROPIC_CUSTOM_MODEL_OPTION").is_none());
    }

    #[test]
    fn desktop_routes_never_alias_subagent_or_custom_roles() {
        let mut request = req_for("claudedesktop");
        request.model = None;
        request.connection.models = serde_json::from_value(json!([
            { "id": "sub-upstream" },
            { "id": "custom-upstream" }
        ]))
        .unwrap();
        request.connection.model_roles = serde_json::from_value(json!({
            "subagent": "sub-upstream",
            "custom": "custom-upstream"
        }))
        .unwrap();
        let routes = build_desktop_routes(&request);
        for route in routes.as_object().unwrap().values() {
            assert!(route.get("tierAlias").is_none(), "{route}");
        }
    }

    #[test]
    fn codex_toml_shape() {
        let req = req_for("codex");
        let settings = build_codex_settings(&req).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(v["auth"]["OPENAI_API_KEY"], "sk-x");
        let config = v["config"].as_str().unwrap();
        assert!(config.contains(r#"model_provider = "custom""#));
        assert!(config.contains("model = \"m1\""));
        assert!(config.contains("[model_providers.custom]"));
        assert!(!config.contains("[model_providers.my-provider]"));
        assert!(config.contains("base_url = \"https://api.example.com\""));
        assert!(config.contains("name = \"My Provider\""));
    }

    #[test]
    fn gemini_env_shape() {
        let req = req_for("gemini");
        let settings = build_gemini_settings(&req).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(v["env"]["GEMINI_API_KEY"], "sk-x");
        assert_eq!(
            v["env"]["GOOGLE_GEMINI_BASE_URL"],
            "https://api.example.com"
        );
        assert_eq!(v["env"]["GEMINI_MODEL"], "m1");
        assert!(v["config"].is_object());
    }

    #[test]
    fn slugify_handles_names() {
        assert_eq!(slugify("OpenRouter"), "openrouter");
        assert_eq!(slugify("My Cool API!"), "my-cool-api");
        assert_eq!(slugify("---"), "provider");
        assert_eq!(slugify("  spaces  "), "spaces");
    }

    #[test]
    fn codex_config_override_uses_verbatim_toml() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;
        let custom_toml = r#"model_provider = "custom"
model = "override"
[model_providers.custom]
name = "Custom"
base_url = "https://override.example.com"
"#;
        let cfg = URL_SAFE_NO_PAD.encode(custom_toml);
        let req = parse_deeplink_url(&format!(
            "aitoolbox://v1/import?resource=provider&app=codex&name=X&category=custom&config={cfg}"
        ))
        .unwrap();
        let settings = build_codex_settings(&req).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        // When config is provided it is used verbatim as the TOML `config`
        // string; apiKey (none here) still drives auth but no slug-derived
        // provider block is synthesized.
        let config = v["config"].as_str().unwrap();
        assert!(config.contains("model_provider = \"custom\""));
        assert!(config.contains("model = \"override\""));
        assert!(
            !config.contains("[model_providers.x]"),
            "slug block must NOT be synthesized when config overrides"
        );
        assert!(v["auth"].is_object());
    }

    #[test]
    fn codex_without_model_omits_model_line() {
        // No `model` param: the TOML must keep model_providers but drop `model`.
        let req = parse_deeplink_url(
            "aitoolbox://v1/import?resource=provider&app=codex&name=NoModel&category=custom&baseUrl=https%3A%2F%2Fx.com",
        )
        .unwrap();
        let settings = build_codex_settings(&req).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        let config = v["config"].as_str().unwrap();
        assert!(config.contains(r#"model_provider = "custom""#));
        assert!(!config.contains("model ="));
        assert!(config.contains("[model_providers.custom]"));
    }

    #[test]
    fn gemini_config_override_replaces_settings() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;
        let cfg = URL_SAFE_NO_PAD.encode(r#"{"env":{"GEMINI_API_KEY":"custom-key"}}"#);
        let req = parse_deeplink_url(&format!(
            "aitoolbox://v1/import?resource=provider&app=gemini&name=X&category=custom&config={cfg}"
        ))
        .unwrap();
        let settings = build_gemini_settings(&req).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(v["env"]["GEMINI_API_KEY"], "custom-key");
        // The override replaces the whole settings_config; builder adds nothing.
        assert!(v.get("config").is_none());
    }

    #[test]
    fn claude_settings_omit_unset_fields() {
        // Only name+category: no apiKey/baseUrl/model, so env must be empty object.
        let req = parse_deeplink_url(
            "aitoolbox://v1/import?resource=provider&app=claude&name=Empty&category=official",
        )
        .unwrap();
        let (settings, extra) = build_claude_settings(&req).unwrap();
        let v: Value = serde_json::from_str(&settings).unwrap();
        assert!(v["env"].as_object().unwrap().is_empty());
        assert_eq!(extra.as_deref(), Some("{}"));
    }

    #[test]
    fn native_model_metadata_obeys_target_limit_and_modality_shapes() {
        let mut request = req_for("opencode");
        request.connection.api_format = Some("openai_chat".to_string());
        request.connection.models = serde_json::from_value(json!([
            { "id": "complete", "contextWindow": 64000, "maxTokens": 8000, "input": ["text", "image", "audio"] },
            { "id": "context-only", "contextWindow": 128000 },
            { "id": "output-only", "maxTokens": 16000 }
        ])).unwrap();
        let opencode = build_native_provider(&request).unwrap();
        assert_eq!(
            opencode["models"]["complete"]["limit"],
            json!({ "context": 64000, "output": 8000 })
        );
        assert_eq!(
            opencode["models"]["complete"]["modalities"]["output"],
            json!(["text"])
        );
        assert!(opencode["models"]["context-only"].get("limit").is_none());
        assert!(opencode["models"]["output-only"].get("limit").is_none());
        for target in ["pi", "omp", "openclaw", "dsh"] {
            request.app = target.to_string();
            let provider = build_native_provider(&request).unwrap();
            assert_eq!(
                provider["models"][0]["input"],
                json!(["text", "image"]),
                "{target}"
            );
            assert_eq!(provider["models"][1]["contextWindow"], 128000, "{target}");
        }
    }

    #[test]
    fn catalog_settings_store_the_channel_base_url_for_grok_and_kimi() {
        // Issue #391: an emptied model list makes the channel URL the only address a
        // Grok provider has, so the import must persist it at channel level too.
        let mut request = req_for("grok");
        request.connection.models = serde_json::from_value(json!([{ "id": "m1" }])).unwrap();
        let grok: Value = serde_json::from_str(&build_catalog_settings(&request).unwrap()).unwrap();
        assert_eq!(grok["baseUrl"], "https://api.example.com");
        assert_eq!(
            grok["modelCatalog"]["models"][0]["baseUrl"],
            "https://api.example.com"
        );

        request.app = "kimi".to_string();
        let kimi: Value = serde_json::from_str(&build_catalog_settings(&request).unwrap()).unwrap();
        assert!(kimi.get("baseUrl").is_none());
        assert_eq!(
            kimi["providerConfigs"]["custom"]["base_url"],
            "https://api.example.com"
        );
    }

    fn request_with_models(app: &str, api_format: &str, models: Value) -> DeepLinkImportRequest {
        let mut request = req_for(app);
        request.connection.api_format = Some(api_format.to_string());
        request.connection.models = serde_json::from_value(models).unwrap();
        request
    }

    #[test]
    fn opencode_fills_missing_fields_from_curated_preset() {
        let request = request_with_models(
            "opencode",
            "anthropic_messages",
            json!([{ "id": "claude-sonnet-4-6" }]),
        );
        let provider = build_native_provider(&request).unwrap();
        let model = &provider["models"]["claude-sonnet-4-6"];
        assert_eq!(model["name"], "Claude Sonnet 4.6");
        assert_eq!(
            model["limit"],
            json!({ "context": 1000000, "output": 128000 })
        );
        assert_eq!(
            model["modalities"],
            json!({ "input": ["text", "image", "pdf"], "output": ["text"] })
        );
        assert_eq!(model["reasoning"], true);
        assert_eq!(model["tool_call"], true);
        assert_eq!(model["attachment"], true);
        assert_eq!(model["temperature"], true);
        assert_eq!(model["variants"]["high"]["effort"], "high");
        assert!(model.get("options").is_none());
    }

    #[test]
    fn opencode_fills_missing_fields_from_models_dev_l2_catalog() {
        let request = request_with_models(
            "opencode",
            "openai_chat",
            json!([{ "id": "kimi-k2-0905-preview" }]),
        );
        let provider = build_native_provider(&request).unwrap();
        let model = &provider["models"]["kimi-k2-0905-preview"];
        assert_eq!(model["name"], "Kimi K2 0905");
        assert_eq!(
            model["limit"],
            json!({ "context": 262144, "output": 262144 })
        );
        assert_eq!(
            model["modalities"],
            json!({ "input": ["text"], "output": ["text"] })
        );
        assert_eq!(model["reasoning"], false);
        assert_eq!(model["tool_call"], true);
        assert_eq!(model["attachment"], false);
        assert_eq!(model["temperature"], true);
        assert!(model.get("variants").is_none());
        assert!(model.get("options").is_none());
    }

    #[test]
    fn opencode_keeps_explicit_model_fields_and_id_casing() {
        let request = request_with_models(
            "opencode",
            "anthropic_messages",
            json!([{
                "id": "CLAUDE-SONNET-4-6",
                "name": "My Model",
                "contextWindow": 1234,
                "maxTokens": 567,
                "reasoning": false,
                "input": ["image"]
            }]),
        );
        let provider = build_native_provider(&request).unwrap();
        let models = provider["models"].as_object().unwrap();
        assert!(models.contains_key("CLAUDE-SONNET-4-6"));
        assert!(!models.contains_key("claude-sonnet-4-6"));
        let explicit = &provider["models"]["CLAUDE-SONNET-4-6"];
        assert_eq!(explicit["name"], "My Model");
        assert_eq!(explicit["limit"], json!({ "context": 1234, "output": 567 }));
        assert_eq!(explicit["reasoning"], false);
        assert_eq!(explicit["modalities"]["input"], json!(["image"]));
        // Preset-only metadata still fills in around explicit fields.
        assert_eq!(explicit["tool_call"], true);

        // Missing half of the limit pair is filled from the preset.
        let context_only_request = request_with_models(
            "opencode",
            "anthropic_messages",
            json!([{ "id": "claude-sonnet-4-6", "contextWindow": 4321 }]),
        );
        let context_only_provider = build_native_provider(&context_only_request).unwrap();
        let context_only = &context_only_provider["models"]["claude-sonnet-4-6"];
        assert_eq!(
            context_only["limit"],
            json!({ "context": 4321, "output": 128000 })
        );
    }

    #[test]
    fn pi_family_fills_missing_fields_with_target_modality_filter() {
        for target in ["pi", "omp", "openclaw", "dsh"] {
            let request = request_with_models(
                target,
                "openai_chat",
                json!([
                    { "id": "kimi-k2-0905-preview" },
                    { "id": "gemini-flash-lite-latest" },
                    {
                        "id": "claude-sonnet-4-6",
                        "name": "Explicit",
                        "contextWindow": 999,
                        "maxTokens": 111,
                        "reasoning": false,
                        "input": ["image", "audio"]
                    }
                ]),
            );
            let provider = build_native_provider(&request).unwrap();
            let models = provider["models"].as_array().unwrap();
            assert_eq!(models[0]["name"], "Kimi K2 0905", "{target}");
            assert_eq!(models[0]["contextWindow"], 262144, "{target}");
            assert_eq!(models[0]["maxTokens"], 262144, "{target}");
            assert_eq!(models[0]["reasoning"], false, "{target}");
            assert_eq!(models[0]["input"], json!(["text"]), "{target}");

            assert_eq!(models[1]["contextWindow"], 1048576, "{target}");
            assert_eq!(models[1]["maxTokens"], 65536, "{target}");
            assert_eq!(models[1]["reasoning"], true, "{target}");
            assert_eq!(models[1]["input"], json!(["text", "image"]), "{target}");

            assert_eq!(models[2]["name"], "Explicit", "{target}");
            assert_eq!(models[2]["contextWindow"], 999, "{target}");
            assert_eq!(models[2]["maxTokens"], 111, "{target}");
            assert_eq!(models[2]["reasoning"], false, "{target}");
            assert_eq!(models[2]["input"], json!(["image"]), "{target}");
        }
    }

    #[test]
    fn hermes_fills_missing_fields_and_only_writes_true_reasoning() {
        let request = request_with_models(
            "hermes",
            "openai_chat",
            json!([
                { "id": "kimi-k2-0905-preview" },
                { "id": "gemini-flash-lite-latest" },
                {
                    "id": "claude-sonnet-4-6",
                    "name": "Explicit",
                    "contextWindow": 123,
                    "maxTokens": 456,
                    "reasoning": false
                }
            ]),
        );
        let provider = build_native_provider(&request).unwrap();
        let models = provider["models"].as_array().unwrap();
        assert_eq!(models[0]["name"], "Kimi K2 0905");
        assert_eq!(models[0]["context_length"], 262144);
        assert_eq!(models[0]["max_tokens"], 262144);
        assert!(models[0].get("reasoning").is_none());

        assert_eq!(models[1]["name"], "Gemini Flash-Lite Latest");
        assert_eq!(models[1]["context_length"], 1048576);
        assert_eq!(models[1]["max_tokens"], 65536);
        assert_eq!(models[1]["reasoning"], true);

        assert_eq!(models[2]["name"], "Explicit");
        assert_eq!(models[2]["context_length"], 123);
        assert_eq!(models[2]["max_tokens"], 456);
        assert!(models[2].get("reasoning").is_none());
    }

    #[test]
    fn grok_catalog_fills_missing_fields_and_preserves_explicit_values() {
        let request = request_with_models(
            "grok",
            "openai_chat",
            json!([
                { "id": "kimi-k2-0905-preview" },
                {
                    "id": "claude-sonnet-4-6",
                    "name": "Custom",
                    "contextWindow": 1000,
                    "input": ["image"]
                }
            ]),
        );
        let settings: Value =
            serde_json::from_str(&build_catalog_settings(&request).unwrap()).unwrap();
        let models = settings["modelCatalog"]["models"].as_array().unwrap();
        assert_eq!(models[0]["displayName"], "Kimi K2 0905");
        assert_eq!(models[0]["contextWindow"], 262144);
        assert_eq!(models[0]["modalities"], json!({ "input": ["text"] }));

        assert_eq!(models[1]["displayName"], "Custom");
        assert_eq!(models[1]["contextWindow"], 1000);
        assert_eq!(models[1]["modalities"], json!({ "input": ["image"] }));
    }

    #[test]
    fn kimi_catalog_fills_missing_fields_and_derives_capabilities() {
        let request = request_with_models(
            "kimi",
            "openai_chat",
            json!([
                { "id": "kimi-k2-0905-preview" },
                { "id": "gemini-flash-lite-latest" },
                {
                    "id": "claude-sonnet-4-6",
                    "name": "Custom",
                    "contextWindow": 1234,
                    "reasoning": false,
                    "input": ["image"]
                },
                { "id": "unknown-model", "input": ["image"], "reasoning": true }
            ]),
        );
        let settings: Value =
            serde_json::from_str(&build_catalog_settings(&request).unwrap()).unwrap();
        let models = settings["modelCatalog"]["models"].as_array().unwrap();

        assert_eq!(models[0]["displayName"], "Kimi K2 0905");
        assert_eq!(models[0]["maxContextSize"], 262144);
        assert_eq!(models[0]["capabilities"], json!(["tool_use"]));

        assert_eq!(models[1]["displayName"], "Gemini Flash-Lite Latest");
        assert_eq!(models[1]["maxContextSize"], 1048576);
        assert_eq!(
            models[1]["capabilities"],
            json!(["image_in", "video_in", "tool_use", "thinking"])
        );

        assert_eq!(models[2]["displayName"], "Custom");
        assert_eq!(models[2]["maxContextSize"], 1234);
        assert_eq!(models[2]["capabilities"], json!(["image_in", "tool_use"]));

        assert_eq!(models[3]["capabilities"], json!(["image_in", "thinking"]));
    }

    #[test]
    fn codex_catalog_fills_missing_fields_and_filters_modalities() {
        let request = request_with_models(
            "codex",
            "openai_responses",
            json!([
                { "id": "kimi-k2-0905-preview" },
                { "id": "gemini-flash-lite-latest" },
                {
                    "id": "CLAUDE-SONNET-4-6",
                    "name": "Mine",
                    "contextWindow": 500,
                    "input": ["image", "pdf"]
                }
            ]),
        );
        let settings: Value = serde_json::from_str(&build_codex_settings(&request).unwrap()).unwrap();
        let models = settings["modelCatalog"]["models"].as_array().unwrap();

        assert_eq!(models[0]["model"], "kimi-k2-0905-preview");
        assert_eq!(models[0]["displayName"], "Kimi K2 0905");
        assert_eq!(models[0]["contextWindow"], 262144);
        assert_eq!(models[0]["modalities"], json!({ "input": ["text"] }));

        assert_eq!(models[1]["displayName"], "Gemini Flash-Lite Latest");
        assert_eq!(models[1]["contextWindow"], 1048576);
        assert_eq!(
            models[1]["modalities"],
            json!({ "input": ["text", "image", "audio"] })
        );

        assert_eq!(models[2]["model"], "CLAUDE-SONNET-4-6");
        assert_eq!(models[2]["displayName"], "Mine");
        assert_eq!(models[2]["contextWindow"], 500);
        assert_eq!(models[2]["modalities"], json!({ "input": ["image"] }));
    }

    fn codex_request_with_json_config(config: &Value) -> DeepLinkImportRequest {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;
        let encoded = URL_SAFE_NO_PAD.encode(config.to_string());
        parse_deeplink_url(&format!(
            "aitoolbox://v1/import?resource=provider&app=codex&name=Relay&apiKey=sk-x&baseUrl=https%3A%2F%2Fapi.example.com&config={encoded}"
        ))
        .unwrap()
    }

    fn codex_config_toml(settings: &Value) -> toml::Value {
        toml::from_str(settings["config"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn codex_json_config_model_catalog_is_validated_and_normalized() {
        let config = json!({
            "modelCatalog": {
                "models": [
                    {
                        "model": "glm-5.3",
                        "displayName": "GLM-5.3",
                        "contextWindow": 128000,
                        "inputModalities": ["text", "image", "text"],
                        "reasoningLevels": ["high", "low"],
                        "defaultReasoningLevel": "high",
                        "supportsParallelToolCalls": true,
                        "baseInstructions": "must-not-be-imported-from-link"
                    },
                    {
                        "model": "deepseek-v4-pro",
                        "display_name": "DeepSeek V4 Pro",
                        "context_window": 1000000,
                        "reasoning_levels": ["medium", "max"],
                        "modalities": { "input": ["text"] }
                    },
                    {
                        "model": "glm-5.3",
                        "displayName": "Duplicate Ignored"
                    }
                ]
            }
        });
        let request = codex_request_with_json_config(&config);
        let settings: Value =
            serde_json::from_str(&build_codex_settings(&request).unwrap()).unwrap();

        let config_toml = codex_config_toml(&settings);
        assert_eq!(config_toml["model"].as_str(), Some("glm-5.3"));
        assert_eq!(config_toml["model_reasoning_effort"].as_str(), Some("high"));
        assert_eq!(
            config_toml["model_providers"]["custom"]["base_url"].as_str(),
            Some("https://api.example.com")
        );
        assert_eq!(settings["auth"]["OPENAI_API_KEY"], "sk-x");
        assert_eq!(
            settings["modelCatalog"],
            json!({
                "models": [
                    {
                        "model": "glm-5.3",
                        "displayName": "GLM-5.3",
                        "contextWindow": 128000,
                        "modalities": { "input": ["text", "image"] },
                        "reasoningLevels": ["low", "high"],
                        "defaultReasoningLevel": "high"
                    },
                    {
                        "model": "deepseek-v4-pro",
                        "displayName": "DeepSeek V4 Pro",
                        "contextWindow": 1000000,
                        "modalities": { "input": ["text"] },
                        "reasoningLevels": ["medium", "max"]
                    }
                ]
            })
        );
        assert!(!settings.to_string().contains("must-not-be-imported"));
    }

    #[test]
    fn codex_json_config_default_model_precedence_and_reordering() {
        let catalog = json!({
            "modelCatalog": {
                "models": [
                    {
                        "model": "a",
                        "reasoningLevels": ["low", "medium"]
                    },
                    {
                        "model": "b",
                        "displayName": "Model B",
                        "contextWindow": 64000,
                        "reasoningLevels": ["low", "high", "max"],
                        "defaultReasoningLevel": "max"
                    }
                ]
            }
        });

        let mut pick_second = codex_request_with_json_config(&catalog);
        pick_second.model = Some("b".to_string());
        let settings: Value =
            serde_json::from_str(&build_codex_settings(&pick_second).unwrap()).unwrap();
        let config_toml = codex_config_toml(&settings);
        assert_eq!(config_toml["model"].as_str(), Some("b"));
        assert_eq!(config_toml["model_reasoning_effort"].as_str(), Some("max"));
        let models = settings["modelCatalog"]["models"].as_array().unwrap();
        assert_eq!(models[0]["model"], "b");
        assert_eq!(models[0]["displayName"], "Model B");
        assert_eq!(models[0]["contextWindow"], 64000);
        assert_eq!(models[1]["model"], "a");

        let mut extra_default = codex_request_with_json_config(&catalog);
        extra_default.model = Some("kimi-k3.1-pro".to_string());
        let settings: Value =
            serde_json::from_str(&build_codex_settings(&extra_default).unwrap()).unwrap();
        let config_toml = codex_config_toml(&settings);
        assert_eq!(config_toml["model"].as_str(), Some("kimi-k3.1-pro"));
        assert_eq!(config_toml["model_reasoning_effort"].as_str(), Some("high"));
        let models = settings["modelCatalog"]["models"].as_array().unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0], json!({ "model": "kimi-k3.1-pro" }));

        let mut empty_catalog = codex_request_with_json_config(&json!({
            "modelCatalog": { "models": [] }
        }));
        empty_catalog.model = Some("m".to_string());
        let settings: Value =
            serde_json::from_str(&build_codex_settings(&empty_catalog).unwrap()).unwrap();
        assert!(settings.get("modelCatalog").is_none());
        let config_toml = codex_config_toml(&settings);
        assert_eq!(config_toml["model"].as_str(), Some("m"));
        assert!(config_toml.get("model_reasoning_effort").is_none());
    }

    #[test]
    fn codex_json_config_wrapper_keeps_embedded_toml_and_auth_fallback() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;
        let embedded_toml = "model_provider = \"custom\"\nmodel = \"embedded-model\"\nmodel_reasoning_effort = \"low\"\n[model_providers.custom]\nbase_url = \"https://embedded.example.com\"\n";
        let config = json!({
            "auth": { "OPENAI_API_KEY": "sk-wrapper" },
            "config": embedded_toml,
            "modelCatalog": {
                "models": [
                    { "model": "other", "defaultReasoningLevel": "max" },
                    { "model": "embedded-model", "contextWindow": 32000 }
                ]
            }
        });
        let encoded = URL_SAFE_NO_PAD.encode(config.to_string());
        let request = parse_deeplink_url(&format!(
            "aitoolbox://v1/import?resource=provider&app=codex&name=Relay&config={encoded}"
        ))
        .unwrap();
        let settings: Value =
            serde_json::from_str(&build_codex_settings(&request).unwrap()).unwrap();
        assert_eq!(settings["auth"]["OPENAI_API_KEY"], "sk-wrapper");
        assert_eq!(settings["config"].as_str(), Some(embedded_toml));
        let models = settings["modelCatalog"]["models"].as_array().unwrap();
        assert_eq!(models[0]["model"], "embedded-model");
        assert_eq!(models[1]["model"], "other");
    }

    #[test]
    fn codex_plain_json_config_toml_is_converted() {
        let config = json!({
            "model_provider": "custom",
            "model": "json-model",
            "model_providers": {
                "custom": {
                    "base_url": "https://json.example.com",
                    "wire_api": "responses"
                }
            }
        });
        let request = codex_request_with_json_config(&config);
        let settings: Value =
            serde_json::from_str(&build_codex_settings(&request).unwrap()).unwrap();
        let config_toml = codex_config_toml(&settings);
        assert_eq!(config_toml["model"].as_str(), Some("json-model"));
        assert_eq!(
            config_toml["model_providers"]["custom"]["base_url"].as_str(),
            Some("https://json.example.com")
        );
    }

    #[test]
    fn codex_json_config_rejects_invalid_model_catalog() {
        for bad in [
            json!({ "modelCatalog": "invalid" }),
            json!({ "modelCatalog": {} }),
            json!({ "modelCatalog": { "models": ["glm-5.3"] } }),
            json!({ "modelCatalog": { "models": [{}] } }),
            json!({ "modelCatalog": { "models": [{ "model": "   " }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "bad\nmodel" }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "ccs-reserved/m" }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "displayName": 123 }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "displayName": "bad\nname" }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "contextWindow": 0 }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "contextWindow": -1 }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "contextWindow": "128k" }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "supportsParallelToolCalls": "yes" }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "inputModalities": "text" }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "inputModalities": [] }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "inputModalities": ["video"] }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "reasoningLevels": "low" }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "reasoningLevels": [] }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "reasoningLevels": ["turbo"] }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "reasoningLevels": ["low"], "defaultReasoningLevel": "high" }] } }),
            json!({ "modelCatalog": { "models": [{ "model": "m", "defaultReasoningLevel": "turbo" }] } }),
        ] {
            let request = codex_request_with_json_config(&bad);
            assert!(
                build_codex_settings(&request).is_err(),
                "expected rejection for {bad}"
            );
        }

        let mut bad_default = codex_request_with_json_config(&json!({
            "modelCatalog": { "models": [{ "model": "m" }] }
        }));
        bad_default.model = Some("ccs-default".to_string());
        assert!(build_codex_settings(&bad_default).is_err());
    }

    #[test]
    fn codex_generated_reasoning_effort_follows_default_model() {
        let effort = |models: Value, model: Option<&str>| {
            let mut request = codex_request_with_json_config(&json!({
                "modelCatalog": { "models": models }
            }));
            request.model = model.map(str::to_string);
            let settings: Value =
                serde_json::from_str(&build_codex_settings(&request).unwrap()).unwrap();
            codex_config_toml(&settings)["model_reasoning_effort"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let low_medium = json!({ "model": "a", "reasoningLevels": ["low", "medium"] });
        let max_by_default = json!({
            "model": "b",
            "reasoningLevels": ["low", "high", "max"],
            "defaultReasoningLevel": "max"
        });

        assert_eq!(effort(json!([max_by_default.clone()]), None), "max");
        assert_eq!(
            effort(
                json!([{ "model": "a", "defaultReasoningLevel": "low" }]),
                None
            ),
            "low"
        );
        assert_eq!(effort(json!([low_medium.clone()]), None), "medium");
        assert_eq!(
            effort(
                json!([{ "model": "a", "reasoningLevels": ["low", "high", "max"] }]),
                None
            ),
            "high"
        );
        assert_eq!(effort(json!([{ "model": "a" }]), None), "high");
        assert_eq!(
            effort(json!([low_medium, max_by_default]), Some("b")),
            "max"
        );
    }
}
