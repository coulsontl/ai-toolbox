use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

use crate::coding::config_value_host::{config_value_host_from_location, ConfigValueHost};
use crate::coding::omp_config_value;
use crate::coding::pi_config_value;
use crate::coding::runtime_location;
use crate::db::SqliteDbState;
use crate::http_client;
use crate::settings::proxy_pool::ProxySelection;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// API type for fetching models
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiType {
    /// Provider's native models endpoint
    Native,
    /// OpenAI compatible /v1/models endpoint
    OpenaiCompat,
}

/// Config value syntax a request opts into for its credential fields.
///
/// Pi and OmO Native both store `$ENV_VAR` / `${ENV_VAR}` interpolation,
/// `!command` and `$$` / `$!` escapes in a `models.json`; OMP stores only
/// `!command` / exact environment-variable names in `models.yml`. Callers that
/// opt in ask the shared discovery/connectivity commands to resolve them before
/// the value reaches an HTTP request; every other caller keeps sending raw
/// literals.
///
/// ⚠️ **OmO Native is not OMP** despite both being `oh-my-*` tools: OmO's
/// `apiKey` accepts `$ENV_VAR` interpolation (verified against the engine) while
/// OMP's does not. Sending an OmO key through `Omp` silently skips
/// interpolation and forwards the literal `$MY_KEY` as the credential.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigValueMode {
    Pi,
    Omp,
    /// OmO Native (`omo` binary / senpi engine). Same syntax as Pi, but the
    /// `!command` host follows OmO's runtime location.
    Omo,
}

/// Request parameters for fetching models from provider API
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchModelsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    pub base_url: String,
    pub api_key: Option<String>,
    pub headers: Option<serde_json::Value>,
    pub api_type: ApiType,
    pub sdk_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_value_mode: Option<ConfigValueMode>,
}

/// OpenAI compatible models list response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIModelsResponse {
    pub object: Option<String>,
    pub data: Vec<OpenAIModel>,
}

/// OpenAI model object
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    /// Human-readable label some OpenAI-compatible relays attach to a model.
    /// `display_name` is the Anthropic/Codex spelling; `displayName` is accepted
    /// from camelCase gateways.
    #[serde(alias = "displayName", skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// OpenRouter and this app's own plugin model list use `name` for the same
    /// label. It is a lower-priority fallback than `display_name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl OpenAIModel {
    /// The label to show for this model: the upstream display label when it is
    /// non-blank, otherwise the model id. Callers get one string, so an
    /// id-only response and a labelled one follow the same path.
    fn display_name_or_id(&self) -> String {
        [self.display_name.as_deref(), self.name.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|value| !value.is_empty())
            .unwrap_or(&self.id)
            .to_string()
    }
}

/// Google AI models list response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleModelsResponse {
    pub models: Vec<GoogleModel>,
}

/// Google AI model object
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleModel {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_token_limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_token_limit: Option<i64>,
}

/// Codex model catalog response: `{"models":[{"slug": "...", ...}]}`.
///
/// Zhipu GLM 的 Codex 原生 Responses 端点 `/api/v1/models` 与 Codex 官方
/// `models.json` 使用同一 schema；OpenAI `data[]` 和 Google `models[].name`
/// 都解析不到 `slug`，必须单独识别，否则整个模型列表会被拒绝。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexCatalogModelsResponse {
    pub models: Vec<CodexCatalogModel>,
}

/// Codex model catalog entry; unknown metadata fields are ignored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexCatalogModel {
    #[serde(default, alias = "id")]
    pub slug: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// Anthropic models list response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnthropicModelsResponse {
    pub data: Vec<AnthropicModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_more: Option<bool>,
}

/// Anthropic model object
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnthropicModel {
    pub id: String,
    #[serde(rename = "type")]
    pub model_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// Unified model info returned to frontend
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchedModel {
    pub id: String,
    pub name: Option<String>,
    pub owned_by: Option<String>,
    pub created: Option<i64>,
}

/// Response for fetch models command
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchModelsResponse {
    pub models: Vec<FetchedModel>,
    pub total: usize,
}

fn parse_anthropic_models_response(response_text: &str) -> Result<Vec<FetchedModel>, String> {
    match serde_json::from_str::<AnthropicModelsResponse>(response_text) {
        Ok(anthropic_response) => Ok(anthropic_response
            .data
            .into_iter()
            .map(|model| {
                let name = model
                    .display_name
                    .clone()
                    .unwrap_or_else(|| model.id.clone());
                FetchedModel {
                    id: model.id,
                    name: Some(name),
                    owned_by: Some("anthropic".to_string()),
                    created: None,
                }
            })
            .collect()),
        Err(anthropic_error) => {
            match serde_json::from_str::<OpenAIModelsResponse>(response_text) {
                Ok(openai_response) => Ok(openai_response
                    .data
                    .into_iter()
                    .map(|model| {
                        let name = model.display_name_or_id();
                        FetchedModel {
                            id: model.id,
                            name: Some(name),
                            owned_by: model.owned_by,
                            created: model.created.and_then(|value| value.as_i64()),
                        }
                    })
                    .collect()),
                Err(openai_error) => Err(format!(
                    "Failed to parse Anthropic-compatible response: Anthropic format: {}; OpenAI format: {}",
                    anthropic_error, openai_error
                )),
            }
        }
    }
}

// ============================================================================
// Connectivity Test Types
// ============================================================================

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectivityApiFormat {
    OpenaiCodexResponses,
    /// Plain OpenAI Responses (`POST /responses`) without Codex-specific URL,
    /// auth or forced streaming.
    OpenaiResponses,
    /// OpenAI Chat Completions (`POST /chat/completions`).
    OpenaiChat,
    /// Anthropic Messages (`POST /messages`).
    AnthropicMessages,
    /// Gemini Native (`POST /models/<model>:generateContent`).
    GeminiNative,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityTestRequest {
    pub npm: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_format: Option<ConnectivityApiFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    pub base_url: String,
    /// A custom-channel protocol path override. When present it replaces the
    /// protocol's default connectivity path; `{model}` expands to the probe
    /// model id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_path: Option<String>,
    pub api_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub headers: Option<Value>,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    pub model_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_value_mode: Option<ConfigValueMode>,
    /// When true, the probe carries a tiny inline test image so the upstream
    /// must actually exercise image input instead of only text. This is what
    /// lets users tell "declared vision" apart from "vision works here".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vision_probe: bool,
}

impl ConnectivityTestRequest {
    fn is_codex(&self) -> bool {
        self.api_format == Some(ConnectivityApiFormat::OpenaiCodexResponses)
    }

    fn effective_npm(&self) -> &str {
        match self.api_format {
            Some(ConnectivityApiFormat::OpenaiCodexResponses)
            | Some(ConnectivityApiFormat::OpenaiResponses) => "@ai-sdk/openai",
            Some(ConnectivityApiFormat::OpenaiChat) => "@ai-sdk/openai-compatible",
            Some(ConnectivityApiFormat::AnthropicMessages) => "@ai-sdk/anthropic",
            Some(ConnectivityApiFormat::GeminiNative) => "@ai-sdk/google",
            None => &self.npm,
        }
    }

    fn streaming(&self) -> bool {
        self.is_codex() || self.stream.unwrap_or(true)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityTestResult {
    pub model_id: String,
    pub status: String,
    /// HTTP status of the probe when a response was received. Agent CLI
    /// connectivity results surface it; other callers can ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_byte_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub request_url: String,
    pub request_headers: Value,
    pub request_body: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_body: Option<Value>,
    /// Outcome of the vision probe when one was requested: `"passed"`,
    /// `"failed"` or `"unavailable"` (no test image is defined for the wire
    /// protocol). Absent when no vision probe was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_status: Option<String>,
    /// Human-readable reason when `vision_status` is `"failed"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityTestResponse {
    pub results: Vec<ConnectivityTestResult>,
}

impl ConnectivityTestResult {
    /// Build a result, defaulting the vision fields. Callers only need to set
    /// `vision_status` / `vision_error` when a vision probe actually ran.
    #[allow(clippy::too_many_arguments)]
    fn build(
        model_id: &str,
        status: &str,
        status_code: Option<u16>,
        first_byte_ms: Option<u64>,
        total_ms: Option<u64>,
        error_message: Option<String>,
        request_url: String,
        request_headers: Value,
        request_body: Value,
        response_headers: Option<Value>,
        response_body: Option<Value>,
    ) -> Self {
        Self {
            model_id: model_id.to_string(),
            status: status.to_string(),
            status_code,
            first_byte_ms,
            total_ms,
            error_message,
            request_url,
            request_headers,
            request_body,
            response_headers,
            response_body,
            vision_status: None,
            vision_error: None,
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedProviderRequest {
    base_url: String,
    api_key: Option<String>,
}

fn normalize_optional_string(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|trimmed| !trimmed.is_empty())
        .map(str::to_string)
}

fn resolve_provider_request(
    provider_id: Option<&str>,
    base_url: &str,
    api_key: Option<&str>,
    allow_stored_credential_fallback: bool,
) -> ResolvedProviderRequest {
    let resolved_base_url = normalize_optional_string(Some(base_url))
        .or_else(|| provider_id.and_then(super::free_models::resolve_provider_api_base_url))
        .unwrap_or_default();

    let resolved_api_key = normalize_optional_string(api_key).or_else(|| {
        if allow_stored_credential_fallback {
            provider_id.and_then(super::free_models::resolve_auth_credential)
        } else {
            None
        }
    });

    ResolvedProviderRequest {
        base_url: resolved_base_url,
        api_key: resolved_api_key,
    }
}

/// Whether the shared command may fall back to a credential kept by another
/// tool when this request resolved to no API key.
///
/// OMP omits an API key whose `!command` fails or prints nothing, and a
/// configured key belongs to the OMP provider: replacing it with an entry from
/// another tool's auth store (e.g. OpenCode `auth.json`) would authenticate the
/// request with the wrong secret. Requests without a configured key keep the
/// existing provider fallback.
///
/// OmO Native gets the same treatment: its credentials live in its own
/// `auth.json` (which the page passes through), so a same-named provider in
/// OpenCode's store must not silently stand in for a missing OmO key.
fn stored_credential_fallback_allowed(
    config_value_mode: Option<ConfigValueMode>,
    configured_api_key: Option<&str>,
) -> bool {
    let has_configured_key = configured_api_key.is_some_and(|key| !key.trim().is_empty());
    match config_value_mode {
        Some(ConfigValueMode::Omp | ConfigValueMode::Omo) => !has_configured_key,
        _ => true,
    }
}

/// Build models endpoint URL based on API type and SDK type
fn normalize_google_models_base_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let last_segment = base.rsplit('/').next().unwrap_or(base);

    if matches!(last_segment, "v1" | "v1alpha" | "v1beta") {
        base.to_string()
    } else {
        format!("{}/v1beta", base)
    }
}

fn build_models_url(
    base_url: &str,
    api_type: &ApiType,
    sdk_type: Option<&str>,
    api_key: Option<&str>,
) -> String {
    let base = base_url.trim_end_matches('/');

    match api_type {
        ApiType::OpenaiCompat => {
            format!("{}/models", base)
        }
        ApiType::Native => match sdk_type {
            Some("@ai-sdk/google") => {
                let base = normalize_google_models_base_url(base);
                let models_url = format!("{}/models", base);
                if let Some(key) = api_key {
                    if !key.is_empty() {
                        return format!("{}?key={}", models_url, key);
                    }
                }
                models_url
            }
            _ => {
                format!("{}/models", base)
            }
        },
    }
}

// ============================================================================
// Provider config value syntax
// ============================================================================

/// Environment a config value belongs to.
///
/// Pi and OMP resolve `!command` inside their own runtime, so a WSL Direct root
/// has to be resolved inside that distribution instead of against the desktop
/// process environment.
async fn config_value_host(
    state: &SqliteDbState,
    mode: ConfigValueMode,
) -> Result<ConfigValueHost, String> {
    let location = match mode {
        ConfigValueMode::Pi => runtime_location::get_pi_runtime_location_async(state).await?,
        ConfigValueMode::Omp => {
            runtime_location::get_oh_my_pi_runtime_location_async(state).await?
        }
        ConfigValueMode::Omo => {
            runtime_location::get_omo_native_runtime_location_async(state).await?
        }
    };
    Ok(config_value_host_from_location(&location))
}

/// Whether the mode resolves credential values in the tool's own runtime.
fn resolves_config_values(config_value_mode: Option<ConfigValueMode>) -> bool {
    matches!(
        config_value_mode,
        Some(ConfigValueMode::Pi | ConfigValueMode::Omp | ConfigValueMode::Omo)
    )
}

/// Resolve the credential fields a caller passed through.
///
/// Only callers that opt into a `ConfigValueMode` are touched, so every other
/// tool keeps forwarding its provider-owned strings untouched. Pi reports an
/// unresolvable value as an error; OMP omits it, the way its own runtime does.
async fn resolve_credentials(
    state: &SqliteDbState,
    provider_id: Option<&str>,
    api_key: Option<&str>,
    headers: Option<&Value>,
    config_value_mode: Option<ConfigValueMode>,
) -> Result<(Option<String>, Option<Value>), String> {
    let Some(mode) = config_value_mode else {
        return Ok((api_key.map(str::to_string), headers.cloned()));
    };

    // Nothing to resolve: skip the runtime location lookup (and do not fail the
    // request on an unrelated lookup error) when no credential field needs
    // resolution.
    if !has_config_values(api_key, headers) {
        return Ok((None, headers.cloned()));
    }

    let host = config_value_host(state, mode).await?;
    let provider_label = provider_id.unwrap_or(match mode {
        ConfigValueMode::Pi => "pi",
        ConfigValueMode::Omp => "omp",
        ConfigValueMode::Omo => "omo",
    });

    match mode {
        // OmO Native's `models.json` follows the same config-value syntax as Pi
        // (`$ENV_VAR` / `${ENV_VAR}` / `!command` / `$$` / `$!`), so it reuses
        // that resolver — only the `!command` host differs.
        ConfigValueMode::Pi | ConfigValueMode::Omo => {
            let resolved_api_key = match api_key {
                Some(raw_api_key) => {
                    let label = format!("API key for provider \"{provider_label}\"");
                    Some(pi_config_value::resolve_config_value(raw_api_key, &label, &host).await?)
                }
                None => None,
            };

            let resolved_headers = match headers {
                Some(Value::Object(header_map)) => Some(Value::Object(
                    pi_config_value::resolve_header_values(header_map, provider_label, &host)
                        .await?,
                )),
                other => other.cloned(),
            };

            Ok((resolved_api_key, resolved_headers))
        }
        ConfigValueMode::Omp => {
            let resolved_api_key = match api_key {
                Some(raw_api_key) => {
                    omp_config_value::resolve_config_value(raw_api_key, &host).await
                }
                None => None,
            };

            let resolved_headers = match headers {
                Some(Value::Object(header_map)) => Some(Value::Object(
                    omp_config_value::resolve_header_values(header_map, &host).await,
                )),
                other => other.cloned(),
            };

            Ok((resolved_api_key, resolved_headers))
        }
    }
}

/// Whether a request carries any value that may need resolving.
///
/// An empty header object and a blank API key are both common (the modal always
/// sends the provider header map, and the pages send an empty string when a
/// provider has no credential), so neither may trigger a runtime location lookup
/// on its own.
fn has_config_values(api_key: Option<&str>, headers: Option<&Value>) -> bool {
    let has_header_values = match headers {
        Some(Value::Object(header_map)) => !header_map.is_empty(),
        Some(_) => true,
        None => false,
    };
    let has_api_key = api_key.is_some_and(|key| !key.trim().is_empty());
    has_api_key || has_header_values
}

/// Append a resolved Google API key to a model-discovery URL.
///
/// Google native auth travels in the query string rather than an Authorization
/// header, and a Pi caller cannot embed a runtime-resolved key into the URL the
/// modal displays, so the resolved key is added here.
fn append_google_native_key(url: String, api_key: Option<&str>) -> String {
    let Some(api_key) = api_key.filter(|key| !key.is_empty()) else {
        return url;
    };
    if url.contains("key=") {
        return url;
    }
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}key={api_key}")
}

/// Fetch models list from provider API
#[ai_toolbox_rpc_macros::command]
pub async fn fetch_provider_models(
    state: crate::host::State<'_, SqliteDbState>,
    request: FetchModelsRequest,
) -> Result<FetchModelsResponse, String> {
    fetch_provider_models_with_db(state.inner(), request).await
}

/// Shared body of [`fetch_provider_models`], also reused by custom channels.
///
/// Kept separate from the Tauri command so callers that already hold a
/// [`SqliteDbState`] (or are not Tauri commands at all) can discover models
/// through the exact same auth/proxy/parsing path.
pub(crate) async fn fetch_provider_models_with_db(
    state: &SqliteDbState,
    request: FetchModelsRequest,
) -> Result<FetchModelsResponse, String> {
    fetch_provider_models_with_db_and_header_transform(state, request, None).await
}

/// Same discovery path as [`fetch_provider_models_with_db`], with an optional
/// hook that rewrites the request headers right before they are sent.
///
/// Custom channels use it to run every header override operation
/// (`set`/`delete`/`rename`/`copy`) against the defaults plus the caller's
/// headers, so discovery sees exactly what inference would see and never
/// sends duplicate (case-variant) auth headers.
pub(crate) async fn fetch_provider_models_with_db_and_header_transform(
    state: &SqliteDbState,
    request: FetchModelsRequest,
    header_transform: Option<&(dyn Fn(&mut Vec<(String, String)>) + Sync)>,
) -> Result<FetchModelsResponse, String> {
    fetch_provider_models_with_db_and_header_transform_and_proxy(
        state,
        request,
        header_transform,
        None,
    )
    .await
}

/// Same discovery path as [`fetch_provider_models_with_db_and_header_transform`],
/// honoring a channel-level proxy selection override.
pub(crate) async fn fetch_provider_models_with_db_and_header_transform_and_proxy(
    state: &SqliteDbState,
    request: FetchModelsRequest,
    header_transform: Option<&(dyn Fn(&mut Vec<(String, String)>) + Sync)>,
    proxy_selection: Option<&ProxySelection>,
) -> Result<FetchModelsResponse, String> {
    // Pi / OMP credentials are resolved in that tool's own runtime, so they are
    // resolved before the provider fallback to keep another tool's stored
    // credential out of the config value syntax.
    let (api_key, headers) = resolve_credentials(
        state,
        request.provider_id.as_deref(),
        request.api_key.as_deref(),
        request.headers.as_ref(),
        request.config_value_mode,
    )
    .await?;

    let resolved_request = resolve_provider_request(
        request.provider_id.as_deref(),
        &request.base_url,
        api_key.as_deref(),
        stored_credential_fallback_allowed(request.config_value_mode, request.api_key.as_deref()),
    );

    // Determine if this is Google Native (no Authorization header, key in URL)
    let is_google_native = matches!(request.api_type, ApiType::Native)
        && matches!(request.sdk_type.as_deref(), Some("@ai-sdk/google"));

    // Create HTTP client with timeout and proxy support
    let client =
        http_client::client_with_proxy_selection(state, proxy_selection, 30, false).await?;

    // Build request URL based on API type and SDK type
    // Use custom_url if provided, otherwise calculate it
    let url = if let Some(custom) = &request.custom_url {
        if !custom.trim().is_empty() {
            custom.trim().to_string()
        } else {
            if resolved_request.base_url.is_empty() {
                return Err("Missing base URL".to_string());
            }
            build_models_url(
                &resolved_request.base_url,
                &request.api_type,
                request.sdk_type.as_deref(),
                resolved_request.api_key.as_deref(),
            )
        }
    } else {
        if resolved_request.base_url.is_empty() {
            return Err("Missing base URL".to_string());
        }
        build_models_url(
            &resolved_request.base_url,
            &request.api_type,
            request.sdk_type.as_deref(),
            resolved_request.api_key.as_deref(),
        )
    };

    // A Pi / OMP caller cannot bake a runtime-resolved key into the discovery
    // URL, so query-parameter auth is completed here instead.
    let url = if resolves_config_values(request.config_value_mode) && is_google_native {
        append_google_native_key(url, resolved_request.api_key.as_deref())
    } else {
        url
    };

    // Build the header list once so callers can rewrite it as a whole (custom
    // channels run their ordered overrides here) before it reaches the client.
    let mut header_pairs: Vec<(String, String)> = Vec::new();
    match request.sdk_type.as_deref() {
        Some("@ai-sdk/google") if is_google_native => {
            // Google Native: API key is in URL, no Authorization header
        }
        Some("@ai-sdk/anthropic") if matches!(request.api_type, ApiType::Native) => {
            // Anthropic Native: keep the standard Authorization Bearer header so
            // proxies that only forward Authorization keep working. Anthropic-compatible
            // gateways such as New API accept Bearer and return either the Anthropic or
            // the OpenAI model-list schema, both handled by parse_anthropic_models_response.
            if let Some(api_key) = &resolved_request.api_key {
                if !api_key.is_empty() {
                    header_pairs.push(("Authorization".to_string(), format!("Bearer {}", api_key)));
                    header_pairs.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
                }
            }
        }
        _ => {
            // OpenAI Compatible or others: use Bearer token
            if let Some(api_key) = &resolved_request.api_key {
                if !api_key.is_empty() {
                    header_pairs.push(("Authorization".to_string(), format!("Bearer {}", api_key)));
                }
            }
        }
    }

    if let Some(resolved_headers) = &headers {
        if let Some(obj) = resolved_headers.as_object() {
            for (key, value) in obj {
                if let Some(v) = value.as_str() {
                    header_pairs.push((key.clone(), v.to_string()));
                }
            }
        }
    }

    if let Some(transform) = header_transform {
        transform(&mut header_pairs);
    }

    let header_map = header_map_from_pairs(&header_pairs);

    // Send request
    let response = client
        .get(&url)
        .headers(header_map.clone())
        .send()
        .await
        .map_err(|e| format!("Request failed: {}", e))?;

    // Check response status
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!("API error: {} - {}", status, body));
    }

    // Read the first page as text so the model list and any pagination cursor
    // come from the same body. The first request itself stays untouched, so
    // providers that never paginate behave exactly as before.
    let response_text = response
        .text()
        .await
        .map_err(|e| format!("Failed to read response: {}", e))?;
    let first_page = parse_models_page(
        &response_text,
        &request.api_type,
        request.sdk_type.as_deref(),
    )?;
    let mut models = first_page.models;

    if let Some(cursor) = first_page.next_cursor {
        append_remaining_model_pages(
            &client,
            &url,
            &header_map,
            cursor,
            &mut models,
            &request.api_type,
            request.sdk_type.as_deref(),
        )
        .await;
    }

    let total = models.len();

    Ok(FetchModelsResponse { models, total })
}

/// Parse the model-list schemas accepted for OpenAI-compatible discovery.
///
/// Order matters: OpenAI `data[]` first, then Google `models[].name`, then the
/// Codex catalog schema (`models[].slug`) used by Codex-native endpoints such
/// as Zhipu GLM `/api/v1`. A response that matches none of them keeps the
/// original diagnostic text so users can see the raw payload.
fn parse_generic_models_response(response_text: &str) -> Result<Vec<FetchedModel>, String> {
    if let Ok(openai_response) = serde_json::from_str::<OpenAIModelsResponse>(response_text) {
        return Ok(openai_response
            .data
            .into_iter()
            .map(|model| {
                let name = model.display_name_or_id();
                FetchedModel {
                    id: model.id,
                    name: Some(name),
                    owned_by: model.owned_by,
                    created: model.created.and_then(|value| value.as_i64()),
                }
            })
            .collect());
    }
    if let Ok(google_response) = serde_json::from_str::<GoogleModelsResponse>(response_text) {
        return Ok(google_response
            .models
            .into_iter()
            .map(|m| {
                let id = m
                    .name
                    .strip_prefix("models/")
                    .unwrap_or(&m.name)
                    .to_string();
                FetchedModel {
                    id: id.clone(),
                    name: m.display_name.or(Some(id)),
                    owned_by: None,
                    created: None,
                }
            })
            .collect());
    }
    if let Ok(codex_response) = serde_json::from_str::<CodexCatalogModelsResponse>(response_text) {
        return Ok(codex_response
            .models
            .into_iter()
            .filter_map(|m| {
                let id = m.slug.trim().to_string();
                if id.is_empty() {
                    return None;
                }
                let name = m
                    .display_name
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| id.clone());
                Some(FetchedModel {
                    id,
                    name: Some(name),
                    owned_by: None,
                    created: None,
                })
            })
            .collect());
    }
    Err(format!(
        "Failed to parse models response. Response was: {}",
        response_text
    ))
}

// ============================================================================
// Model list pagination
// ============================================================================

/// Time budget for every request after the first page, combined.
const MODELS_PAGING_TIMEOUT_SECS: u64 = 15;
/// Hard cap on extra pages so an upstream that always reports `has_more`
/// cannot keep discovery running forever.
const MODELS_PAGING_MAX_EXTRA_PAGES: usize = 20;
/// Per-page limits tried in order on later pages: Anthropic accepts up to
/// 1000, some providers reject anything above 100 with 400/422, and the last
/// step omits `limit` so the provider falls back to its own default.
const MODELS_PAGE_LIMITS: &[Option<u32>] = &[Some(1000), Some(100), None];

/// One parsed model-list page plus the cursor for the next page.
struct ModelsPage {
    models: Vec<FetchedModel>,
    next_cursor: Option<String>,
}

/// Parse a model-list response body and extract an optional next-page cursor.
fn parse_models_page(
    response_text: &str,
    api_type: &ApiType,
    sdk_type: Option<&str>,
) -> Result<ModelsPage, String> {
    let models: Vec<FetchedModel> = match (api_type, sdk_type) {
        (ApiType::Native, Some("@ai-sdk/google")) => {
            // Parse Google AI response format
            let google_response: GoogleModelsResponse = serde_json::from_str(response_text)
                .map_err(|e| format!("Failed to parse Google response: {}", e))?;

            google_response
                .models
                .into_iter()
                .map(|m| {
                    // Google model name format: "models/gemini-1.5-pro"
                    // Extract the model ID part after "models/"
                    let id = m
                        .name
                        .strip_prefix("models/")
                        .unwrap_or(&m.name)
                        .to_string();
                    FetchedModel {
                        id: id.clone(),
                        name: m.display_name.or(Some(id)),
                        owned_by: Some("google".to_string()),
                        created: None,
                    }
                })
                .collect()
        }
        (ApiType::Native, Some("@ai-sdk/anthropic")) => {
            // Anthropic-compatible gateways may expose either the Anthropic model
            // list schema or the OpenAI-compatible schema. Accept both so
            // authentication and schema quirks do not make discovery fail when
            // inference itself is compatible.
            parse_anthropic_models_response(response_text)?
        }
        _ => parse_generic_models_response(response_text)?,
    };

    let next_cursor = serde_json::from_str::<Value>(response_text)
        .ok()
        .and_then(|value| next_page_cursor_from_value(&value));
    Ok(ModelsPage {
        models,
        next_cursor,
    })
}

/// Extract the next-page cursor from a raw model-list response.
///
/// Anthropic-style endpoints return `{"has_more": true, "last_id": "..."}` and
/// expect `after_id=<last_id>` on the next request. OpenAI-compatible/generic
/// responses use the same pair, or return `next_page_token` instead; both are
/// fed through the same `after_id` query parameter. `has_more: false` always
/// ends pagination.
fn next_page_cursor_from_value(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    let has_more = object.get("has_more").and_then(Value::as_bool);
    if has_more == Some(false) {
        return None;
    }
    if has_more == Some(true) {
        if let Some(last_id) = object
            .get("last_id")
            .and_then(Value::as_str)
            .filter(|last_id| !last_id.is_empty())
        {
            return Some(last_id.to_string());
        }
    }
    object
        .get("next_page_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

/// Add `after_id` / `limit` to the model-list URL while keeping any existing
/// query parameters (for example `?type=chat` or a Google `key=`).
fn build_models_page_url(
    url: &str,
    after_id: &str,
    limit: Option<u32>,
) -> Result<url::Url, url::ParseError> {
    let mut page_url = url::Url::parse(url)?;
    let kept: Vec<(String, String)> = page_url
        .query_pairs()
        .into_owned()
        .filter(|(key, _)| key != "after_id" && key != "limit")
        .collect();
    {
        let mut query = page_url.query_pairs_mut();
        query.clear().extend_pairs(kept);
        query.append_pair("after_id", after_id);
        if let Some(limit) = limit {
            query.append_pair("limit", &limit.to_string());
        }
    }
    Ok(page_url)
}

enum ModelPageFetchError {
    /// 400 / 422: most likely the provider rejects this `limit`, so a smaller
    /// limit is worth trying.
    RejectedLimit(reqwest::StatusCode),
    Failed(String),
}

async fn fetch_model_page(
    client: &reqwest::Client,
    url: &str,
    header_map: &HeaderMap,
    after_id: &str,
    limit: Option<u32>,
    timeout: Duration,
    api_type: &ApiType,
    sdk_type: Option<&str>,
) -> Result<ModelsPage, ModelPageFetchError> {
    let page_url = build_models_page_url(url, after_id, limit)
        .map_err(|e| ModelPageFetchError::Failed(format!("invalid models URL: {}", e)))?;
    let response = client
        .get(page_url)
        .headers(header_map.clone())
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| ModelPageFetchError::Failed(format!("request failed: {}", e)))?;
    let status = response.status();
    if !status.is_success() {
        return Err(match status {
            reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNPROCESSABLE_ENTITY => {
                ModelPageFetchError::RejectedLimit(status)
            }
            _ => ModelPageFetchError::Failed(format!("HTTP {}", status)),
        });
    }
    let response_text = response
        .text()
        .await
        .map_err(|e| ModelPageFetchError::Failed(format!("failed to read response: {}", e)))?;
    parse_models_page(&response_text, api_type, sdk_type)
        .map_err(ModelPageFetchError::Failed)
}

/// Fetch and merge the pages after the first one.
///
/// Later-page failures keep everything already collected: a partial model list
/// is more useful than failing the whole discovery. Paging stops when the
/// provider reports no next page, a page adds no new model id, the extra-page
/// cap is reached, or the time budget runs out.
async fn append_remaining_model_pages(
    client: &reqwest::Client,
    url: &str,
    header_map: &HeaderMap,
    mut cursor: String,
    models: &mut Vec<FetchedModel>,
    api_type: &ApiType,
    sdk_type: Option<&str>,
) {
    let deadline = Instant::now() + Duration::from_secs(MODELS_PAGING_TIMEOUT_SECS);
    let mut seen: HashSet<String> = models.iter().map(|model| model.id.clone()).collect();
    let mut limits = MODELS_PAGE_LIMITS.iter().copied();
    let mut limit = limits.next().flatten();

    for _ in 0..MODELS_PAGING_MAX_EXTRA_PAGES {
        let page = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                warn_incomplete_models(url, "paging timed out");
                return;
            }
            match fetch_model_page(
                client, url, header_map, &cursor, limit, remaining, api_type, sdk_type,
            )
            .await
            {
                Ok(page) => break page,
                Err(ModelPageFetchError::RejectedLimit(status)) => {
                    if let Some(smaller_limit) = limits.next() {
                        limit = smaller_limit;
                        continue;
                    }
                    warn_incomplete_models(url, &format!("HTTP {}", status));
                    return;
                }
                Err(ModelPageFetchError::Failed(reason)) => {
                    warn_incomplete_models(url, &reason);
                    return;
                }
            }
        };

        let next_cursor = page.next_cursor;
        let before = models.len();
        models.extend(
            page.models
                .into_iter()
                .filter(|model| seen.insert(model.id.clone())),
        );
        match next_cursor {
            None => return,
            // An upstream that ignores `after_id` keeps returning the same
            // page; without new model ids there is nothing left to collect.
            Some(_) if models.len() == before => {
                warn_incomplete_models(url, "page returned no new models");
                return;
            }
            Some(next) => cursor = next,
        }
    }
    warn_incomplete_models(url, "too many pages");
}

fn warn_incomplete_models(url: &str, reason: &str) {
    // Drop the query string before logging: a custom model-list URL may carry
    // credentials (Google native appends `?key=...`).
    let log_url = url.split('?').next().unwrap_or(url);
    log::warn!(
        "[ModelFetch] Model list from {} may be incomplete: {}",
        log_url,
        reason.chars().take(200).collect::<String>()
    );
}

// ============================================================================
// Connectivity Test Command
// ============================================================================

/// Build a `HeaderMap` from an ordered header list. Invalid names/values are
/// skipped instead of panicking, matching the gateway's header injector.
fn header_map_from_pairs(headers: &[(String, String)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            map.append(name, value);
        }
    }
    map
}

fn headers_to_value(headers: &BTreeMap<String, String>) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in headers {
        map.insert(key.clone(), Value::String(value.clone()));
    }
    Value::Object(map)
}

fn header_value_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(v) => Some(v.clone()),
        Value::Number(v) => Some(v.to_string()),
        Value::Bool(v) => Some(v.to_string()),
        Value::Null => None,
        _ => Some(value.to_string()),
    }
}

fn wrap_json_object(value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        other => json!({ "value": other }),
    }
}

fn parse_json_or_wrap(text: &str) -> Value {
    if text.trim().is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(text) {
        Ok(value) => wrap_json_object(value),
        Err(_) => json!({ "raw": text }),
    }
}

fn parse_stream_response(text: &str) -> Value {
    let mut items: Vec<Value> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(payload) = trimmed.strip_prefix("data:") {
            let payload = payload.trim();
            if payload == "[DONE]" {
                continue;
            }
            match serde_json::from_str::<Value>(payload) {
                Ok(value) => items.push(wrap_json_object(value)),
                Err(_) => items.push(json!({ "raw": payload })),
            }
        } else {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(value) => items.push(wrap_json_object(value)),
                Err(_) => items.push(json!({ "raw": trimmed })),
            }
        }
    }
    if items.is_empty() {
        items.push(json!({ "raw": text }));
    }
    Value::Array(items)
}

fn generate_anthropic_user_id() -> String {
    let user_hex = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let session_id = Uuid::new_v4();
    format!("user_{}_account__session_{}", user_hex, session_id)
}

fn ensure_anthropic_metadata(body: &mut Value, user_id: &str) {
    match body.get_mut("metadata") {
        Some(Value::Object(map)) => {
            if !map.contains_key("user_id") {
                map.insert("user_id".to_string(), Value::String(user_id.to_string()));
            }
        }
        _ => {
            body["metadata"] = json!({ "user_id": user_id });
        }
    }
}

pub(crate) fn build_connectivity_url(
    npm: &str,
    base_url: &str,
    model_id: &str,
    api_key: Option<&str>,
    stream: bool,
    custom_path: Option<&str>,
) -> String {
    // A custom channel may pin an exact request path. It replaces the
    // protocol's default path; the base URL still supplies scheme/host and any
    // unversioned prefix. Google keeps its query-key compatibility.
    if let Some(path) = custom_path.map(str::trim).filter(|path| !path.is_empty()) {
        let path = path.replace("{model}", model_id);
        let url = join_connectivity_url(base_url, &path);
        return if npm == "@ai-sdk/google" {
            append_gemini_query_key(url, api_key)
        } else {
            url
        };
    }

    let base = base_url.trim_end_matches('/');
    match npm {
        "@ai-sdk/openai" => format!("{}/responses", base),
        "@ai-sdk/google" => {
            let normalized_model = model_id.strip_prefix("models/").unwrap_or(model_id);
            let action = if stream {
                "streamGenerateContent"
            } else {
                "generateContent"
            };
            let url = format!("{}/models/{}:{}", base, normalized_model, action);
            append_gemini_query_key(url, api_key)
        }
        "@ai-sdk/anthropic" => format!("{}/messages", base),
        "@ai-sdk/openai-compatible" => format!("{}/chat/completions", base),
        _ => format!("{}/chat/completions", base),
    }
}

fn append_gemini_query_key(url: String, api_key: Option<&str>) -> String {
    let Some(key) = api_key.filter(|key| !key.is_empty()) else {
        return url;
    };
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}key={key}")
}

/// Whether a base URL's path ends in an API version token such as `v1`, `v2`
/// or `v4` (case-insensitive `v` followed by one or more ASCII digits).
///
/// Only the URL path is inspected: a bare host such as `http://v2` has no
/// path and is not treated as a version segment.
fn has_trailing_api_version_segment(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    let base_path = url.path().trim_end_matches('/');
    let last_segment = base_path.rsplit('/').next().unwrap_or_default();
    let mut chars = last_segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, 'v' | 'V') {
        return false;
    }
    let digits = chars.as_str();
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Join a configured endpoint path to a base URL, dropping a duplicated
/// version segment exactly like the gateway's `build_target_url` does.
fn join_connectivity_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let mut path = path.trim();
    if has_trailing_api_version_segment(base) && (path == "/v1" || path.starts_with("/v1/")) {
        path = path.strip_prefix("/v1").unwrap_or(path);
    } else if base.ends_with("/v1beta") || base.ends_with("/v1alpha") {
        for version in ["/v1beta", "/v1alpha", "/v1"] {
            if path == version {
                path = "";
                break;
            }
            if let Some(rest) = path.strip_prefix(version) {
                if rest.starts_with('/') {
                    path = rest;
                    break;
                }
            }
        }
    }
    format!("{base}{path}")
}

fn merge_json(base: &mut Value, overrides: &Value) {
    match (base, overrides) {
        (Value::Object(base_map), Value::Object(override_map)) => {
            for (key, override_value) in override_map {
                match base_map.get_mut(key) {
                    Some(base_value) => merge_json(base_value, override_value),
                    None => {
                        base_map.insert(key.clone(), override_value.clone());
                    }
                }
            }
        }
        (base_value, override_value) => {
            *base_value = override_value.clone();
        }
    }
}

pub(crate) fn build_default_body(
    request: &ConnectivityTestRequest,
    model_id: &str,
    anthropic_user_id: Option<&str>,
) -> Value {
    let stream_enabled = request.streaming();
    match request.effective_npm() {
        "@ai-sdk/google" => {
            let mut generation_config = serde_json::Map::new();
            if let Some(temperature) = request.temperature {
                generation_config.insert("temperature".to_string(), json!(temperature));
            }
            if let Some(max_output_tokens) = request.max_output_tokens {
                generation_config.insert("maxOutputTokens".to_string(), json!(max_output_tokens));
            }

            json!({
                "contents": [
                    {
                        "role": "user",
                        "parts": [
                            { "text": request.prompt }
                        ]
                    }
                ],
                "generationConfig": Value::Object(generation_config)
            })
        }
        "@ai-sdk/anthropic" => {
            let max_tokens = request.max_tokens.unwrap_or(32000);
            let mut body = json!({
                "model": model_id,
                "max_tokens": max_tokens,
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            { "text": request.prompt, "type": "text" }
                        ]
                    }
                ],
                "metadata": {
                    "user_id": anthropic_user_id.unwrap_or("opencode_connectivity_test")
                },
                "stream": stream_enabled,
                "system": [
                    {
                        "text": "You are Claude Code, Anthropic's official CLI for Claude.",
                        "type": "text"
                    },
                    {
                        "text": "Reply must be made according to the user's requirements.",
                        "type": "text"
                    }
                ],
                "tools": []
            });
            if let Some(temperature) = request.temperature {
                body["temperature"] = json!(temperature);
            }
            body
        }
        "@ai-sdk/openai" => {
            let mut body = json!({
                "model": model_id,
                "input": [
                    {
                        "type": "message",
                        "role": "developer",
                        "content": [
                            {
                                "type": "input_text",
                                "text": "You are OpenCode, the best coding agent on the planet."
                            }
                        ]
                    },
                    {
                        "type": "message",
                        "role": "user",
                        "content": [
                            {
                                "type": "input_text",
                                "text": request.prompt
                            }
                        ]
                    }
                ],
                "stream": stream_enabled,
            });
            if let Some(reasoning_effort) = request.reasoning_effort.as_deref() {
                if !reasoning_effort.trim().is_empty() {
                    body["reasoning"] = json!({
                        "effort": reasoning_effort.trim()
                    });
                }
            }
            if let Some(temperature) = request.temperature {
                body["temperature"] = json!(temperature);
            }
            if let Some(max_tokens) = request.max_tokens {
                body["max_output_tokens"] = json!(max_tokens);
            }
            body
        }
        _ => {
            let mut body = json!({
                "model": model_id,
                "messages": [
                    { "role": "user", "content": request.prompt }
                ],
            });
            if let Some(temperature) = request.temperature {
                body["temperature"] = json!(temperature);
            }
            if let Some(max_tokens) = request.max_tokens {
                body["max_tokens"] = json!(max_tokens);
            }
            body["stream"] = json!(stream_enabled);
            body
        }
    }
}

fn build_codex_connectivity_url(base_url: &str) -> String {
    let append_path = |path: &str| {
        let path = path.trim_end_matches('/');
        if path.ends_with("/codex/responses") {
            path.to_string()
        } else if path.ends_with("/codex") {
            format!("{path}/responses")
        } else {
            format!("{path}/codex/responses")
        }
    };
    match reqwest::Url::parse(base_url) {
        Ok(mut url) => {
            url.set_path(&append_path(url.path()));
            url.to_string()
        }
        Err(_) => append_path(base_url),
    }
}

fn codex_account_id(api_key: &str) -> Option<String> {
    use base64::Engine;
    let payload = api_key.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    claims
        .get("https://api.openai.com/auth")?
        .get("chatgpt_account_id")?
        .as_str()
        .map(str::to_string)
}

fn codex_stream_error(text: &str) -> Option<String> {
    let normalized = text.replace("\r\n", "\n");
    let events: Vec<Value> = normalized
        .split_inclusive("\n\n")
        .filter(|frame| frame.ends_with("\n\n"))
        .filter_map(|frame| {
            let data = frame
                .lines()
                .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
                .collect::<Vec<_>>()
                .join("\n");
            serde_json::from_str(&data).ok()
        })
        .collect();
    for event in &events {
        if matches!(
            event.get("type").and_then(Value::as_str),
            Some("error" | "response.failed" | "response.incomplete")
        ) || event.get("error").is_some_and(|error| !error.is_null())
            || matches!(
                event.pointer("/response/status").and_then(Value::as_str),
                Some("failed" | "incomplete")
            )
        {
            return Some(
                event
                    .pointer("/error/message")
                    .or_else(|| event.pointer("/response/error/message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Codex Responses stream failed")
                    .to_string(),
            );
        }
    }
    if events
        .iter()
        .any(|event| event.get("type").and_then(Value::as_str) == Some("response.completed"))
    {
        None
    } else {
        Some("Codex Responses stream ended without response.completed".to_string())
    }
}

fn enforce_prompt_and_model(npm: &str, body: &mut Value, model_id: &str, prompt: &str) {
    match npm {
        "@ai-sdk/google" => {
            body["contents"] = json!([
                {
                    "role": "user",
                    "parts": [
                        { "text": prompt }
                    ]
                }
            ]);
        }
        "@ai-sdk/anthropic" => {
            body["model"] = json!(model_id);
            body["messages"] = json!([
                {
                    "role": "user",
                    "content": [
                        { "text": prompt, "type": "text" }
                    ]
                }
            ]);
        }
        "@ai-sdk/openai" => {
            body["model"] = json!(model_id);
            body["input"] = json!([
                {
                    "type": "message",
                    "role": "developer",
                    "content": [
                        {
                            "type": "input_text",
                            "text": "You are OpenCode, the best coding agent on the planet."
                        }
                    ]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [
                        {
                            "type": "input_text",
                            "text": prompt
                        }
                    ]
                }
            ]);
        }
        "@ai-sdk/openai-compatible" => {
            body["model"] = json!(model_id);
            body["messages"] = json!([
                { "role": "user", "content": prompt }
            ]);
        }
        _ => {
            body["model"] = json!(model_id);
            body["messages"] = json!([
                { "role": "user", "content": prompt }
            ]);
        }
    }
}

/// A 1x1 transparent PNG. Small enough to stay negligible in the request body
/// yet a valid image for every supported wire protocol.
pub(crate) const VISION_PROBE_IMAGE_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// Marker the probe asks the model to read off the test image. The response is
/// only accepted as proof of vision when it echoes this token, because a
/// text-only model may still return HTTP 200 while ignoring the image.
pub(crate) const VISION_PROBE_EXPECTED_TOKEN: &str = "OK";

/// Whether a probe response proves the model actually read the image.
///
/// The prompt demands "exactly `OK` and nothing else", so the reply must *be*
/// the token rather than merely contain it: a substring match would also accept
/// a text-only model that only says `OK, I'll help` or `I cannot see it, sorry`,
/// which is the false green the probe exists to prevent. Surrounding quotes,
/// backticks and trailing punctuation are stripped first because models
/// routinely decorate a one-word answer (`OK.`, `` `OK` ``, `**OK**`).
pub(crate) fn vision_probe_confirmed(text: &str) -> bool {
    text.trim()
        .trim_matches(|character: char| {
            character.is_whitespace()
                || matches!(
                    character,
                    '`' | '"'
                        | '\''
                        | '*'
                        | '.'
                        | '!'
                        | ':'
                        | '。'
                        | '！'
                        | '：'
                        | '“'
                        | '”'
                        | '‘'
                        | '’'
                )
        })
        .eq_ignore_ascii_case(VISION_PROBE_EXPECTED_TOKEN)
}

/// Whether a vision probe can be expressed on this wire protocol.
pub(crate) fn supports_vision_probe(npm: &str) -> bool {
    matches!(
        npm,
        "@ai-sdk/google" | "@ai-sdk/anthropic" | "@ai-sdk/openai" | "@ai-sdk/openai-compatible"
    )
}

fn vision_probe_instruction(base_prompt: &str) -> String {
    format!(
        "{base_prompt}\n\nThe message also contains a 1x1 image. If you can actually see images, reply with exactly `{VISION_PROBE_EXPECTED_TOKEN}` and nothing else. If you cannot process images, reply `NO_IMAGE`.",
        VISION_PROBE_EXPECTED_TOKEN = VISION_PROBE_EXPECTED_TOKEN
    )
}

/// Inject a tiny image block into the probe body. `npm` follows the effective
/// (Codex -> openai) SDK so a Codex Responses probe uses `input_image`.
fn inject_vision_probe_image(npm: &str, body: &mut Value) {
    let data_url = format!("data:image/png;base64,{VISION_PROBE_IMAGE_BASE64}");
    match npm {
        "@ai-sdk/google" => {
            if let Some(parts) = body
                .pointer_mut("/contents/0/parts")
                .and_then(Value::as_array_mut)
            {
                parts.push(json!({
                    "inlineData": {
                        "mimeType": "image/png",
                        "data": VISION_PROBE_IMAGE_BASE64,
                    }
                }));
            }
        }
        "@ai-sdk/anthropic" => {
            if let Some(content) = body
                .pointer_mut("/messages/0/content")
                .and_then(Value::as_array_mut)
            {
                content.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": VISION_PROBE_IMAGE_BASE64,
                    }
                }));
            }
        }
        "@ai-sdk/openai" => {
            if let Some(content) = body
                .pointer_mut("/input/1/content")
                .and_then(Value::as_array_mut)
            {
                content.push(json!({
                    "type": "input_image",
                    "image_url": data_url,
                }));
            }
        }
        _ => {
            // OpenAI Chat carries the prompt as a plain string. Convert it to the
            // richer part array in place (or append to an existing array) so the
            // probe image rides along without dropping the caller's prompt, which
            // already holds the vision instruction set by `enforce_prompt_and_model`.
            let image_part = json!({ "type": "image_url", "image_url": { "url": data_url } });
            match body.pointer_mut("/messages/0/content") {
                Some(Value::Array(parts)) => parts.push(image_part),
                Some(content) => {
                    let prompt = content.as_str().unwrap_or_default().to_string();
                    *content = json!([{ "type": "text", "text": prompt }, image_part]);
                }
                None => {}
            }
        }
    }
}

/// Classify whether the probe response actually proves image understanding.
/// `Ok(())` means passed; `Err(reason)` means failed with a reason.
fn classify_vision_probe(
    npm: &str,
    response_body: &Value,
    raw_text: &str,
    stream_enabled: bool,
) -> Result<(), String> {
    let text = if stream_enabled {
        collect_stream_text(npm, raw_text)
    } else {
        collect_json_text(npm, response_body)
    };
    if vision_probe_confirmed(&text) {
        Ok(())
    } else {
        Err(format!(
            "model did not confirm image input (response: {})",
            text.trim().chars().take(120).collect::<String>()
        ))
    }
}

fn collect_json_text(npm: &str, body: &Value) -> String {
    match npm {
        "@ai-sdk/google" => body
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default(),
        "@ai-sdk/anthropic" => body
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_else(|| {
                body.pointer("/delta/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            }),
        "@ai-sdk/openai" => {
            let output_text = body
                .pointer("/output")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.pointer("/content").and_then(Value::as_array))
                        .flatten()
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default();
            if !output_text.is_empty() {
                output_text
            } else {
                // Streaming Responses emits `response.output_text.delta` events
                // with a flat `delta` string rather than the final `output`.
                body.get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            }
        }
        _ => body
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                body.pointer("/choices/0/delta/content")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default(),
    }
}

fn collect_stream_text(npm: &str, raw_text: &str) -> String {
    let mut text = String::new();
    let normalized = raw_text.replace("\r\n", "\n");
    for frame in normalized.split("\n\n") {
        let data = frame
            .lines()
            .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
            .collect::<Vec<_>>()
            .join("\n");
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        text.push_str(&collect_json_text(npm, &event));
    }
    text
}

pub(crate) async fn run_connectivity_test_for_model(
    client: &reqwest::Client,
    request: &ConnectivityTestRequest,
    model_id: &str,
) -> ConnectivityTestResult {
    run_connectivity_test_for_model_with_body_transform(client, request, model_id, None).await
}

/// Same probe as [`run_connectivity_test_for_model`], with an optional hook to
/// rewrite the final request body before it is sent.
///
/// Custom channels use it to apply their `transformOptions` / `bodyOverrides`
/// so the probe exercises the exact shape the gateway would forward.
pub(crate) async fn run_connectivity_test_for_model_with_body_transform(
    client: &reqwest::Client,
    request: &ConnectivityTestRequest,
    model_id: &str,
    body_transform: Option<&(dyn Fn(&mut Value) + Sync)>,
) -> ConnectivityTestResult {
    run_connectivity_test_for_model_with_transforms(client, request, model_id, body_transform, None)
        .await
}

/// Same probe as [`run_connectivity_test_for_model_with_body_transform`], with
/// an optional hook that rewrites the request headers right before they are
/// sent. Custom channels use it to run the full header override set
/// (`set`/`delete`/`rename`/`copy`) exactly like inference does.
pub(crate) async fn run_connectivity_test_for_model_with_transforms(
    client: &reqwest::Client,
    request: &ConnectivityTestRequest,
    model_id: &str,
    body_transform: Option<&(dyn Fn(&mut Value) + Sync)>,
    header_transform: Option<&(dyn Fn(&mut Vec<(String, String)>) + Sync)>,
) -> ConnectivityTestResult {
    let start_time = Instant::now();
    let stream_enabled = request.streaming();
    let npm = request.effective_npm();
    let anthropic_user_id = if npm == "@ai-sdk/anthropic" {
        Some(generate_anthropic_user_id())
    } else {
        None
    };
    let url = if request.is_codex() {
        build_codex_connectivity_url(&request.base_url)
    } else {
        build_connectivity_url(
            npm,
            request.base_url.as_str(),
            model_id,
            request.api_key.as_deref(),
            stream_enabled,
            request.custom_path.as_deref(),
        )
    };

    let mut body = build_default_body(request, model_id, anthropic_user_id.as_deref());
    if let Some(custom_body) = &request.body {
        merge_json(&mut body, custom_body);
    }
    let vision_probe_active = request.vision_probe && supports_vision_probe(npm);
    let prompt = if vision_probe_active {
        vision_probe_instruction(&request.prompt)
    } else {
        request.prompt.clone()
    };
    enforce_prompt_and_model(npm, &mut body, model_id, &prompt);
    if vision_probe_active {
        inject_vision_probe_image(npm, &mut body);
    }
    if request.is_codex() {
        body["stream"] = json!(true);
        body["store"] = json!(false);
        if !body.get("instructions").is_some_and(Value::is_string) {
            body["instructions"] = json!("You are a helpful coding assistant.");
        }
        for field in ["temperature", "max_tokens", "max_output_tokens"] {
            body.as_object_mut().unwrap().remove(field);
        }
    }
    if let Some(user_id) = anthropic_user_id.as_deref() {
        ensure_anthropic_metadata(&mut body, user_id);
    }
    if let Some(transform) = body_transform {
        transform(&mut body);
    }

    let is_google = npm == "@ai-sdk/google";
    let is_anthropic = npm == "@ai-sdk/anthropic";

    let mut request_headers = BTreeMap::new();
    if is_anthropic {
        request_headers.insert("Accept".to_string(), "application/json".to_string());
        request_headers.insert(
            "Accept-Encoding".to_string(),
            "gzip, deflate, br, zstd".to_string(),
        );
        request_headers.insert("Connection".to_string(), "keep-alive".to_string());
        request_headers.insert("Content-Type".to_string(), "application/json".to_string());
        request_headers.insert(
            "User-Agent".to_string(),
            "claude-cli/2.1.19 (external, cli)".to_string(),
        );
        request_headers.insert(
            "anthropic-beta".to_string(),
            "interleaved-thinking-2025-05-14".to_string(),
        );
        request_headers.insert(
            "anthropic-dangerous-direct-browser-access".to_string(),
            "true".to_string(),
        );
        request_headers.insert("anthropic-version".to_string(), "2023-06-01".to_string());
    }

    if !is_google {
        if let Some(api_key) = &request.api_key {
            if !api_key.is_empty() {
                request_headers.insert("Authorization".to_string(), format!("Bearer {}", api_key));
            }
        }
    }

    if stream_enabled && !is_google && !is_anthropic {
        request_headers.insert("Accept".to_string(), "text/event-stream".to_string());
    }

    if request.is_codex() {
        request_headers.insert(
            "OpenAI-Beta".to_string(),
            "responses=experimental".to_string(),
        );
        if let Some(account_id) = request.api_key.as_deref().and_then(codex_account_id) {
            request_headers.insert("ChatGPT-Account-Id".to_string(), account_id);
        }
    }

    if let Some(Value::Object(obj)) = request.headers.as_ref() {
        for (key, value) in obj {
            if let Some(v) = header_value_to_string(value) {
                request_headers.insert(key.clone(), v);
            }
        }
    }

    // Keep the exact-case replacement semantics above for ordinary callers,
    // then hand the ordered list to the caller's transform (custom channels
    // apply case-insensitive set/delete/rename/copy here).
    let mut header_pairs: Vec<(String, String)> = request_headers.into_iter().collect();
    if let Some(transform) = header_transform {
        transform(&mut header_pairs);
    }
    let header_map = header_map_from_pairs(&header_pairs);

    let request_headers_map: BTreeMap<String, String> = header_pairs.iter().cloned().collect();
    let request_headers_value = headers_to_value(&request_headers_map);
    let request_body_value = body.clone();

    let response = match client
        .post(&url)
        .json(&body)
        .headers(header_map)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            let status = if err.is_timeout() { "timeout" } else { "error" };
            return ConnectivityTestResult::build(
                model_id,
                status,
                None,
                None,
                None,
                Some(err.to_string()),
                url,
                request_headers_value,
                request_body_value,
                None,
                None,
            );
        }
    };

    let status_code = response.status();
    let mut response_headers_map = serde_json::Map::new();
    for (key, value) in response.headers().iter() {
        let header_value = value.to_str().unwrap_or("");
        response_headers_map.insert(key.to_string(), Value::String(header_value.to_string()));
    }
    let response_headers_value = Value::Object(response_headers_map);

    let mut first_byte_ms: Option<u64> = None;
    let mut body_bytes: Vec<u8> = Vec::new();
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) => {
                if first_byte_ms.is_none() {
                    first_byte_ms = Some(start_time.elapsed().as_millis() as u64);
                }
                body_bytes.extend_from_slice(&bytes);
            }
            Err(err) => {
                let body_text = String::from_utf8_lossy(&body_bytes).to_string();
                let response_body_value = if stream_enabled {
                    parse_stream_response(&body_text)
                } else {
                    parse_json_or_wrap(&body_text)
                };
                return ConnectivityTestResult::build(
                    model_id,
                    "error",
                    Some(status_code.as_u16()),
                    first_byte_ms,
                    Some(start_time.elapsed().as_millis() as u64),
                    Some(err.to_string()),
                    url,
                    request_headers_value,
                    request_body_value,
                    Some(response_headers_value),
                    Some(response_body_value),
                );
            }
        }
    }

    let total_ms = start_time.elapsed().as_millis() as u64;
    if first_byte_ms.is_none() {
        first_byte_ms = Some(total_ms);
    }

    let body_text = String::from_utf8_lossy(&body_bytes).to_string();
    let response_body_value = if stream_enabled {
        parse_stream_response(&body_text)
    } else {
        parse_json_or_wrap(&body_text)
    };

    let protocol_error = request
        .is_codex()
        .then(|| codex_stream_error(&body_text))
        .flatten();
    if !status_code.is_success() || protocol_error.is_some() {
        return ConnectivityTestResult::build(
            model_id,
            "error",
            Some(status_code.as_u16()),
            first_byte_ms,
            Some(total_ms),
            Some(if status_code.is_success() {
                protocol_error.unwrap()
            } else {
                format!("API error: {}", status_code)
            }),
            url,
            request_headers_value,
            request_body_value,
            Some(response_headers_value),
            Some(response_body_value),
        );
    }

    let mut result = ConnectivityTestResult::build(
        model_id,
        "success",
        Some(status_code.as_u16()),
        first_byte_ms,
        Some(total_ms),
        None,
        url,
        request_headers_value,
        request_body_value,
        Some(response_headers_value.clone()),
        Some(response_body_value.clone()),
    );
    if vision_probe_active {
        match classify_vision_probe(npm, &response_body_value, &body_text, stream_enabled) {
            Ok(()) => result.vision_status = Some("passed".to_string()),
            Err(reason) => {
                result.vision_status = Some("failed".to_string());
                result.vision_error = Some(reason);
            }
        }
    } else if request.vision_probe {
        result.vision_status = Some("unavailable".to_string());
    }
    result
}

#[ai_toolbox_rpc_macros::command]
pub async fn test_provider_model_connectivity(
    state: crate::host::State<'_, SqliteDbState>,
    request: ConnectivityTestRequest,
) -> Result<ConnectivityTestResponse, String> {
    let timeout_secs = request.timeout_secs.unwrap_or(30);
    let client = http_client::client_with_timeout(&state, timeout_secs).await?;
    let mut request = request;
    let (api_key, headers) = resolve_credentials(
        &state,
        request.provider_id.as_deref(),
        request.api_key.as_deref(),
        request.headers.as_ref(),
        request.config_value_mode,
    )
    .await?;

    let resolved_request = resolve_provider_request(
        request.provider_id.as_deref(),
        &request.base_url,
        api_key.as_deref(),
        stored_credential_fallback_allowed(request.config_value_mode, request.api_key.as_deref()),
    );
    request.base_url = resolved_request.base_url;
    request.api_key = resolved_request.api_key;
    request.headers = headers;

    let mut results = Vec::new();
    for model_id in &request.model_ids {
        if request.base_url.trim().is_empty() {
            results.push(ConnectivityTestResult::build(
                model_id,
                "error",
                None,
                None,
                None,
                Some("Missing Base URL".to_string()),
                String::new(),
                json!({}),
                json!({}),
                None,
                None,
            ));
            continue;
        }

        let result = run_connectivity_test_for_model(&client, &request, model_id).await;
        results.push(result);
    }

    Ok(ConnectivityTestResponse { results })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_connectivity_endpoint_preserves_the_configured_prefix() {
        for base in [
            "https://example.com/backend-api",
            "https://example.com/backend-api/codex/",
            "https://example.com/backend-api/codex/responses",
        ] {
            assert_eq!(
                build_codex_connectivity_url(base),
                "https://example.com/backend-api/codex/responses"
            );
        }
        assert_eq!(
            build_codex_connectivity_url("https://example.com/proxy?tenant=test"),
            "https://example.com/proxy/codex/responses?tenant=test"
        );
        assert!(codex_account_id("third-party-api-key").is_none());
    }

    #[test]
    fn codex_diagnostics_parse_complete_multiline_sse_frames() {
        assert_eq!(codex_stream_error("event: response.completed\r\ndata: {\r\ndata: \"type\": \"response.completed\",\r\ndata: \"error\": null\r\ndata: }\r\n\r\n"), None);
        assert!(codex_stream_error("data: {\"type\":\"response.completed\"}\n").is_some());
        assert!(codex_stream_error("data: {\"type\":\"response.incomplete\"}\n\n").is_some());
    }

    #[tokio::test]
    async fn codex_connectivity_sends_native_requests_and_requires_a_completed_stream() {
        use base64::Engine;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::Duration;

        let claims =
            json!({ "https://api.openai.com/auth": { "chatgpt_account_id": "test-account" } });
        let token = format!(
            "header.{}.signature",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        for (response, expected_status) in [
            ("data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n", "success"),
            ("data: {\"type\":\"error\",\"error\":{\"message\":\"rejected\"}}\n\n", "error"),
            ("data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n", "error"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let upstream = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 4096];
                let header_end = loop {
                    let count = socket.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                    if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") { break index + 4; }
                };
                let headers = String::from_utf8(bytes[..header_end].to_vec()).unwrap();
                let length: usize = headers.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(str::trim).map(str::to_string)).unwrap().parse().unwrap();
                while bytes.len() < header_end + length {
                    let count = socket.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                }
                let body: Value = serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap();
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
                (headers, body)
            });
            let request: ConnectivityTestRequest = serde_json::from_value(json!({
                "npm": "@ai-sdk/openai-compatible", "apiFormat": "openai-codex-responses",
                "baseUrl": format!("http://{address}/backend-api"), "apiKey": token,
                "prompt": "probe", "modelIds": ["test-model"], "stream": false,
                "temperature": 1, "maxTokens": 100,
                "headers": { "x-review": "preserved" },
                "body": { "instructions": "Custom instructions", "store": true, "stream": false },
            })).unwrap();
            let client = http_client::create_client_no_proxy(5).unwrap();
            let result = run_connectivity_test_for_model(&client, &request, "test-model").await;
            let (headers, body) = upstream.join().unwrap();
            assert!(headers.starts_with("POST /backend-api/codex/responses "));
            assert!(headers.to_ascii_lowercase().contains("chatgpt-account-id: test-account"));
            assert!(headers.to_ascii_lowercase().contains("x-review: preserved"));
            assert_eq!(body["model"], "test-model");
            assert_eq!(body["store"], false);
            assert_eq!(body["stream"], true);
            assert_eq!(body["instructions"], "Custom instructions");
            assert_eq!(body["input"][1]["content"][0]["text"], "probe");
            assert!(body.get("messages").is_none());
            assert!(body.get("temperature").is_none());
            assert!(body.get("max_output_tokens").is_none());
            assert_eq!(result.status, expected_status, "{:?}", result.error_message);
        }
    }

    #[test]
    fn empty_credentials_do_not_need_config_value_resolution() {
        assert!(!has_config_values(None, None));
        assert!(!has_config_values(None, Some(&json!({}))));
        // The pages send an empty string when a provider has no credential.
        assert!(!has_config_values(Some(""), None));
        assert!(!has_config_values(Some("   "), Some(&json!({}))));
        assert!(has_config_values(Some("sk-live"), None));
        assert!(has_config_values(None, Some(&json!({ "X-Test": "1" }))));
    }

    #[test]
    fn only_pi_and_omp_modes_resolve_config_values() {
        assert!(!resolves_config_values(None));
        assert!(resolves_config_values(Some(ConfigValueMode::Pi)));
        assert!(resolves_config_values(Some(ConfigValueMode::Omp)));
    }

    #[test]
    fn omp_mode_does_not_borrow_another_tools_stored_credential() {
        // Non-mode callers and Pi keep the provider credential fallback.
        assert!(stored_credential_fallback_allowed(None, Some("sk-live")));
        assert!(stored_credential_fallback_allowed(
            Some(ConfigValueMode::Pi),
            Some("sk-live")
        ));

        // An OMP provider that configured its own apiKey owns the result, even
        // when the OMP runtime omits it.
        assert!(!stored_credential_fallback_allowed(
            Some(ConfigValueMode::Omp),
            Some("!vault read omp-key")
        ));

        // Without a configured key the provider fallback still applies, and a
        // blank key is the pages' "no credential" value.
        assert!(stored_credential_fallback_allowed(
            Some(ConfigValueMode::Omp),
            None
        ));
        assert!(stored_credential_fallback_allowed(
            Some(ConfigValueMode::Omp),
            Some("")
        ));
    }

    #[test]
    fn google_native_discovery_key_is_appended_only_when_absent() {
        assert_eq!(
            append_google_native_key(
                "https://g.example/v1beta/models".to_string(),
                Some("sk-live")
            ),
            "https://g.example/v1beta/models?key=sk-live"
        );
        assert_eq!(
            append_google_native_key("https://g.example/v1beta/models".to_string(), None),
            "https://g.example/v1beta/models"
        );
        assert_eq!(
            append_google_native_key("https://g.example/v1beta/models".to_string(), Some("")),
            "https://g.example/v1beta/models"
        );
        assert_eq!(
            append_google_native_key(
                "https://g.example/v1beta/models?key=stored".to_string(),
                Some("sk-live")
            ),
            "https://g.example/v1beta/models?key=stored"
        );
        assert_eq!(
            append_google_native_key(
                "https://g.example/v1beta/models?tenant=acme".to_string(),
                Some("sk-live")
            ),
            "https://g.example/v1beta/models?tenant=acme&key=sk-live"
        );
    }

    #[test]
    fn config_value_mode_stays_optional_for_existing_callers() {
        let request: FetchModelsRequest = serde_json::from_value(json!({
            "baseUrl": "https://api.example.com",
            "apiType": "openai_compat",
        }))
        .expect("requests without a config value mode must keep deserializing");
        assert_eq!(request.config_value_mode, None);

        let request: FetchModelsRequest = serde_json::from_value(json!({
            "baseUrl": "https://api.example.com",
            "apiType": "openai_compat",
            "configValueMode": "pi",
        }))
        .expect("the pi config value mode must deserialize");
        assert_eq!(request.config_value_mode, Some(ConfigValueMode::Pi));

        let request: FetchModelsRequest = serde_json::from_value(json!({
            "baseUrl": "https://api.example.com",
            "apiType": "openai_compat",
            "configValueMode": "omp",
        }))
        .expect("the omp config value mode must deserialize");
        assert_eq!(request.config_value_mode, Some(ConfigValueMode::Omp));

        let request: ConnectivityTestRequest = serde_json::from_value(json!({
            "npm": "@ai-sdk/openai-compatible",
            "baseUrl": "https://api.example.com",
            "prompt": "probe",
            "modelIds": ["model-a"],
            "configValueMode": "omp",
        }))
        .expect("connectivity requests must accept the omp config value mode");
        assert_eq!(request.config_value_mode, Some(ConfigValueMode::Omp));
    }

    #[test]
    fn test_build_models_url_openai_compat() {
        // Base URL without version
        assert_eq!(
            build_models_url("https://api.openai.com", &ApiType::OpenaiCompat, None, None),
            "https://api.openai.com/models"
        );

        // Base URL with /v1
        assert_eq!(
            build_models_url(
                "https://api.openai.com/v1",
                &ApiType::OpenaiCompat,
                None,
                None
            ),
            "https://api.openai.com/v1/models"
        );

        // Base URL with trailing slash
        assert_eq!(
            build_models_url(
                "https://api.openai.com/v1/",
                &ApiType::OpenaiCompat,
                None,
                None
            ),
            "https://api.openai.com/v1/models"
        );

        // Base URL with /v1beta (Google style) should keep as-is
        assert_eq!(
            build_models_url(
                "https://generativelanguage.googleapis.com/v1beta",
                &ApiType::OpenaiCompat,
                None,
                None
            ),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
    }

    #[test]
    fn test_build_models_url_native_google() {
        // Google Native model listing uses Gemini API v1beta by default when no version is present.
        assert_eq!(
            build_models_url(
                "https://generativelanguage.googleapis.com",
                &ApiType::Native,
                Some("@ai-sdk/google"),
                None
            ),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );

        // Custom Gemini API gateways commonly expose the same root URL that Gemini CLI stores in GOOGLE_GEMINI_BASE_URL.
        assert_eq!(
            build_models_url(
                "https://gemini.example.com",
                &ApiType::Native,
                Some("@ai-sdk/google"),
                Some("test-api-key")
            ),
            "https://gemini.example.com/v1beta/models?key=test-api-key"
        );

        // Google Native with /v1beta
        assert_eq!(
            build_models_url(
                "https://generativelanguage.googleapis.com/v1beta",
                &ApiType::Native,
                Some("@ai-sdk/google"),
                None
            ),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );

        // Google Native with api key
        assert_eq!(
            build_models_url(
                "https://generativelanguage.googleapis.com/v1beta",
                &ApiType::Native,
                Some("@ai-sdk/google"),
                Some("test-api-key")
            ),
            "https://generativelanguage.googleapis.com/v1beta/models?key=test-api-key"
        );

        // Google Native with explicit /v1 should keep the caller-provided version.
        assert_eq!(
            build_models_url(
                "https://generativelanguage.googleapis.com/v1",
                &ApiType::Native,
                Some("@ai-sdk/google"),
                Some("test-api-key")
            ),
            "https://generativelanguage.googleapis.com/v1/models?key=test-api-key"
        );
    }

    #[test]
    fn test_build_models_url_native_anthropic() {
        // Anthropic Native with /v1
        assert_eq!(
            build_models_url(
                "https://api.anthropic.com/v1",
                &ApiType::Native,
                Some("@ai-sdk/anthropic"),
                None
            ),
            "https://api.anthropic.com/v1/models"
        );
    }

    #[test]
    fn test_parse_anthropic_models_response() {
        let models = parse_anthropic_models_response(
            r#"{
                "data": [{
                    "id": "claude-sonnet-4-6",
                    "type": "model",
                    "display_name": "Claude Sonnet 4.6"
                }]
            }"#,
        )
        .expect("Anthropic model list should parse");

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-sonnet-4-6");
        assert_eq!(models[0].name.as_deref(), Some("Claude Sonnet 4.6"));
        assert_eq!(models[0].owned_by.as_deref(), Some("anthropic"));
    }

    #[test]
    fn test_parse_openai_compatible_models_response_for_anthropic_gateway() {
        let models = parse_anthropic_models_response(
            r#"{
                "object": "list",
                "data": [{
                    "id": "claude-sonnet-4-6",
                    "object": "model",
                    "created": 1626777600,
                    "owned_by": "claude"
                }]
            }"#,
        )
        .expect("OpenAI-compatible model list should parse");

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-sonnet-4-6");
        assert_eq!(models[0].name.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(models[0].owned_by.as_deref(), Some("claude"));
        assert_eq!(models[0].created, Some(1626777600));
    }

    #[test]
    fn test_parse_anthropic_gateway_openai_response_keeps_display_name() {
        let models = parse_anthropic_models_response(
            r#"{
                "object": "list",
                "data": [{
                    "id": "claude-sonnet-4-6",
                    "object": "model",
                    "created": 1626777600,
                    "owned_by": "claude",
                    "display_name": "Claude Sonnet 4.6"
                }]
            }"#,
        )
        .expect("OpenAI-compatible model list should parse");

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-sonnet-4-6");
        assert_eq!(models[0].name.as_deref(), Some("Claude Sonnet 4.6"));
    }

    #[test]
    fn test_openai_models_response_prefers_display_name_then_name_then_id() {
        let models = parse_generic_models_response(
            r#"{
                "object": "list",
                "data": [
                    { "id": "model-display", "display_name": "Display Name" },
                    { "id": "model-camel", "displayName": "Camel Name" },
                    { "id": "model-name", "name": "Plain Name" },
                    { "id": "model-blank", "display_name": "   ", "name": "" },
                    { "id": "model-blank-display", "display_name": "  ", "name": "Fallback Name" },
                    { "id": "model-id-only" }
                ]
            }"#,
        )
        .expect("OpenAI model list should parse");

        let names: Vec<&str> = models
            .iter()
            .map(|model| model.name.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(
            names,
            vec![
                "Display Name",
                "Camel Name",
                "Plain Name",
                "model-blank",
                "Fallback Name",
                "model-id-only"
            ]
        );
        assert_eq!(models[0].id, "model-display");
    }

    #[test]
    fn test_parse_codex_catalog_models_response() {
        // Zhipu GLM `/api/v1/models` and Codex `models.json` share the `slug` schema.
        let models = parse_generic_models_response(
            r#"{
                "models": [{
                    "slug": "glm-5.3",
                    "display_name": "GLM-5.3",
                    "apply_patch_tool_type": "freeform",
                    "context_window": 1048576
                }, {
                    "slug": "glm-5-turbo"
                }, {
                    "slug": "   "
                }]
            }"#,
        )
        .expect("Codex catalog model list should parse");

        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "glm-5.3");
        assert_eq!(models[0].name.as_deref(), Some("GLM-5.3"));
        assert_eq!(models[1].id, "glm-5-turbo");
        assert_eq!(models[1].name.as_deref(), Some("glm-5-turbo"));
    }

    #[test]
    fn test_generic_models_response_keeps_openai_and_google_schemas() {
        let openai_models = parse_generic_models_response(
            r#"{"object":"list","data":[{"id":"gpt-4o","owned_by":"openai","created":1626777600}]}"#,
        )
        .expect("OpenAI model list should parse");
        assert_eq!(openai_models[0].id, "gpt-4o");
        assert_eq!(openai_models[0].owned_by.as_deref(), Some("openai"));
        assert_eq!(openai_models[0].created, Some(1626777600));

        let google_models = parse_generic_models_response(
            r#"{"models":[{"name":"models/gemini-2.5-pro","displayName":"Gemini 2.5 Pro"}]}"#,
        )
        .expect("Google model list should parse");
        assert_eq!(google_models[0].id, "gemini-2.5-pro");
        assert_eq!(google_models[0].name.as_deref(), Some("Gemini 2.5 Pro"));

        let error = parse_generic_models_response(r#"{"foo":"bar"}"#).expect_err("unknown schema");
        assert!(error.contains("Failed to parse models response"));
    }

    #[test]
    fn test_build_models_url_native_fallback() {
        // Unknown SDK type falls back to /models
        assert_eq!(
            build_models_url(
                "https://api.example.com/v1",
                &ApiType::Native,
                Some("@ai-sdk/unknown"),
                None
            ),
            "https://api.example.com/v1/models"
        );
    }

    #[test]
    fn vision_probe_image_is_injected_per_wire_protocol() {
        // OpenAI Chat: image_url content part.
        let mut chat = build_default_body(&chat_request("@ai-sdk/openai-compatible"), "m", None);
        enforce_prompt_and_model("@ai-sdk/openai-compatible", &mut chat, "m", "probe");
        inject_vision_probe_image("@ai-sdk/openai-compatible", &mut chat);
        let chat_parts = chat["messages"][0]["content"].as_array().unwrap();
        assert!(chat_parts.iter().any(|part| part["type"] == "image_url"
            && part["image_url"]["url"]
                .as_str()
                .is_some_and(|url| url.contains(VISION_PROBE_IMAGE_BASE64))));
        // Switching the plain-string prompt to a part array must not drop it.
        assert!(chat_parts
            .iter()
            .any(|part| part["type"] == "text" && part["text"] == "probe"));

        // Anthropic: native base64 image block.
        let mut anthropic = build_default_body(&chat_request("@ai-sdk/anthropic"), "m", Some("u"));
        enforce_prompt_and_model("@ai-sdk/anthropic", &mut anthropic, "m", "probe");
        inject_vision_probe_image("@ai-sdk/anthropic", &mut anthropic);
        let blocks = anthropic["messages"][0]["content"].as_array().unwrap();
        assert!(blocks.iter().any(|block| block["type"] == "image"
            && block["source"]["type"] == "base64"
            && block["source"]["media_type"] == "image/png"));

        // Responses: input_image part.
        let mut responses = build_default_body(&chat_request("@ai-sdk/openai"), "m", None);
        enforce_prompt_and_model("@ai-sdk/openai", &mut responses, "m", "probe");
        inject_vision_probe_image("@ai-sdk/openai", &mut responses);
        let input_parts = responses["input"][1]["content"].as_array().unwrap();
        assert!(input_parts.iter().any(|part| part["type"] == "input_image"));

        // Gemini: inlineData part.
        let mut gemini = build_default_body(&chat_request("@ai-sdk/google"), "m", None);
        enforce_prompt_and_model("@ai-sdk/google", &mut gemini, "m", "probe");
        inject_vision_probe_image("@ai-sdk/google", &mut gemini);
        let gemini_parts = gemini["contents"][0]["parts"].as_array().unwrap();
        assert!(gemini_parts
            .iter()
            .any(|part| part["inlineData"]["mimeType"] == "image/png"));
    }

    #[test]
    fn vision_probe_classification_requires_the_confirmation_token() {
        // Confirmed vision.
        assert!(classify_vision_probe(
            "@ai-sdk/openai-compatible",
            &json!({ "choices": [{ "message": { "content": "OK" } }] }),
            "",
            false,
        )
        .is_ok());

        // HTTP 200 but the model says it cannot see images.
        assert!(classify_vision_probe(
            "@ai-sdk/openai-compatible",
            &json!({ "choices": [{ "message": { "content": "NO_IMAGE" } }] }),
            "",
            false,
        )
        .is_err());

        // Anthropic block text.
        assert!(classify_vision_probe(
            "@ai-sdk/anthropic",
            &json!({ "content": [{ "type": "text", "text": "ok" }] }),
            "",
            false,
        )
        .is_ok());

        // Responses streamed text.
        assert!(classify_vision_probe(
            "@ai-sdk/openai",
            &Value::Null,
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"OK\"}\n\n",
            true,
        )
        .is_ok());

        // A mere mention of "OK" in a longer reply is not proof of vision — that
        // is the false green the probe exists to avoid.
        assert!(classify_vision_probe(
            "@ai-sdk/openai-compatible",
            &json!({ "choices": [{ "message": { "content": "OK, I'll help" } }] }),
            "",
            false,
        )
        .is_err());
    }

    #[test]
    fn vision_probe_confirmation_tolerates_decoration_but_not_extra_words() {
        assert!(vision_probe_confirmed("OK"));
        assert!(vision_probe_confirmed("ok"));
        assert!(vision_probe_confirmed("  OK\n"));
        assert!(vision_probe_confirmed("OK."));
        assert!(vision_probe_confirmed("**OK**"));
        assert!(vision_probe_confirmed("`OK`"));

        assert!(!vision_probe_confirmed("NO_IMAGE"));
        assert!(!vision_probe_confirmed("OK, I'll help"));
        assert!(!vision_probe_confirmed("broken"));
        assert!(!vision_probe_confirmed(""));
    }

    #[test]
    fn vision_probe_is_only_defined_for_image_capable_protocols() {
        assert!(supports_vision_probe("@ai-sdk/openai-compatible"));
        assert!(supports_vision_probe("@ai-sdk/openai"));
        assert!(supports_vision_probe("@ai-sdk/anthropic"));
        assert!(supports_vision_probe("@ai-sdk/google"));
        assert!(!supports_vision_probe("@ai-sdk/unknown"));
    }

    fn chat_request(npm: &str) -> ConnectivityTestRequest {
        ConnectivityTestRequest {
            npm: npm.to_string(),
            api_format: None,
            provider_id: None,
            base_url: "https://api.example.com/v1".to_string(),
            custom_path: None,
            api_key: None,
            reasoning_effort: None,
            headers: None,
            prompt: "probe".to_string(),
            temperature: None,
            max_tokens: None,
            max_output_tokens: None,
            stream: None,
            body: None,
            model_ids: vec!["m".to_string()],
            timeout_secs: None,
            config_value_mode: None,
            vision_probe: true,
        }
    }

    #[test]
    fn custom_path_replaces_the_default_protocol_path_and_expands_the_model() {
        let url = build_connectivity_url(
            "@ai-sdk/anthropic",
            "https://api.example.com",
            "claude-3",
            None,
            false,
            Some("/custom/messages/{model}"),
        );
        assert_eq!(url, "https://api.example.com/custom/messages/claude-3");
    }

    #[test]
    fn custom_path_drops_a_version_segment_duplicated_by_the_base() {
        let url = build_connectivity_url(
            "@ai-sdk/anthropic",
            "https://api.example.com/v1",
            "claude-3",
            None,
            false,
            Some("/v1/custom/messages"),
        );
        assert_eq!(url, "https://api.example.com/v1/custom/messages");

        let gemini_url = build_connectivity_url(
            "@ai-sdk/google",
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini-2.0-flash",
            Some("key-123"),
            false,
            Some("/v1beta/custom/{model}:generateContent"),
        );
        assert_eq!(
            gemini_url,
            "https://generativelanguage.googleapis.com/v1beta/custom/gemini-2.0-flash:generateContent?key=key-123"
        );
    }

    #[test]
    fn join_connectivity_url_dedups_generic_api_version_segments() {
        for (base, path, expected) in [
            (
                "https://copilot.tencent.com/v2",
                "/v1/chat/completions",
                "https://copilot.tencent.com/v2/chat/completions",
            ),
            (
                "https://ark.cn-beijing.volces.com/api/v3",
                "/v1/responses",
                "https://ark.cn-beijing.volces.com/api/v3/responses",
            ),
            (
                "https://open.bigmodel.cn/api/coding/paas/v4",
                "/v1/chat/completions",
                "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
            ),
            (
                "https://open.bigmodel.cn/api/anthropic",
                "/v1/messages",
                "https://open.bigmodel.cn/api/anthropic/v1/messages",
            ),
            (
                "https://host.example/v2ray",
                "/v1/chat/completions",
                "https://host.example/v2ray/v1/chat/completions",
            ),
            (
                "http://v2",
                "/v1/chat/completions",
                "http://v2/v1/chat/completions",
            ),
        ] {
            assert_eq!(join_connectivity_url(base, path), expected, "{base}");
        }
    }

    // ========================================================================
    // Model list pagination tests
    // ========================================================================

    /// Minimal HTTP server for paginated model-list tests. Responds with
    /// `Connection: close` so every request arrives on its own connection.
    struct MockModelsServer {
        base_url: String,
        queries: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl MockModelsServer {
        fn start(handler: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Self {
            use std::io::{Read, Write};
            use std::net::TcpListener;
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::sync::{Arc, Mutex};
            use std::time::Duration;

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock models server");
            let address = listener.local_addr().expect("mock server address");
            let queries = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let handler = Arc::new(handler);
            let thread_queries = Arc::clone(&queries);
            let thread_stop = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if thread_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = stream else { break };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut bytes = Vec::new();
                    let mut buffer = [0u8; 4096];
                    while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                            Err(_) => break,
                        }
                    }
                    let request_text = String::from_utf8_lossy(&bytes);
                    let target = request_text
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let query = target.split_once('?').map(|(_, query)| query).unwrap_or("");
                    thread_queries.lock().unwrap().push(query.to_string());
                    let (status, body) = handler(query);
                    let reason = match status {
                        200 => "OK",
                        400 => "Bad Request",
                        422 => "Unprocessable Entity",
                        502 => "Bad Gateway",
                        _ => "Error",
                    };
                    let response = format!(
                        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        status,
                        reason,
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            Self {
                base_url: format!("http://{}", address),
                queries,
                stop,
                handle: Some(handle),
            }
        }

        fn queries(&self) -> Vec<String> {
            self.queries.lock().unwrap().clone()
        }
    }

    impl Drop for MockModelsServer {
        fn drop(&mut self) {
            use std::sync::atomic::Ordering;
            self.stop.store(true, Ordering::SeqCst);
            if let Some(address) = self.base_url.strip_prefix("http://") {
                let _ = std::net::TcpStream::connect(address);
            }
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn parse_query_pairs(query: &str) -> std::collections::HashMap<String, String> {
        query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .filter_map(|pair| pair.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn paged_models_handler(
        total: usize,
        max_limit: usize,
        fail_after_first: bool,
    ) -> impl Fn(&str) -> (u16, String) + Send + Sync + 'static {
        move |query| {
            let params = parse_query_pairs(query);
            let after = params.get("after_id");
            if after.is_some() && fail_after_first {
                return (502, r#"{"error":"upstream failed"}"#.to_string());
            }
            let limit = params
                .get("limit")
                .map(|value| value.parse::<usize>().unwrap())
                .unwrap_or(20);
            if limit > max_limit {
                return (400, "{}".to_string());
            }
            let start = match after {
                Some(id) => id.trim_start_matches("model-").parse::<usize>().unwrap() + 1,
                None => 0,
            };
            let end = start.saturating_add(limit).min(total);
            let data: Vec<Value> = (start..end)
                .map(|index| json!({"id": format!("model-{index:03}"), "type": "model"}))
                .collect();
            let body = json!({
                "data": data,
                "has_more": end < total,
                "last_id": format!("model-{:03}", end.saturating_sub(1)),
            });
            (200, body.to_string())
        }
    }

    async fn fetch_models_from_mock(
        server: &MockModelsServer,
        sdk_type: Option<&str>,
        api_type: ApiType,
        custom_url: Option<String>,
    ) -> Result<Vec<FetchedModel>, String> {
        let temp = tempfile::tempdir().expect("temp db dir");
        let state = SqliteDbState::open(temp.path().join("ai-toolbox.db")).expect("open test db");
        let request = FetchModelsRequest {
            provider_id: None,
            base_url: format!("{}/v1", server.base_url),
            api_key: Some("test-key".to_string()),
            headers: None,
            api_type,
            sdk_type: sdk_type.map(str::to_string),
            custom_url,
            config_value_mode: None,
        };
        let direct_proxy = ProxySelection {
            mode: "direct".to_string(),
            proxy_id: None,
        };
        fetch_provider_models_with_db_and_header_transform_and_proxy(
            &state,
            request,
            None,
            Some(&direct_proxy),
        )
        .await
        .map(|response| response.models)
    }

    #[test]
    fn next_page_cursor_tolerates_odd_shapes() {
        let cursor = |extra: &str| {
            let value: Value =
                serde_json::from_str(&format!(r#"{{"data":[{{"id":"a"}}]{extra}}}"#)).unwrap();
            next_page_cursor_from_value(&value)
        };
        assert_eq!(
            cursor(r#","has_more":true,"last_id":"a""#).as_deref(),
            Some("a")
        );
        assert_eq!(
            cursor(r#","has_more":true,"next_page_token":"tok""#).as_deref(),
            Some("tok")
        );
        assert_eq!(
            cursor(r#","next_page_token":"tok""#).as_deref(),
            Some("tok")
        );
        for extra in [
            "",
            r#","has_more":false,"last_id":"a""#,
            r#","has_more":false,"last_id":"a","next_page_token":"tok""#,
            r#","has_more":true"#,
            r#","has_more":true,"last_id":null"#,
            r#","has_more":true,"last_id":"""#,
            r#","has_more":true,"last_id":7"#,
            r#","has_more":"yes","last_id":"a""#,
            r#","next_page_token":"""#,
            r#","next_page_token":null"#,
        ] {
            assert_eq!(cursor(extra), None, "{extra}");
        }
    }

    #[test]
    fn build_models_page_url_preserves_query_and_replaces_paging_params() {
        assert_eq!(
            build_models_page_url(
                "https://api.example.com/v1/models?type=chat&after_id=old&limit=20",
                "cursor-1",
                Some(1000),
            )
            .unwrap()
            .as_str(),
            "https://api.example.com/v1/models?type=chat&after_id=cursor-1&limit=1000"
        );
        assert_eq!(
            build_models_page_url("https://api.example.com/v1/models", "cursor-1", None)
                .unwrap()
                .as_str(),
            "https://api.example.com/v1/models?after_id=cursor-1"
        );
        assert!(build_models_page_url("not a url", "cursor", None).is_err());
    }

    #[tokio::test]
    async fn paged_model_list_is_read_to_the_end() {
        let server = MockModelsServer::start(paged_models_handler(91, 1000, false));
        let models =
            fetch_models_from_mock(&server, Some("@ai-sdk/anthropic"), ApiType::Native, None)
                .await
                .expect("fetch paged models");
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids.len(), 91);
        assert_eq!(ids.last().copied(), Some("model-090"));
        // The first request carries no paging parameters.
        assert_eq!(
            server.queries(),
            vec!["", "after_id=model-019&limit=1000"]
        );
    }

    #[tokio::test]
    async fn paged_model_list_steps_down_to_an_accepted_limit() {
        let server = MockModelsServer::start(paged_models_handler(250, 100, false));
        let models =
            fetch_models_from_mock(&server, Some("@ai-sdk/anthropic"), ApiType::Native, None)
                .await
                .expect("fetch stepped-down models");
        assert_eq!(models.len(), 250);
        // Once a limit is rejected the accepted one is reused on later pages.
        assert_eq!(
            server.queries(),
            vec![
                "",
                "after_id=model-019&limit=1000",
                "after_id=model-019&limit=100",
                "after_id=model-119&limit=100",
                "after_id=model-219&limit=100",
            ]
        );

        // When even `limit=100` is rejected the provider's default is used.
        let server = MockModelsServer::start(paged_models_handler(70, 20, false));
        let models =
            fetch_models_from_mock(&server, Some("@ai-sdk/anthropic"), ApiType::Native, None)
                .await
                .expect("fetch default-limit models");
        assert_eq!(models.len(), 70);
        assert_eq!(
            server.queries(),
            vec![
                "",
                "after_id=model-019&limit=1000",
                "after_id=model-019&limit=100",
                "after_id=model-019",
                "after_id=model-039",
                "after_id=model-059",
            ]
        );
    }

    #[tokio::test]
    async fn paged_model_list_keeps_first_page_when_later_pages_fail() {
        let server = MockModelsServer::start(paged_models_handler(91, 1000, true));
        let models =
            fetch_models_from_mock(&server, Some("@ai-sdk/anthropic"), ApiType::Native, None)
                .await
                .expect("keep first page when a later page fails");
        assert_eq!(models.len(), 20);

        // Exhausting the 400/422 limit ladder also keeps the first page.
        let inner = paged_models_handler(91, 1000, false);
        let server = MockModelsServer::start(move |query| {
            if parse_query_pairs(query).contains_key("after_id") {
                (422, "{}".to_string())
            } else {
                inner(query)
            }
        });
        let models =
            fetch_models_from_mock(&server, Some("@ai-sdk/anthropic"), ApiType::Native, None)
                .await
                .expect("keep first page when every limit is rejected");
        assert_eq!(models.len(), 20);
        assert_eq!(
            server.queries(),
            vec![
                "",
                "after_id=model-019&limit=1000",
                "after_id=model-019&limit=100",
                "after_id=model-019",
            ]
        );
    }

    #[tokio::test]
    async fn paged_model_list_stops_when_cursor_is_ignored() {
        // Every page restarts from the beginning and always claims `has_more`.
        let server = MockModelsServer::start(|_query| {
            let data: Vec<Value> = (0..20)
                .map(|index| json!({"id": format!("model-{index:03}"), "type": "model"}))
                .collect();
            (
                200,
                json!({
                    "data": data,
                    "has_more": true,
                    "last_id": "model-019",
                })
                .to_string(),
            )
        });
        let models =
            fetch_models_from_mock(&server, Some("@ai-sdk/anthropic"), ApiType::Native, None)
                .await
                .expect("stop when cursor is ignored");
        // Stop once a page adds no new model ids, without duplicating entries.
        assert_eq!(models.len(), 20);
        assert_eq!(
            server.queries(),
            vec!["", "after_id=model-019&limit=1000"]
        );
    }

    #[tokio::test]
    async fn paged_model_list_stops_after_max_extra_pages() {
        let server = MockModelsServer::start(|query| {
            let params = parse_query_pairs(query);
            let start = params
                .get("after_id")
                .map(|id| id.trim_start_matches("model-").parse::<usize>().unwrap() + 1)
                .unwrap_or(0);
            let end = start + 20;
            let data: Vec<Value> = (start..end)
                .map(|index| json!({"id": format!("model-{index:04}")}))
                .collect();
            let body = json!({
                "data": data,
                "has_more": true,
                "last_id": format!("model-{:04}", end - 1),
            });
            (200, body.to_string())
        });
        let models =
            fetch_models_from_mock(&server, Some("@ai-sdk/anthropic"), ApiType::Native, None)
                .await
                .expect("stop at the extra-page cap");
        // First page + 20 extra pages, 20 models each.
        assert_eq!(models.len(), 420);
        assert_eq!(server.queries().len(), 21);
    }

    #[tokio::test]
    async fn paged_model_list_keeps_existing_query() {
        let server = MockModelsServer::start(paged_models_handler(30, 1000, false));
        let models = fetch_models_from_mock(
            &server,
            Some("@ai-sdk/anthropic"),
            ApiType::Native,
            Some(format!("{}/v1/models?type=chat", server.base_url)),
        )
        .await
        .expect("fetch models with existing query");
        assert_eq!(models.len(), 30);
        assert_eq!(
            server.queries(),
            vec!["type=chat", "type=chat&after_id=model-019&limit=1000"]
        );
    }

    #[tokio::test]
    async fn openai_compatible_next_page_token_is_followed() {
        let server = MockModelsServer::start(|query| {
            let params = parse_query_pairs(query);
            match params.get("after_id").map(String::as_str) {
                None => (
                    200,
                    json!({
                        "object": "list",
                        "data": [{"id": "gpt-a", "owned_by": "openai"}],
                        "has_more": true,
                        "next_page_token": "token-2"
                    })
                    .to_string(),
                ),
                Some("token-2") => (
                    200,
                    json!({
                        "object": "list",
                        "data": [{"id": "gpt-b", "owned_by": "openai"}],
                        "next_page_token": null
                    })
                    .to_string(),
                ),
                other => panic!("unexpected cursor: {other:?}"),
            }
        });
        let models = fetch_models_from_mock(&server, None, ApiType::OpenaiCompat, None)
            .await
            .expect("fetch next_page_token models");
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, vec!["gpt-a", "gpt-b"]);
        assert_eq!(server.queries(), vec!["", "after_id=token-2&limit=1000"]);
    }
}
