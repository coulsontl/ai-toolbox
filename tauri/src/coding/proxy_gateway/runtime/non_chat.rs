//! Non-chat JSON gateway endpoints: embeddings, rerank, SystemOne, decisions,
//! images, video and audio.
//!
//! The module owns request validation, protocol adaptation between the
//! supported dialects (embeddings, Decisions <-> System One, Gemini
//! generateContent image generation), upstream URL/header/body construction
//! for custom channels and plugin providers, response shaping, video task
//! persistence, and the model-router fan-out for non-chat request types. It
//! reuses the gateway's existing API key authentication, custom-channel key
//! rotation, plugin account routing, health registry, observability and
//! Magpie root-route conventions.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use chrono::Utc;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Map, Value};

use super::channel_rate_limit;
use super::content_encoding::{
    get_content_encoding_from_pairs, maybe_decompress_encoded_body, strip_decoded_entity_headers,
    MAX_DECOMPRESSED_BODY_BYTES,
};
use super::decisions_bridge::{self, DecisionQuestionSpec};
use super::gemini_image;
use super::http_io::{
    empty_response, header_value, json_response, normalized_media_type, DebugBodyStream,
    DebugHttpRequest, DebugHttpResponse,
};
use super::multipart::{
    is_multipart_form_data, multipart_field_from_parts, multipart_has_non_empty_part,
    parse_multipart_parts, rewrite_multipart_text_field,
};
use super::routes::{
    normalize_gemini_model_id, GatewayRoute, MagpieCompatRoute, PluginRoute, PluginRouteKind,
};
use super::video_tasks::{self, VideoTaskRecord};
use super::upstream::{
    apply_plugin_api_key_auth, attach_magpie_route_headers, authorize_magpie_compat_request,
    classify_status_failure,
    describe_reqwest_error, effective_app_config_for_route, ensure_not_self_loopback,
    extract_attempt_error_summary, extract_model_from_json_value, filtered_response_headers,
    is_model_available, magpie_error_response, magpie_method_not_allowed, magpie_session_header,
    model_router_health_key, model_router_not_found_response, percent_decode,
    plugin_failure_response, plugin_model_forbidden_response, record_health_failure,
    record_health_success, refresh_health_registry,
    resolve_magpie_account, rewrite_magpie_model, route_plugin_request,
    sanitize_attempt_error_text, save_health_registry_if_needed, split_magpie_composite_model,
    split_magpie_model, status_text_for, strip_gateway_api_key_query, strip_one_m_context_marker,
    GatewayForwardError, GatewayRequestOptions, CUSTOM_CHANNEL_AUTH_COOLDOWN,
    CUSTOM_CHANNEL_RATE_LIMIT_COOLDOWN, MAGPIE_ROUTE_NAME, MAX_CUSTOM_CHANNEL_KEY_SWITCHES,
};
use super::GatewayRuntimeContext;
use crate::coding::proxy_gateway::model_health::{self, GatewayFailureKind};
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{
    CustomBodyOverride, CustomHeaderOverride, GatewayCliKey, GatewayProviderAttempt,
};
use crate::coding::proxy_gateway::usage_parser::{from_non_chat_response_body, TokenUsage};
use crate::db::SqliteDbState;
use crate::plugins::api_keys::runtime::AuthenticatedApiKey;
use crate::plugins::channel_rate_limit::{
    ChannelRateLimitConfig, ChannelRateLimitEvaluation, RateLimitRejection,
};
use crate::plugins::custom_channels::{
    self, ChannelEndpointFormat, CustomChannelEndpointResolveError,
    CustomChannelRequestEndpoint, GatewayRequestType, PROTOCOL_GEMINI_EMBEDDINGS,
};
use crate::plugins::gateway_bridge::{
    PluginAccountStrategy, PluginNonChatResolveError, PluginNonChatTarget, PluginNonChatTransport,
    PluginProviderRef,
};
use crate::plugins::{gateway_bridge, model_router, PluginManagerState};

const SYSTEMONE_UPSTREAM_ERROR_CODE: &str = "systemone_upstream_error";
const DECISIONS_UPSTREAM_ERROR_CODE: &str = "decisions_upstream_error";

// ---- Inbound request parsing ------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioSpeechStreamFormat {
    Audio,
    Sse,
}

#[derive(Debug, Clone)]
enum InboundBodyFormat {
    Json,
    Multipart { content_type: String },
}

#[derive(Debug, Clone)]
pub(super) struct InboundNonChatRequest {
    request_type: GatewayRequestType,
    inbound_format: ChannelEndpointFormat,
    body_format: InboundBodyFormat,
    /// Parsed JSON object for JSON requests; empty object for multipart requests.
    raw_body: Value,
    requested_model: String,
    /// Only meaningful for `GeminiEmbeddings` inbound requests.
    gemini_batch: bool,
    /// Whether the upstream response must be streamed to the client.
    stream_requested: bool,
    /// Audio speech `stream_format`, when streaming.
    speech_stream_format: Option<AudioSpeechStreamFormat>,
}

pub(super) fn parse_inbound_request(
    request: &DebugHttpRequest,
    request_type: GatewayRequestType,
    inbound_format: ChannelEndpointFormat,
    forwarded_path: &str,
) -> Result<InboundNonChatRequest, String> {
    if request.body.is_empty() {
        return Err("request body is empty".to_string());
    }
    match request_type {
        GatewayRequestType::AudioSpeech => parse_audio_speech_inbound(request),
        GatewayRequestType::AudioTranscriptions | GatewayRequestType::AudioTranslations => {
            parse_audio_multipart_inbound(request, request_type, inbound_format)
        }
        GatewayRequestType::ImageEdit => parse_image_edit_inbound(request, inbound_format),
        GatewayRequestType::Video => parse_video_inbound(request, inbound_format),
        _ => parse_json_non_chat_inbound(
            request,
            request_type,
            inbound_format,
            forwarded_path,
        ),
    }
}

fn parse_json_non_chat_inbound(
    request: &DebugHttpRequest,
    request_type: GatewayRequestType,
    inbound_format: ChannelEndpointFormat,
    forwarded_path: &str,
) -> Result<InboundNonChatRequest, String> {
    let raw_body: Value = serde_json::from_slice(&request.body)
        .map_err(|error| format!("request body is not valid JSON: {error}"))?;
    if !raw_body.is_object() {
        return Err("request body must be a JSON object".to_string());
    }
    // A System One-shaped body sent to `/v1/decisions` is routed as a System
    // One request directly: the plugin/custom target resolution and response
    // shaping then follow the System One path instead of trying to translate
    // the body as an OpenAI Decisions request.
    let (request_type, inbound_format) = if request_type == GatewayRequestType::Decisions
        && inbound_format == ChannelEndpointFormat::OpenAiDecisions
        && decisions_bridge::is_system_one_shaped_body(&raw_body)
    {
        (
            GatewayRequestType::SystemOne,
            ChannelEndpointFormat::TypesafeSystemOne,
        )
    } else {
        (request_type, inbound_format)
    };
    let (requested_model, gemini_batch) = if inbound_format == ChannelEndpointFormat::GeminiEmbeddings
    {
        let model = extract_gemini_embedding_model(forwarded_path).ok_or_else(|| {
            "Gemini embedding path must name a model: /v1beta/models/{model}:embedContent or :batchEmbedContents"
                .to_string()
        })?;
        let batch =
            forwarded_path.ends_with(":batchEmbedContents") || raw_body.get("requests").is_some();
        (model, batch)
    } else {
        let model = extract_model_from_json_value(&raw_body)
            .ok_or_else(|| "model is required".to_string())?;
        (model, false)
    };
    match request_type {
        GatewayRequestType::SystemOne => {
            if raw_body.get("stream").and_then(Value::as_bool) == Some(true) {
                return Err("streaming is not supported for systemone requests".to_string());
            }
        }
        GatewayRequestType::Decisions => {
            if raw_body.get("stream").and_then(Value::as_bool) == Some(true) {
                return Err("streaming is not supported for decisions requests".to_string());
            }
        }
        GatewayRequestType::Embedding => {
            validate_embedding_inbound(&raw_body, inbound_format, gemini_batch)?;
        }
        GatewayRequestType::Rerank => {
            raw_body
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|query| !query.is_empty())
                .ok_or_else(|| "query is required".to_string())?;
            raw_body
                .get("documents")
                .and_then(Value::as_array)
                .filter(|documents| !documents.is_empty())
                .ok_or_else(|| "documents are required".to_string())?;
        }
        GatewayRequestType::Video => match inbound_format {
            ChannelEndpointFormat::OpenAiVideo => {
                let prompt = raw_body
                    .get("prompt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let has_content = raw_body
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty());
                if prompt.is_empty() && !has_content {
                    return Err("prompt is required".to_string());
                }
            }
            ChannelEndpointFormat::SeedanceVideo => {
                let has_content = raw_body
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty());
                if !has_content {
                    return Err("content is required".to_string());
                }
            }
            _ => {}
        },
        _ => {}
    }
    let stream_requested = request_type == GatewayRequestType::ImageGeneration
        && raw_body.get("stream").and_then(Value::as_bool) == Some(true);
    Ok(InboundNonChatRequest {
        request_type,
        inbound_format,
        body_format: InboundBodyFormat::Json,
        raw_body,
        requested_model,
        gemini_batch,
        stream_requested,
        speech_stream_format: None,
    })
}

fn parse_form_bool(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "false" | "0" | "no" => Ok(false),
        "true" | "1" | "yes" => Ok(true),
        other => Err(format!("invalid stream value: \"{other}\"")),
    }
}

fn parse_audio_speech_inbound(request: &DebugHttpRequest) -> Result<InboundNonChatRequest, String> {
    if header_value(&request.headers, "content-type")
        .is_some_and(is_multipart_form_data)
    {
        return Err("audio speech requests must use application/json".to_string());
    }
    let raw_body: Value = serde_json::from_slice(&request.body)
        .map_err(|error| format!("request body is not valid JSON: {error}"))?;
    if !raw_body.is_object() {
        return Err("request body must be a JSON object".to_string());
    }
    let requested_model = extract_model_from_json_value(&raw_body)
        .ok_or_else(|| "model is required".to_string())?;
    for field in ["input", "voice"] {
        let value = raw_body
            .get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if value.is_empty() {
            return Err(format!("{field} is required"));
        }
    }
    let stream_format_raw = match raw_body.get("stream_format") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.as_str()),
        Some(_) => return Err("stream_format must be a string".to_string()),
    };
    let speech_stream_format = match stream_format_raw.map(str::trim).unwrap_or("") {
        "" => None,
        value if value.eq_ignore_ascii_case("audio") => {
            Some(AudioSpeechStreamFormat::Audio)
        }
        value if value.eq_ignore_ascii_case("sse") => Some(AudioSpeechStreamFormat::Sse),
        other => {
            return Err(format!(
                "unsupported stream_format: \"{other}\" (only \"sse\" and \"audio\" are supported)"
            ))
        }
    };
    Ok(InboundNonChatRequest {
        request_type: GatewayRequestType::AudioSpeech,
        inbound_format: ChannelEndpointFormat::OpenAiAudioSpeech,
        body_format: InboundBodyFormat::Json,
        raw_body,
        requested_model,
        gemini_batch: false,
        stream_requested: speech_stream_format.is_some(),
        speech_stream_format,
    })
}

fn parse_audio_multipart_inbound(
    request: &DebugHttpRequest,
    request_type: GatewayRequestType,
    inbound_format: ChannelEndpointFormat,
) -> Result<InboundNonChatRequest, String> {
    let content_type = header_value(&request.headers, "content-type").ok_or_else(|| {
        "Content-Type multipart/form-data with a boundary is required".to_string()
    })?;
    let parts = parse_multipart_parts(content_type, &request.body)?;
    let requested_model = multipart_field_from_parts(&parts, &request.body, "model")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "model is required".to_string())?;
    if !multipart_has_non_empty_part(&parts, &request.body, &["file"]) {
        return Err("file is required".to_string());
    }
    let stream_requested = match multipart_field_from_parts(&parts, &request.body, "stream") {
        Some(value) => parse_form_bool(&value)?,
        None => false,
    };
    Ok(InboundNonChatRequest {
        request_type,
        inbound_format,
        body_format: InboundBodyFormat::Multipart {
            content_type: content_type.to_string(),
        },
        raw_body: json!({}),
        requested_model,
        gemini_batch: false,
        stream_requested,
        speech_stream_format: None,
    })
}

fn parse_image_edit_inbound(
    request: &DebugHttpRequest,
    inbound_format: ChannelEndpointFormat,
) -> Result<InboundNonChatRequest, String> {
    let content_type = header_value(&request.headers, "content-type");
    if let Some(content_type) = content_type.filter(|value| is_multipart_form_data(value)) {
        let parts = parse_multipart_parts(content_type, &request.body)?;
        let requested_model = multipart_field_from_parts(&parts, &request.body, "model")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "model is required".to_string())?;
        let has_prompt = multipart_field_from_parts(&parts, &request.body, "prompt")
            .is_some_and(|value| !value.trim().is_empty());
        if !has_prompt {
            return Err("prompt is required".to_string());
        }
        if !multipart_has_non_empty_part(&parts, &request.body, &["image", "image[]"]) {
            return Err(
                "at least one image part ('image' or 'image[]') is required".to_string(),
            );
        }
        let stream_requested = match multipart_field_from_parts(&parts, &request.body, "stream") {
            Some(value) => parse_form_bool(&value)?,
            None => false,
        };
        return Ok(InboundNonChatRequest {
            request_type: GatewayRequestType::ImageEdit,
            inbound_format,
            body_format: InboundBodyFormat::Multipart {
                content_type: content_type.to_string(),
            },
            raw_body: json!({}),
            requested_model,
            gemini_batch: false,
            stream_requested,
            speech_stream_format: None,
        });
    }
    let raw_body: Value = serde_json::from_slice(&request.body)
        .map_err(|error| format!("request body is not valid JSON: {error}"))?;
    if !raw_body.is_object() {
        return Err("request body must be a JSON object".to_string());
    }
    let requested_model = extract_model_from_json_value(&raw_body)
        .ok_or_else(|| "model is required".to_string())?;
    let prompt = raw_body
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if prompt.is_empty() {
        return Err("prompt is required".to_string());
    }
    let stream_requested = raw_body.get("stream").and_then(Value::as_bool) == Some(true);
    Ok(InboundNonChatRequest {
        request_type: GatewayRequestType::ImageEdit,
        inbound_format,
        body_format: InboundBodyFormat::Json,
        raw_body,
        requested_model,
        gemini_batch: false,
        stream_requested,
        speech_stream_format: None,
    })
}

fn parse_video_inbound(
    request: &DebugHttpRequest,
    inbound_format: ChannelEndpointFormat,
) -> Result<InboundNonChatRequest, String> {
    if header_value(&request.headers, "content-type").is_some_and(is_multipart_form_data) {
        if inbound_format == ChannelEndpointFormat::OpenAiVideo {
            return parse_openai_video_multipart_inbound(request, inbound_format);
        }
        return Err("Doubao Seedance video requests must use application/json".to_string());
    }
    parse_json_non_chat_inbound(request, GatewayRequestType::Video, inbound_format, "")
}

fn parse_openai_video_multipart_inbound(
    request: &DebugHttpRequest,
    inbound_format: ChannelEndpointFormat,
) -> Result<InboundNonChatRequest, String> {
    let content_type = header_value(&request.headers, "content-type")
        .filter(|value| is_multipart_form_data(value))
        .ok_or_else(|| "Content-Type multipart/form-data with a boundary is required".to_string())?;
    let parts = parse_multipart_parts(content_type, &request.body)?;
    let requested_model = multipart_field_from_parts(&parts, &request.body, "model")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "model is required".to_string())?;
    let has_prompt = multipart_field_from_parts(&parts, &request.body, "prompt")
        .is_some_and(|value| !value.trim().is_empty());
    let has_content = multipart_field_from_parts(&parts, &request.body, "content")
        .and_then(|raw| serde_json::from_str::<Value>(raw.trim()).ok())
        .is_some_and(|value| value.as_array().is_some_and(|items| !items.is_empty()));
    if !has_prompt && !has_content {
        return Err("prompt is required".to_string());
    }
    Ok(InboundNonChatRequest {
        request_type: GatewayRequestType::Video,
        inbound_format,
        body_format: InboundBodyFormat::Multipart {
            content_type: content_type.to_string(),
        },
        raw_body: json!({}),
        requested_model,
        gemini_batch: false,
        stream_requested: false,
        speech_stream_format: None,
    })
}

fn extract_gemini_embedding_model(path: &str) -> Option<String> {
    let marker = "/models/";
    let start = path.find(marker)? + marker.len();
    let rest = &path[start..];
    let model_part = rest
        .strip_suffix(":batchEmbedContents")
        .or_else(|| rest.strip_suffix(":embedContent"))?;
    let model_part = model_part.trim().trim_matches('/');
    if model_part.is_empty() {
        return None;
    }
    let decoded = percent_decode(model_part);
    let normalized = normalize_gemini_model_id(&decoded).trim().to_string();
    (!normalized.is_empty()).then_some(normalized)
}

fn validate_embedding_inbound(
    raw_body: &Value,
    inbound_format: ChannelEndpointFormat,
    gemini_batch: bool,
) -> Result<(), String> {
    if inbound_format == ChannelEndpointFormat::GeminiEmbeddings {
        if gemini_batch {
            let requests = raw_body
                .get("requests")
                .and_then(Value::as_array)
                .filter(|requests| !requests.is_empty())
                .ok_or_else(|| {
                    "Gemini batch embedding request requires a non-empty 'requests' array"
                        .to_string()
                })?;
            if requests.iter().any(|request| !request.is_object()) {
                return Err("Gemini batch embedding requests must be objects".to_string());
            }
            return Ok(());
        }
        if raw_body.get("content").and_then(Value::as_object).is_none() {
            return Err("Gemini embedding request requires a 'content' object".to_string());
        }
        return Ok(());
    }
    let input = raw_body
        .get("input")
        .ok_or_else(|| "input is required".to_string())?;
    validate_embedding_input(input)
}

fn validate_embedding_input(input: &Value) -> Result<(), String> {
    match input {
        Value::String(text) => {
            if text.trim().is_empty() {
                return Err("input cannot be an empty string".to_string());
            }
            Ok(())
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err("input cannot be an empty array".to_string());
            }
            for (index, item) in items.iter().enumerate() {
                match item {
                    Value::String(text) if !text.trim().is_empty() => {}
                    Value::Number(number) if number.is_u64() => {}
                    Value::Array(tokens)
                        if !tokens.is_empty()
                            && tokens.iter().all(|token| {
                                token.as_u64().is_some() || token.as_i64().is_some()
                            }) => {}
                    _ => {
                        return Err(format!(
                            "input[{index}] must be a non-empty string or a token array"
                        ))
                    }
                }
            }
            Ok(())
        }
        _ => Err("input must be a string or an array of strings".to_string()),
    }
}

// ---- Request adaptation -----------------------------------------------------

#[derive(Debug, Clone)]
enum PreparedRequestBody {
    Json(Value),
    Multipart {
        content_type: String,
        body: Vec<u8>,
    },
}

/// How the successful upstream answer has to be translated back into the
/// shape the inbound request used.
enum NonChatResponseBridge {
    /// A Decisions request was translated to System One questions.
    DecisionsToSystemOne(Vec<DecisionQuestionSpec>),
    /// A System One request was translated to Decisions questions.
    SystemOneToDecisions(Vec<String>),
}

struct PreparedNonChatUpstream {
    body: PreparedRequestBody,
    response_bridge: Option<NonChatResponseBridge>,
}

/// Build the outgoing upstream body for one non-chat request, including the
/// Decisions <-> System One cross-protocol bridge.
fn prepare_non_chat_upstream(
    inbound: &InboundNonChatRequest,
    raw_request_body: &[u8],
    upstream_format: ChannelEndpointFormat,
    upstream_model: &str,
    supports_systemone_images: bool,
) -> Result<PreparedNonChatUpstream, String> {
    match (inbound.request_type, upstream_format) {
        (GatewayRequestType::Decisions, ChannelEndpointFormat::TypesafeSystemOne) => {
            let (body, specs) = decisions_bridge::decisions_to_system_one_request(
                &inbound.raw_body,
                upstream_model,
                supports_systemone_images,
            )?;
            Ok(PreparedNonChatUpstream {
                body: PreparedRequestBody::Json(body),
                response_bridge: Some(NonChatResponseBridge::DecisionsToSystemOne(specs)),
            })
        }
        (GatewayRequestType::SystemOne, ChannelEndpointFormat::OpenAiDecisions) => {
            let (mut body, keys) =
                decisions_bridge::system_one_to_decisions_request(&inbound.raw_body)?;
            if let Some(object) = body.as_object_mut() {
                object.insert(
                    "model".to_string(),
                    Value::String(upstream_model.to_string()),
                );
            }
            Ok(PreparedNonChatUpstream {
                body: PreparedRequestBody::Json(body),
                response_bridge: Some(NonChatResponseBridge::SystemOneToDecisions(keys)),
            })
        }
        _ => Ok(PreparedNonChatUpstream {
            body: build_upstream_body(
                inbound,
                raw_request_body,
                upstream_format,
                upstream_model,
            )?,
            response_bridge: None,
        }),
    }
}

fn build_upstream_body(
    inbound: &InboundNonChatRequest,
    raw_request_body: &[u8],
    upstream_format: ChannelEndpointFormat,
    upstream_model: &str,
) -> Result<PreparedRequestBody, String> {
    if inbound.request_type == GatewayRequestType::Embedding {
        return build_embedding_upstream_body(inbound, upstream_format, upstream_model)
            .map(PreparedRequestBody::Json);
    }
    if inbound.request_type == GatewayRequestType::Video {
        return build_video_upstream_body(
            inbound,
            raw_request_body,
            upstream_format,
            upstream_model,
        );
    }
    match &inbound.body_format {
        InboundBodyFormat::Json => {
            let mut body = inbound.raw_body.clone();
            let object = body
                .as_object_mut()
                .ok_or_else(|| "request body must be a JSON object".to_string())?;
            object.insert(
                "model".to_string(),
                Value::String(upstream_model.to_string()),
            );
            Ok(PreparedRequestBody::Json(body))
        }
        InboundBodyFormat::Multipart { content_type } => {
            let body = if upstream_model == inbound.requested_model {
                raw_request_body.to_vec()
            } else {
                rewrite_multipart_text_field(
                    content_type,
                    raw_request_body,
                    "model",
                    upstream_model,
                )
                .ok_or_else(|| "multipart request is missing a text 'model' field".to_string())?
            };
            Ok(PreparedRequestBody::Multipart {
                content_type: content_type.clone(),
                body,
            })
        }
    }
}

// ---- Video request adaptation ----------------------------------------------

#[derive(Debug, Default)]
struct OpenAiVideoInput {
    prompt: Option<String>,
    content: Option<Vec<Value>>,
    input_reference: Option<String>,
    seconds: Option<Value>,
    size: Option<String>,
    ratio: Option<String>,
    resolution: Option<String>,
    service_tier: Option<String>,
    execution_expires_after: Option<Value>,
    frames: Option<Value>,
    seed: Option<Value>,
    generate_audio: Option<Value>,
    camera_fixed: Option<Value>,
    watermark: Option<Value>,
    draft: Option<Value>,
}

fn build_video_upstream_body(
    inbound: &InboundNonChatRequest,
    raw_request_body: &[u8],
    upstream_format: ChannelEndpointFormat,
    upstream_model: &str,
) -> Result<PreparedRequestBody, String> {
    if !matches!(
        inbound.inbound_format,
        ChannelEndpointFormat::OpenAiVideo | ChannelEndpointFormat::SeedanceVideo
    ) || !matches!(
        upstream_format,
        ChannelEndpointFormat::OpenAiVideo | ChannelEndpointFormat::SeedanceVideo
    ) {
        return Err(format!(
            "Unsupported video protocol '{}'",
            upstream_format.protocol()
        ));
    }
    if inbound.inbound_format == upstream_format {
        return match &inbound.body_format {
            InboundBodyFormat::Json => {
                let mut body = inbound.raw_body.clone();
                let object = body
                    .as_object_mut()
                    .ok_or_else(|| "request body must be a JSON object".to_string())?;
                object.insert(
                    "model".to_string(),
                    Value::String(upstream_model.to_string()),
                );
                Ok(PreparedRequestBody::Json(body))
            }
            InboundBodyFormat::Multipart { content_type } => {
                let body = if upstream_model == inbound.requested_model {
                    raw_request_body.to_vec()
                } else {
                    rewrite_multipart_text_field(
                        content_type,
                        raw_request_body,
                        "model",
                        upstream_model,
                    )
                    .ok_or_else(|| {
                        "multipart request is missing a text 'model' field".to_string()
                    })?
                };
                Ok(PreparedRequestBody::Multipart {
                    content_type: content_type.clone(),
                    body,
                })
            }
        };
    }
    match (inbound.inbound_format, upstream_format) {
        (ChannelEndpointFormat::OpenAiVideo, ChannelEndpointFormat::SeedanceVideo) => {
            build_seedance_video_body_from_openai(
                inbound,
                raw_request_body,
                upstream_model,
            )
            .map(PreparedRequestBody::Json)
        }
        (ChannelEndpointFormat::SeedanceVideo, ChannelEndpointFormat::OpenAiVideo) => {
            build_openai_video_body_from_seedance(inbound, upstream_model)
                .map(PreparedRequestBody::Json)
        }
        _ => Err(format!(
            "Unsupported video protocol conversion from '{}' to '{}'",
            inbound.inbound_format.protocol(),
            upstream_format.protocol()
        )),
    }
}

fn collect_openai_video_json_input(raw: &Value) -> OpenAiVideoInput {
    let extra = raw.get("extra_body").and_then(Value::as_object);
    let field = |name: &str| -> Option<&Value> {
        raw.get(name)
            .filter(|value| !value.is_null())
            .or_else(|| {
                extra
                    .and_then(|object| object.get(name))
                    .filter(|value| !value.is_null())
            })
    };
    let string_field = |name: &str| field(name).and_then(Value::as_str).map(str::to_string);
    let array_field = |name: &str| field(name).and_then(Value::as_array).cloned();
    OpenAiVideoInput {
        prompt: string_field("prompt"),
        content: array_field("content"),
        input_reference: string_field("input_reference"),
        seconds: field("seconds").cloned(),
        size: string_field("size"),
        ratio: string_field("ratio"),
        resolution: string_field("resolution"),
        service_tier: string_field("service_tier"),
        execution_expires_after: field("execution_expires_after").cloned(),
        frames: field("frames").cloned(),
        seed: field("seed").cloned(),
        generate_audio: field("generate_audio").cloned(),
        camera_fixed: field("camera_fixed").cloned(),
        watermark: field("watermark").cloned(),
        draft: field("draft").cloned(),
    }
}

fn collect_openai_video_multipart_input(
    inbound: &InboundNonChatRequest,
    raw_request_body: &[u8],
) -> Result<OpenAiVideoInput, String> {
    let InboundBodyFormat::Multipart { content_type } = &inbound.body_format else {
        return Err("multipart body is required".to_string());
    };
    let parts = parse_multipart_parts(content_type, raw_request_body)?;
    let text = |name: &str| multipart_field_from_parts(&parts, raw_request_body, name);
    let non_empty = |name: &str| {
        text(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let integer_field = |name: &str| -> Result<Option<Value>, String> {
        let Some(raw) = non_empty(name) else {
            return Ok(None);
        };
        let parsed = raw
            .parse::<i64>()
            .map_err(|_| format!("{name} must be an integer"))?;
        Ok(Some(json!(parsed)))
    };
    let bool_field = |name: &str| -> Result<Option<Value>, String> {
        let Some(raw) = non_empty(name) else {
            return Ok(None);
        };
        match raw.to_ascii_lowercase().as_str() {
            "true" | "1" => Ok(Some(Value::Bool(true))),
            "false" | "0" => Ok(Some(Value::Bool(false))),
            _ => Err(format!("{name} must be a boolean")),
        }
    };
    let content = match non_empty("content") {
        Some(raw) => {
            let value: Value = serde_json::from_str(&raw)
                .map_err(|error| format!("content must be a JSON array: {error}"))?;
            if !value.is_array() {
                return Err("content must be a JSON array".to_string());
            }
            Some(value.as_array().cloned().unwrap_or_default())
        }
        None => None,
    };
    let mut input_reference = non_empty("input_reference");
    if let Some(reference_part) = parts.iter().find(|part| {
        part.name.as_deref() == Some("input_reference")
            && !part.content(raw_request_body).is_empty()
            && (part.filename.is_some() || part.content_type.is_some())
    }) {
        let bytes = reference_part.content(raw_request_body);
        let media_type = reference_part
            .content_type
            .as_deref()
            .map(|value| value.split(';').next().unwrap_or(value).trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| detect_image_media_type(bytes).to_string());
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        input_reference = Some(format!("data:{media_type};base64,{encoded}"));
    }
    Ok(OpenAiVideoInput {
        prompt: text("prompt"),
        content,
        input_reference,
        seconds: non_empty("seconds").map(Value::String),
        size: non_empty("size"),
        ratio: non_empty("ratio"),
        resolution: non_empty("resolution"),
        service_tier: non_empty("service_tier"),
        execution_expires_after: integer_field("execution_expires_after")?,
        frames: integer_field("frames")?,
        seed: integer_field("seed")?,
        generate_audio: bool_field("generate_audio")?,
        camera_fixed: bool_field("camera_fixed")?,
        watermark: bool_field("watermark")?,
        draft: bool_field("draft")?,
    })
}

fn detect_image_media_type(data: &[u8]) -> &'static str {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if data.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/png"
    }
}

fn openai_video_content(input: &OpenAiVideoInput) -> Result<Vec<Value>, String> {
    if let Some(content) = input.content.as_ref().filter(|items| !items.is_empty()) {
        for item in content {
            if !item.is_object() {
                return Err("content items must be JSON objects".to_string());
            }
        }
        return Ok(content.clone());
    }
    let prompt = input.prompt.as_deref().map(str::trim).unwrap_or("");
    if prompt.is_empty() {
        return Err("prompt is required".to_string());
    }
    let mut content = vec![json!({"type": "text", "text": input.prompt.as_deref().unwrap_or("")})];
    if let Some(reference) = input
        .input_reference
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        content.push(json!({
            "type": "image_url",
            "image_url": {"url": reference},
            "role": "first_frame",
        }));
    }
    Ok(content)
}

fn parse_openai_seconds_duration(seconds: Option<&Value>) -> Result<Option<i64>, String> {
    let Some(value) = seconds else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::Number(number) => {
            let parsed = number
                .as_f64()
                .ok_or_else(|| "seconds must be a number".to_string())?;
            Ok(Some(parsed.round() as i64))
        }
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            let parsed = text
                .parse::<f64>()
                .map_err(|_| "seconds must be a number".to_string())?;
            Ok(Some(parsed.round() as i64))
        }
        _ => Err("seconds must be a number".to_string()),
    }
}

fn map_openai_size_to_seedance(size: &str) -> Option<(&'static str, &'static str)> {
    let lower = size.trim().to_ascii_lowercase();
    let (width, height) = lower.split_once('x')?;
    let width: u32 = width.trim().parse().ok()?;
    let height: u32 = height.trim().parse().ok()?;
    match (width, height) {
        (1280, 720) => Some(("16:9", "720p")),
        (720, 1280) => Some(("9:16", "720p")),
        (1920, 1080) => Some(("16:9", "1080p")),
        (1080, 1920) => Some(("9:16", "1080p")),
        (1024, 1024) | (720, 720) => Some(("1:1", "720p")),
        (1080, 1080) => Some(("1:1", "1080p")),
        (640, 480) => Some(("4:3", "480p")),
        (480, 640) => Some(("3:4", "480p")),
        _ => None,
    }
}

fn map_seedance_to_openai_size(ratio: &str, resolution: &str) -> Option<&'static str> {
    let ratio = ratio.trim().to_ascii_lowercase();
    let resolution = resolution.trim().to_ascii_lowercase();
    match (ratio.as_str(), resolution.as_str()) {
        ("16:9", "720p") => Some("1280x720"),
        ("9:16", "720p") => Some("720x1280"),
        ("16:9", "1080p") => Some("1920x1080"),
        ("9:16", "1080p") => Some("1080x1920"),
        ("4:3", "480p") => Some("640x480"),
        ("3:4", "480p") => Some("480x640"),
        ("1:1", "720p") => Some("720x720"),
        ("1:1", "1080p") => Some("1080x1080"),
        _ => None,
    }
}

fn build_seedance_video_body_from_openai(
    inbound: &InboundNonChatRequest,
    raw_request_body: &[u8],
    upstream_model: &str,
) -> Result<Value, String> {
    let input = match &inbound.body_format {
        InboundBodyFormat::Json => collect_openai_video_json_input(&inbound.raw_body),
        InboundBodyFormat::Multipart { .. } => {
            collect_openai_video_multipart_input(inbound, raw_request_body)?
        }
    };
    let content = openai_video_content(&input)?;
    let mut body = Map::new();
    body.insert(
        "model".to_string(),
        Value::String(upstream_model.to_string()),
    );
    body.insert("content".to_string(), Value::Array(content));
    if let Some(duration) = parse_openai_seconds_duration(input.seconds.as_ref())? {
        body.insert("duration".to_string(), json!(duration));
    }
    let explicit_ratio = input
        .ratio
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let explicit_resolution = input
        .resolution
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (ratio, resolution) = if explicit_ratio.is_none() && explicit_resolution.is_none() {
        match input
            .size
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(size) => {
                let (ratio, resolution) = map_openai_size_to_seedance(size).ok_or_else(|| {
                    format!(
                        "size \"{size}\" cannot be mapped to ratio/resolution, please set ratio and resolution"
                    )
                })?;
                (Some(ratio.to_string()), Some(resolution.to_string()))
            }
            None => (None, None),
        }
    } else {
        (
            explicit_ratio.map(str::to_string),
            explicit_resolution.map(str::to_string),
        )
    };
    if let Some(ratio) = ratio {
        body.insert("ratio".to_string(), Value::String(ratio));
    }
    if let Some(resolution) = resolution {
        body.insert("resolution".to_string(), Value::String(resolution));
    }
    for (key, value) in [
        ("frames", input.frames.as_ref()),
        ("seed", input.seed.as_ref()),
        ("generate_audio", input.generate_audio.as_ref()),
        ("camera_fixed", input.camera_fixed.as_ref()),
        ("watermark", input.watermark.as_ref()),
        ("draft", input.draft.as_ref()),
        ("execution_expires_after", input.execution_expires_after.as_ref()),
    ] {
        if let Some(value) = value.filter(|value| !value.is_null()) {
            body.insert(key.to_string(), value.clone());
        }
    }
    if let Some(service_tier) = input
        .service_tier
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        body.insert(
            "service_tier".to_string(),
            Value::String(service_tier.to_string()),
        );
    }
    Ok(Value::Object(body))
}

fn seedance_content_prompt(content: &[Value]) -> Result<String, String> {
    let mut texts = Vec::new();
    for item in content {
        if !item.is_object() {
            return Err("content items must be JSON objects".to_string());
        }
        if item.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    texts.push(text.to_string());
                }
            }
        }
    }
    Ok(texts.join("\n"))
}

fn first_seedance_image_url(content: &[Value]) -> Option<String> {
    content.iter().find_map(|item| {
        if item.get("type").and_then(Value::as_str) != Some("image_url") {
            return None;
        }
        let raw = item.get("image_url")?;
        let url = raw
            .as_str()
            .or_else(|| raw.get("url").and_then(Value::as_str))?;
        let url = url.trim();
        (!url.is_empty()).then(|| url.to_string())
    })
}

fn parse_seedance_duration(duration: Option<&Value>) -> Result<Option<i64>, String> {
    let Some(value) = duration else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                return Ok(Some(integer));
            }
            let parsed = number
                .as_f64()
                .ok_or_else(|| "duration must be a number".to_string())?;
            Ok(Some(parsed.round() as i64))
        }
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            if let Ok(integer) = text.parse::<i64>() {
                return Ok(Some(integer));
            }
            let parsed = text
                .parse::<f64>()
                .map_err(|_| "duration must be a number".to_string())?;
            Ok(Some(parsed.round() as i64))
        }
        _ => Err("duration must be a number".to_string()),
    }
}

fn build_openai_video_body_from_seedance(
    inbound: &InboundNonChatRequest,
    upstream_model: &str,
) -> Result<Value, String> {
    let content = inbound
        .raw_body
        .get("content")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| "content is required".to_string())?;
    let prompt = seedance_content_prompt(content)?;
    if prompt.trim().is_empty() {
        return Err("content must include a non-empty text item".to_string());
    }
    let mut body = Map::new();
    body.insert(
        "model".to_string(),
        Value::String(upstream_model.to_string()),
    );
    body.insert("prompt".to_string(), Value::String(prompt));
    if let Some(input_reference) = first_seedance_image_url(content) {
        body.insert(
            "input_reference".to_string(),
            Value::String(input_reference),
        );
    }
    if let Some(duration) = parse_seedance_duration(inbound.raw_body.get("duration"))? {
        body.insert("seconds".to_string(), Value::String(duration.to_string()));
    }
    let ratio = inbound
        .raw_body
        .get("ratio")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let resolution = inbound
        .raw_body
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let (Some(ratio), Some(resolution)) = (ratio, resolution) {
        if let Some(size) = map_seedance_to_openai_size(ratio, resolution) {
            body.insert("size".to_string(), Value::String(size.to_string()));
        }
    }
    if let Some(service_tier) = inbound
        .raw_body
        .get("service_tier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        body.insert(
            "service_tier".to_string(),
            Value::String(service_tier.to_string()),
        );
    }
    if let Some(expires) = inbound
        .raw_body
        .get("execution_expires_after")
        .filter(|value| !value.is_null())
    {
        body.insert("execution_expires_after".to_string(), expires.clone());
    }
    Ok(Value::Object(body))
}

fn build_embedding_upstream_body(
    inbound: &InboundNonChatRequest,
    upstream_format: ChannelEndpointFormat,
    upstream_model: &str,
) -> Result<Value, String> {
    match upstream_format {
        ChannelEndpointFormat::GeminiEmbeddings => {
            build_gemini_embedding_request(inbound, upstream_model)
        }
        ChannelEndpointFormat::OpenAiEmbeddings => {
            build_openai_jina_embedding_request(inbound, upstream_model, false)
        }
        ChannelEndpointFormat::JinaEmbeddings => {
            build_openai_jina_embedding_request(inbound, upstream_model, true)
        }
        other => Err(format!(
            "Unsupported embedding protocol '{}'",
            other.protocol()
        )),
    }
}

fn gemini_batch_for_upstream(
    inbound: &InboundNonChatRequest,
    upstream_format: ChannelEndpointFormat,
) -> bool {
    if upstream_format != ChannelEndpointFormat::GeminiEmbeddings {
        return false;
    }
    if inbound.inbound_format == ChannelEndpointFormat::GeminiEmbeddings {
        return inbound.gemini_batch;
    }
    inbound
        .raw_body
        .get("input")
        .map(embedding_text_count)
        .unwrap_or(0)
        > 1
}

fn embedding_text_count(input: &Value) -> usize {
    match input {
        Value::String(text) if !text.trim().is_empty() => 1,
        Value::Array(items) => items
            .iter()
            .filter(|item| item.as_str().is_some_and(|text| !text.trim().is_empty()))
            .count(),
        _ => 0,
    }
}

fn build_gemini_embedding_request(
    inbound: &InboundNonChatRequest,
    upstream_model: &str,
) -> Result<Value, String> {
    let model_ref = format!("models/{upstream_model}");
    if inbound.inbound_format == ChannelEndpointFormat::GeminiEmbeddings {
        let mut body = inbound.raw_body.clone();
        let object = body
            .as_object_mut()
            .ok_or_else(|| "request body must be a JSON object".to_string())?;
        if inbound.gemini_batch {
            let requests = object
                .get_mut("requests")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| {
                    "Gemini batch embedding request requires a 'requests' array".to_string()
                })?;
            if requests.is_empty() {
                return Err(
                    "Gemini batch embedding request 'requests' cannot be empty".to_string(),
                );
            }
            for request in requests {
                let request_object = request.as_object_mut().ok_or_else(|| {
                    "Gemini batch embedding requests must be objects".to_string()
                })?;
                request_object.insert(
                    "model".to_string(),
                    Value::String(model_ref.clone()),
                );
            }
        } else {
            if object.get("content").and_then(Value::as_object).is_none() {
                return Err("Gemini embedding request requires a 'content' object".to_string());
            }
            object.insert("model".to_string(), Value::String(model_ref.clone()));
        }
        return Ok(body);
    }
    let input = inbound
        .raw_body
        .get("input")
        .ok_or_else(|| "input is required".to_string())?;
    let texts = embedding_texts_for_gemini(input)?;
    let task = inbound
        .raw_body
        .get("task")
        .and_then(Value::as_str)
        .and_then(map_embedding_task_type_to_gemini);
    let dimensions = inbound
        .raw_body
        .get("dimensions")
        .and_then(json_u64_value);
    let build_entry = |text: &str| -> Value {
        let mut object = Map::new();
        object.insert(
            "model".to_string(),
            Value::String(model_ref.clone()),
        );
        object.insert(
            "content".to_string(),
            json!({"parts": [{"text": text}]}),
        );
        if let Some(task_type) = task {
            object.insert(
                "taskType".to_string(),
                Value::String(task_type.to_string()),
            );
        }
        if let Some(dimensions) = dimensions {
            object.insert("outputDimensionality".to_string(), json!(dimensions));
        }
        Value::Object(object)
    };
    if texts.len() > 1 {
        Ok(json!({
            "requests": texts.iter().map(|text| build_entry(text)).collect::<Vec<_>>()
        }))
    } else {
        Ok(build_entry(texts.first().map(String::as_str).unwrap_or_default()))
    }
}

fn build_openai_jina_embedding_request(
    inbound: &InboundNonChatRequest,
    upstream_model: &str,
    jina: bool,
) -> Result<Value, String> {
    if inbound.inbound_format == ChannelEndpointFormat::GeminiEmbeddings {
        let (texts, task_type, dimensions) =
            gemini_embedding_texts_and_options(&inbound.raw_body, inbound.gemini_batch)?;
        let input = if inbound.gemini_batch {
            Value::Array(texts.into_iter().map(Value::String).collect())
        } else {
            Value::String(texts.into_iter().next().unwrap_or_default())
        };
        let mut object = Map::new();
        object.insert(
            "model".to_string(),
            Value::String(upstream_model.to_string()),
        );
        object.insert("input".to_string(), input);
        if jina {
            let task = task_type
                .as_deref()
                .and_then(map_gemini_task_type_to_jina)
                .unwrap_or("text-matching");
            object.insert("task".to_string(), Value::String(task.to_string()));
        }
        if let Some(dimensions) = dimensions {
            object.insert("dimensions".to_string(), json!(dimensions));
        }
        return Ok(Value::Object(object));
    }
    let raw = &inbound.raw_body;
    let input = raw
        .get("input")
        .cloned()
        .ok_or_else(|| "input is required".to_string())?;
    let mut object = Map::new();
    object.insert(
        "model".to_string(),
        Value::String(upstream_model.to_string()),
    );
    object.insert("input".to_string(), input);
    for field in ["dimensions", "encoding_format", "user"] {
        if let Some(value) = raw.get(field).filter(|value| !value.is_null()) {
            object.insert(field.to_string(), value.clone());
        }
    }
    if jina {
        let task = raw
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|task| !task.is_empty())
            .unwrap_or("text-matching");
        object.insert("task".to_string(), Value::String(task.to_string()));
    }
    Ok(Value::Object(object))
}

fn embedding_texts_for_gemini(input: &Value) -> Result<Vec<String>, String> {
    match input {
        Value::String(text) => {
            if text.trim().is_empty() {
                return Err("input cannot be an empty string".to_string());
            }
            Ok(vec![text.clone()])
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err("input cannot be an empty array".to_string());
            }
            if items.iter().all(Value::is_string) {
                let mut texts = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let text = item.as_str().unwrap_or_default();
                    if text.trim().is_empty() {
                        return Err(format!("input[{index}] cannot be empty"));
                    }
                    texts.push(text.to_string());
                }
                return Ok(texts);
            }
            if items
                .iter()
                .all(|item| item.is_number() || item.is_array())
            {
                return Err(
                    "Gemini embeddings do not support token array inputs".to_string(),
                );
            }
            Err("embedding input must be a string or an array of strings".to_string())
        }
        _ => Err("embedding input must be a string or an array of strings".to_string()),
    }
}

fn gemini_embedding_texts_and_options(
    value: &Value,
    batch: bool,
) -> Result<(Vec<String>, Option<String>, Option<u64>), String> {
    if batch {
        let requests = value
            .get("requests")
            .and_then(Value::as_array)
            .ok_or_else(|| "Gemini batch embedding request requires a 'requests' array".to_string())?;
        if requests.is_empty() {
            return Err("Gemini batch embedding request 'requests' cannot be empty".to_string());
        }
        let mut texts = Vec::with_capacity(requests.len());
        let mut task_type: Option<String> = None;
        let mut dimensions: Option<u64> = None;
        for (index, request) in requests.iter().enumerate() {
            if !request.is_object() {
                return Err(format!("Gemini batch embedding requests[{index}] must be an object"));
            }
            texts.push(extract_gemini_content_text(request.get("content"))?);
            if task_type.is_none() {
                task_type = request
                    .get("taskType")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|task| !task.is_empty())
                    .map(str::to_string);
            }
            if dimensions.is_none() {
                dimensions = request.get("outputDimensionality").and_then(json_u64_value);
            }
        }
        Ok((texts, task_type, dimensions))
    } else {
        let text = extract_gemini_content_text(value.get("content"))?;
        let task_type = value
            .get("taskType")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|task| !task.is_empty())
            .map(str::to_string);
        let dimensions = value.get("outputDimensionality").and_then(json_u64_value);
        Ok((vec![text], task_type, dimensions))
    }
}

fn extract_gemini_content_text(content: Option<&Value>) -> Result<String, String> {
    let parts = content
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
        .ok_or_else(|| "Gemini embedding request is missing content.parts".to_string())?;
    let mut texts = Vec::new();
    for part in parts {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                texts.push(text.to_string());
            }
        }
    }
    if texts.is_empty() {
        return Err(
            "Gemini embedding content must include at least one non-empty text part".to_string(),
        );
    }
    Ok(texts.join("\n"))
}

fn json_u64_value(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse::<u64>().ok())
}

fn map_embedding_task_type_to_gemini(task: &str) -> Option<&'static str> {
    match task.trim().to_ascii_lowercase().as_str() {
        "retrieval.query" | "retrieval_query" => Some("RETRIEVAL_QUERY"),
        "retrieval.passage" | "retrieval_document" => Some("RETRIEVAL_DOCUMENT"),
        "semantic_similarity" | "text-matching" => Some("SEMANTIC_SIMILARITY"),
        "classification" => Some("CLASSIFICATION"),
        "clustering" => Some("CLUSTERING"),
        "question_answering" => Some("QUESTION_ANSWERING"),
        "fact_verification" => Some("FACT_VERIFICATION"),
        "code_retrieval_query" => Some("CODE_RETRIEVAL_QUERY"),
        _ => None,
    }
}

fn map_gemini_task_type_to_jina(task_type: &str) -> Option<&'static str> {
    match task_type.trim().to_ascii_uppercase().as_str() {
        "RETRIEVAL_QUERY" => Some("retrieval.query"),
        "RETRIEVAL_DOCUMENT" => Some("retrieval.passage"),
        "SEMANTIC_SIMILARITY" => Some("semantic_similarity"),
        "CLASSIFICATION" => Some("classification"),
        "CLUSTERING" => Some("clustering"),
        "QUESTION_ANSWERING" => Some("question_answering"),
        "FACT_VERIFICATION" => Some("fact_verification"),
        "CODE_RETRIEVAL_QUERY" => Some("code_retrieval_query"),
        _ => None,
    }
}

// ---- Upstream URL construction ---------------------------------------------

fn is_version_segment(segment: &str) -> bool {
    let Some(rest) = segment.strip_prefix('v') else {
        return false;
    };
    let digit_count = rest.chars().take_while(|character| character.is_ascii_digit()).count();
    if digit_count == 0 {
        return false;
    }
    let rest = &rest[digit_count..];
    if rest.is_empty() {
        return true;
    }
    for label in ["alpha", "beta"] {
        if let Some(tail) = rest.strip_prefix(label) {
            return tail.is_empty() || tail.chars().all(|character| character.is_ascii_digit());
        }
    }
    false
}

fn encode_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn default_non_chat_path(
    format: ChannelEndpointFormat,
    request_type: GatewayRequestType,
    upstream_model: &str,
    gemini_batch: bool,
) -> Option<String> {
    let path = match format {
        ChannelEndpointFormat::OpenAiEmbeddings | ChannelEndpointFormat::JinaEmbeddings => {
            "/v1/embeddings".to_string()
        }
        ChannelEndpointFormat::GeminiEmbeddings => {
            let action = if gemini_batch {
                "batchEmbedContents"
            } else {
                "embedContent"
            };
            format!(
                "/v1beta/models/{}:{action}",
                encode_path_segment(upstream_model)
            )
        }
        ChannelEndpointFormat::JinaRerank => "/v1/rerank".to_string(),
        ChannelEndpointFormat::TypesafeSystemOne => "/v1/systemone".to_string(),
        ChannelEndpointFormat::OpenAiDecisions => "/v1/decisions".to_string(),
        ChannelEndpointFormat::OpenAiImageGeneration => "/v1/images/generations".to_string(),
        ChannelEndpointFormat::OpenAiImageEdit => "/v1/images/edits".to_string(),
        ChannelEndpointFormat::OpenAiVideo => "/v1/videos".to_string(),
        ChannelEndpointFormat::SeedanceVideo => {
            "/api/v3/contents/generations/tasks".to_string()
        }
        ChannelEndpointFormat::OpenAiAudioSpeech => "/v1/audio/speech".to_string(),
        ChannelEndpointFormat::OpenAiAudioTranscriptions => {
            "/v1/audio/transcriptions".to_string()
        }
        ChannelEndpointFormat::OpenAiAudioTranslations => {
            "/v1/audio/translations".to_string()
        }
        ChannelEndpointFormat::OpenAiChat
        | ChannelEndpointFormat::OpenAiResponses
        | ChannelEndpointFormat::AnthropicMessages
        | ChannelEndpointFormat::GeminiNative => {
            let _ = request_type;
            return None;
        }
    };
    Some(path)
}

pub(super) fn apply_base_version_dedupe(base: &str, default_path: String) -> String {
    let base_without_scheme = base.split_once("://").map(|(_, rest)| rest).unwrap_or(base);
    let base_path = base_without_scheme
        .split_once('/')
        .map(|(_, path)| path)
        .unwrap_or("");
    let base_last_segment = base_path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let mut path = default_path;
    if is_version_segment(base_last_segment) {
        if let Some(rest) = path.strip_prefix('/') {
            if let Some((first, tail)) = rest.split_once('/') {
                if is_version_segment(first) {
                    path = format!("/{tail}");
                } else if first == "api" {
                    // Seedance's default path is `/api/v3/...`. A base URL
                    // that already ends with a version segment (`/api/v3` or
                    // `/v3`) already carries the version, so drop the leading
                    // `/api/v<N>` and keep only the resource path.
                    if let Some((second, remainder)) = tail.split_once('/') {
                        if is_version_segment(second) {
                            path = format!("/{remainder}");
                        }
                    }
                }
            }
        }
    }
    format!("{base}{path}")
}

fn append_non_chat_query(url: &mut reqwest::Url, query: Option<&str>) {
    let Some(query) = query.map(str::trim).filter(|query| !query.is_empty()) else {
        return;
    };
    let pairs: Vec<(String, String)> =
        url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    let mut query_pairs = url.query_pairs_mut();
    for (name, value) in pairs {
        query_pairs.append_pair(&name, &value);
    }
}

fn build_non_chat_url(
    base_url: &str,
    custom_path: Option<&str>,
    format: ChannelEndpointFormat,
    request_type: GatewayRequestType,
    upstream_model: &str,
    gemini_batch: bool,
    query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("Custom channel base URL is empty".to_string());
    }
    let url_string = match custom_path.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => {
            let path = path.replace("{model}", &encode_path_segment(upstream_model));
            if path.starts_with('/') {
                format!("{base}{path}")
            } else {
                format!("{base}/{path}")
            }
        }
        None => {
            let default_path = default_non_chat_path(
                format,
                request_type,
                upstream_model,
                gemini_batch,
            )
            .ok_or_else(|| {
                format!(
                    "Unsupported non-chat endpoint protocol '{}'",
                    format.protocol()
                )
            })?;
            apply_base_version_dedupe(base, default_path)
        }
    };
    let mut url = reqwest::Url::parse(&url_string)
        .map_err(|error| format!("Invalid non-chat upstream URL '{url_string}': {error}"))?;
    append_non_chat_query(&mut url, query);
    Ok(url)
}

/// Build the upstream URL for a single video task (`GET` or `DELETE`).
///
/// A custom path containing `{id}` replaces the placeholder; any other custom
/// path gets `/{id}` appended. The default path is the create path plus the
/// task id, with the same version-segment dedupe as other non-chat URLs.
fn build_video_task_url(
    base_url: &str,
    custom_path: Option<&str>,
    format: ChannelEndpointFormat,
    upstream_task_id: &str,
    query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("Custom channel base URL is empty".to_string());
    }
    let encoded_task_id = encode_path_segment(upstream_task_id);
    let url_string = match custom_path.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => {
            let resolved_path = if path.contains("{id}") {
                path.replace("{id}", &encoded_task_id)
            } else {
                format!("{}/{}", path.trim_end_matches('/'), encoded_task_id)
            };
            if resolved_path.starts_with('/') {
                format!("{base}{resolved_path}")
            } else {
                format!("{base}/{resolved_path}")
            }
        }
        None => {
            let default_path =
                default_non_chat_path(format, GatewayRequestType::Video, "", false)
                    .ok_or_else(|| {
                        format!(
                            "Unsupported video endpoint protocol '{}'",
                            format.protocol()
                        )
                    })?;
            let task_path = format!(
                "{}/{}",
                default_path.trim_end_matches('/'),
                encoded_task_id
            );
            apply_base_version_dedupe(base, task_path)
        }
    };
    let mut url = reqwest::Url::parse(&url_string)
        .map_err(|error| format!("Invalid video task upstream URL '{url_string}': {error}"))?;
    append_non_chat_query(&mut url, query);
    Ok(url)
}

// ---- Request headers --------------------------------------------------------

fn build_non_chat_request_headers(
    protocol: &str,
    api_key: &str,
    overrides: &[CustomHeaderOverride],
    content_type: &str,
    accept: &str,
) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    if !content_type.trim().is_empty() {
        headers.push(("Content-Type".to_string(), content_type.to_string()));
    }
    if !accept.trim().is_empty() {
        headers.push(("Accept".to_string(), accept.to_string()));
    }
    let key = api_key.trim();
    if !key.is_empty() {
        if protocol == PROTOCOL_GEMINI_EMBEDDINGS {
            headers.push(("x-goog-api-key".to_string(), key.to_string()));
        } else {
            headers.push(("Authorization".to_string(), format!("Bearer {key}")));
        }
    }
    custom_channels::apply_header_overrides_to_vec(&mut headers, overrides);
    headers
}

fn build_header_map(headers: &[(String, String)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
            log::warn!("skipping invalid non-chat upstream header name: {name}");
            continue;
        };
        let Ok(value) = HeaderValue::from_str(value) else {
            log::warn!("skipping invalid non-chat upstream header value for {name}");
            continue;
        };
        map.insert(name, value);
    }
    map
}

// ---- Response adaptation ----------------------------------------------------

#[derive(Debug)]
struct NonChatResponseError {
    code: &'static str,
    message: String,
}

fn invalid_upstream(message: impl Into<String>) -> NonChatResponseError {
    NonChatResponseError {
        code: "invalid_upstream_response",
        message: message.into(),
    }
}

fn systemone_error(message: impl Into<String>) -> NonChatResponseError {
    NonChatResponseError {
        code: SYSTEMONE_UPSTREAM_ERROR_CODE,
        message: message.into(),
    }
}

fn decisions_error(message: impl Into<String>) -> NonChatResponseError {
    NonChatResponseError {
        code: DECISIONS_UPSTREAM_ERROR_CODE,
        message: message.into(),
    }
}

fn adapt_success_body(
    inbound: &InboundNonChatRequest,
    upstream_format: ChannelEndpointFormat,
    upstream_body: &[u8],
    response_bridge: Option<&NonChatResponseBridge>,
) -> Result<Vec<u8>, NonChatResponseError> {
    match response_bridge {
        Some(NonChatResponseBridge::DecisionsToSystemOne(specs)) => {
            let unwrapped = adapt_systemone_body(upstream_body)
                .map_err(|error| decisions_error(error.message))?;
            return decisions_bridge::system_one_to_decisions_response(
                &unwrapped,
                specs,
                &inbound.requested_model,
            )
            .map_err(decisions_error);
        }
        Some(NonChatResponseBridge::SystemOneToDecisions(keys)) => {
            return decisions_bridge::decisions_to_system_one_response(upstream_body, keys)
                .map_err(systemone_error);
        }
        None => {}
    }
    match inbound.request_type {
        GatewayRequestType::Embedding => {
            adapt_embedding_response(inbound, upstream_format, upstream_body)
        }
        GatewayRequestType::Rerank => {
            let value = parse_json_object(upstream_body)?;
            let _ = value;
            Ok(upstream_body.to_vec())
        }
        GatewayRequestType::SystemOne => adapt_systemone_body(upstream_body),
        GatewayRequestType::Decisions => {
            if upstream_body.is_empty() {
                return Ok(Vec::new());
            }
            let _ = parse_json_object(upstream_body)?;
            Ok(upstream_body.to_vec())
        }
        GatewayRequestType::ImageGeneration | GatewayRequestType::ImageEdit => {
            if upstream_body.is_empty() {
                return Err(invalid_upstream("image response body is empty"));
            }
            let _ = parse_json_object(upstream_body)?;
            Ok(upstream_body.to_vec())
        }
        GatewayRequestType::AudioSpeech
        | GatewayRequestType::AudioTranscriptions
        | GatewayRequestType::AudioTranslations => Ok(upstream_body.to_vec()),
        GatewayRequestType::Video => adapt_video_create_response(
            inbound.inbound_format,
            &inbound.requested_model,
            upstream_format,
            upstream_body,
        ),
        _ => {
            let _ = parse_json_object(upstream_body)?;
            Ok(upstream_body.to_vec())
        }
    }
}

fn serialize_video_response(value: &Value) -> Result<Vec<u8>, NonChatResponseError> {
    serde_json::to_vec(value)
        .map_err(|error| invalid_upstream(format!("failed to serialize video response: {error}")))
}

fn adapt_video_create_response(
    inbound_format: ChannelEndpointFormat,
    requested_model: &str,
    upstream_format: ChannelEndpointFormat,
    upstream_body: &[u8],
) -> Result<Vec<u8>, NonChatResponseError> {
    if inbound_format == upstream_format {
        let _ = parse_json_object(upstream_body)?;
        return Ok(upstream_body.to_vec());
    }
    let value = parse_json_object(upstream_body)?;
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid_upstream("missing id in video create response"))?;
    match (inbound_format, upstream_format) {
        (ChannelEndpointFormat::OpenAiVideo, ChannelEndpointFormat::SeedanceVideo) => {
            serialize_video_response(&json!({
                "id": id,
                "object": "video",
                "model": requested_model,
                "status": "queued",
                "created_at": Utc::now().timestamp(),
            }))
        }
        (ChannelEndpointFormat::SeedanceVideo, ChannelEndpointFormat::OpenAiVideo) => {
            serialize_video_response(&json!({"id": id}))
        }
        _ => Err(invalid_upstream(format!(
            "unsupported video response conversion from '{}' to '{}'",
            upstream_format.protocol(),
            inbound_format.protocol()
        ))),
    }
}

fn video_usage_object(usage: &Value) -> Option<Value> {
    let object = usage.as_object()?;
    let mut mapped = Map::new();
    for key in ["completion_tokens", "total_tokens"] {
        if let Some(value) = object.get(key).filter(|value| value.is_number()) {
            mapped.insert(key.to_string(), value.clone());
        }
    }
    (!mapped.is_empty()).then_some(Value::Object(mapped))
}

fn seedance_status_to_openai(status: &str) -> String {
    match status.trim().to_ascii_lowercase().as_str() {
        "" | "queued" | "pending" => "queued".to_string(),
        "running" | "in_progress" => "in_progress".to_string(),
        "succeeded" | "completed" => "completed".to_string(),
        "failed" | "error" => "failed".to_string(),
        "cancelled" | "canceled" => "cancelled".to_string(),
        other => other.to_string(),
    }
}

fn openai_status_to_seedance(status: Option<&Value>) -> String {
    match status
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "queued" | "pending" => "queued".to_string(),
        "in_progress" | "running" => "running".to_string(),
        "completed" | "succeeded" => "succeeded".to_string(),
        "failed" | "error" => "failed".to_string(),
        "cancelled" | "canceled" => "cancelled".to_string(),
        other => other.to_string(),
    }
}

fn video_task_id_or_fallback(value: &Value, task: &VideoTaskRecord) -> String {
    value
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| task.task_id.clone())
}

fn seedance_task_to_openai(value: &Value, task: &VideoTaskRecord) -> Value {
    let id = video_task_id_or_fallback(value, task);
    let status = seedance_status_to_openai(
        value.get("status").and_then(Value::as_str).unwrap_or("queued"),
    );
    let created_at = value
        .get("created_at")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| Utc::now().timestamp());
    let mut object = Map::new();
    object.insert("id".to_string(), Value::String(id));
    object.insert("object".to_string(), Value::String("video".to_string()));
    object.insert("status".to_string(), Value::String(status.clone()));
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .unwrap_or(task.requested_model.as_str());
    object.insert("model".to_string(), Value::String(model.to_string()));
    object.insert("created_at".to_string(), json!(created_at));
    if let Some(video_url) = value
        .pointer("/content/video_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        object.insert("video_url".to_string(), Value::String(video_url.to_string()));
    }
    if matches!(status.as_str(), "completed" | "failed" | "cancelled") {
        if let Some(updated_at) = value.get("updated_at").and_then(Value::as_i64) {
            object.insert("completed_at".to_string(), json!(updated_at));
        }
    }
    if let Some(duration) = value.get("duration").and_then(|duration| {
        duration
            .as_i64()
            .or_else(|| duration.as_str().and_then(|text| text.trim().parse().ok()))
    }) {
        object.insert("seconds".to_string(), Value::String(duration.to_string()));
    }
    if let Some(usage) = value.get("usage").and_then(video_usage_object) {
        object.insert("usage".to_string(), usage);
    }
    for key in ["seed", "ratio", "resolution", "service_tier"] {
        if let Some(field) = value.get(key).filter(|field| !field.is_null()) {
            object.insert(key.to_string(), field.clone());
        }
    }
    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        object.insert("error".to_string(), error.clone());
    }
    Value::Object(object)
}

fn openai_task_to_seedance(value: &Value, task: &VideoTaskRecord) -> Value {
    let id = video_task_id_or_fallback(value, task);
    let status = openai_status_to_seedance(value.get("status"));
    let created_at = value
        .get("created_at")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| Utc::now().timestamp());
    let updated_at = value
        .get("completed_at")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| Utc::now().timestamp());
    let mut object = Map::new();
    object.insert("id".to_string(), Value::String(id));
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .unwrap_or(task.requested_model.as_str());
    object.insert("model".to_string(), Value::String(model.to_string()));
    object.insert("status".to_string(), Value::String(status));
    object.insert("created_at".to_string(), json!(created_at));
    object.insert("updated_at".to_string(), json!(updated_at));
    if let Some(video_url) = value
        .get("video_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        object.insert(
            "content".to_string(),
            json!({"video_url": video_url}),
        );
    }
    if let Some(seconds) = value.get("seconds").and_then(|seconds| {
        seconds
            .as_i64()
            .or_else(|| seconds.as_str().and_then(|text| text.trim().parse().ok()))
    }) {
        object.insert("duration".to_string(), json!(seconds));
    }
    let mut ratio = value
        .get("ratio")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|ratio| !ratio.is_empty())
        .map(str::to_string);
    let mut resolution = value
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|resolution| !resolution.is_empty())
        .map(str::to_string);
    if ratio.is_none() && resolution.is_none() {
        if let Some(size) = value.get("size").and_then(Value::as_str) {
            if let Some((mapped_ratio, mapped_resolution)) =
                map_openai_size_to_seedance(size)
            {
                ratio = Some(mapped_ratio.to_string());
                resolution = Some(mapped_resolution.to_string());
            }
        }
    }
    if let Some(ratio) = ratio {
        object.insert("ratio".to_string(), Value::String(ratio));
    }
    if let Some(resolution) = resolution {
        object.insert("resolution".to_string(), Value::String(resolution));
    }
    if let Some(usage) = value.get("usage").and_then(video_usage_object) {
        object.insert("usage".to_string(), usage);
    }
    for key in ["seed", "service_tier"] {
        if let Some(field) = value.get(key).filter(|field| !field.is_null()) {
            object.insert(key.to_string(), field.clone());
        }
    }
    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        object.insert("error".to_string(), error.clone());
    }
    Value::Object(object)
}

fn adapt_video_task_get_response(
    inbound_format: ChannelEndpointFormat,
    upstream_format: ChannelEndpointFormat,
    task: &VideoTaskRecord,
    upstream_body: &[u8],
) -> Result<Vec<u8>, NonChatResponseError> {
    if inbound_format == upstream_format {
        let _ = parse_json_object(upstream_body)?;
        return Ok(upstream_body.to_vec());
    }
    if upstream_body.is_empty() {
        return Err(invalid_upstream("video task response body is empty"));
    }
    let value = parse_json_object(upstream_body)?;
    match (inbound_format, upstream_format) {
        (ChannelEndpointFormat::OpenAiVideo, ChannelEndpointFormat::SeedanceVideo) => {
            serialize_video_response(&seedance_task_to_openai(&value, task))
        }
        (ChannelEndpointFormat::SeedanceVideo, ChannelEndpointFormat::OpenAiVideo) => {
            serialize_video_response(&openai_task_to_seedance(&value, task))
        }
        _ => Err(invalid_upstream(format!(
            "unsupported video task conversion from '{}' to '{}'",
            upstream_format.protocol(),
            inbound_format.protocol()
        ))),
    }
}

fn parse_json_object(body: &[u8]) -> Result<Value, NonChatResponseError> {
    let value: Value = serde_json::from_slice(body).map_err(|error| {
        invalid_upstream(format!("upstream response is not valid JSON: {error}"))
    })?;
    if !value.is_object() {
        return Err(invalid_upstream(
            "upstream response must be a JSON object",
        ));
    }
    Ok(value)
}

fn adapt_embedding_response(
    inbound: &InboundNonChatRequest,
    upstream_format: ChannelEndpointFormat,
    upstream_body: &[u8],
) -> Result<Vec<u8>, NonChatResponseError> {
    if inbound.inbound_format == upstream_format {
        return Ok(upstream_body.to_vec());
    }
    let value = parse_json_object(upstream_body)?;
    if inbound.inbound_format == ChannelEndpointFormat::GeminiEmbeddings {
        let data = embedding_data_entries(&value).map_err(invalid_upstream)?;
        if data.is_empty() {
            return Err(invalid_upstream("embedding response contains no data"));
        }
        let mut embeddings = Vec::with_capacity(data.len());
        for (index, entry) in data.iter().enumerate() {
            let embedding = entry.get("embedding").cloned().unwrap_or(Value::Null);
            if !embedding.is_array() {
                return Err(invalid_upstream(format!(
                    "embedding data[{index}] is not a numeric vector"
                )));
            }
            embeddings.push(json!({"values": embedding}));
        }
        let result = if inbound.gemini_batch {
            json!({"embeddings": embeddings})
        } else {
            json!({
                "embedding": embeddings
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| json!({"values": []}))
            })
        };
        return serde_json::to_vec(&result).map_err(|error| {
            invalid_upstream(format!("failed to serialize embedding response: {error}"))
        });
    }
    if upstream_format == ChannelEndpointFormat::GeminiEmbeddings {
        let entries: Vec<Vec<Value>> = if let Some(embeddings) =
            value.get("embeddings").and_then(Value::as_array)
        {
            embeddings
                .iter()
                .map(gemini_embedding_values)
                .collect::<Result<Vec<_>, _>>()
                .map_err(invalid_upstream)?
        } else if let Some(embedding) = value.get("embedding") {
            vec![gemini_embedding_values(embedding).map_err(invalid_upstream)?]
        } else {
            return Err(invalid_upstream(
                "Gemini embedding response is missing embedding values",
            ));
        };
        if entries.is_empty() {
            return Err(invalid_upstream(
                "Gemini embedding response contains no embeddings",
            ));
        }
        let data = entries
            .into_iter()
            .enumerate()
            .map(|(index, values)| {
                json!({"object": "embedding", "embedding": values, "index": index})
            })
            .collect::<Vec<_>>();
        let mut result = json!({
            "object": "list",
            "data": data,
            "model": inbound.requested_model,
        });
        if let Some(usage_metadata) = value.get("usageMetadata").filter(|value| value.is_object())
        {
            if let Some(prompt) = usage_metadata
                .get("promptTokenCount")
                .and_then(json_u64_value)
                .or_else(|| {
                    usage_metadata
                        .get("totalTokenCount")
                        .and_then(json_u64_value)
                })
            {
                let total = usage_metadata
                    .get("totalTokenCount")
                    .and_then(json_u64_value)
                    .unwrap_or(prompt);
                result["usage"] = json!({
                    "prompt_tokens": prompt,
                    "total_tokens": total,
                });
            }
        }
        return serde_json::to_vec(&result).map_err(|error| {
            invalid_upstream(format!("failed to serialize embedding response: {error}"))
        });
    }
    // OpenAI <-> Jina: normalize to the shared OpenAI-compatible list shape.
    let data = embedding_data_entries(&value).map_err(invalid_upstream)?;
    if data.is_empty() {
        return Err(invalid_upstream("embedding response contains no data"));
    }
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .unwrap_or(&inbound.requested_model);
    let mut result = json!({
        "object": "list",
        "data": data,
        "model": model,
    });
    if let Some(usage) = value.get("usage").filter(|value| value.is_object()) {
        result["usage"] = usage.clone();
    }
    serde_json::to_vec(&result).map_err(|error| {
        invalid_upstream(format!("failed to serialize embedding response: {error}"))
    })
}

fn embedding_data_entries(value: &Value) -> Result<Vec<Value>, String> {
    let items = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "embedding response is missing a 'data' array".to_string())?;
    let mut entries = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let object = item
            .as_object()
            .ok_or_else(|| format!("embedding data[{position}] must be an object"))?;
        let embedding = object
            .get("embedding")
            .or_else(|| object.get("values"))
            .cloned()
            .ok_or_else(|| format!("embedding data[{position}] is missing 'embedding'"))?;
        let index = object
            .get("index")
            .and_then(json_u64_value)
            .unwrap_or(position as u64);
        entries.push(json!({
            "object": "embedding",
            "embedding": embedding,
            "index": index,
        }));
    }
    Ok(entries)
}

fn gemini_embedding_values(item: &Value) -> Result<Vec<Value>, String> {
    item.get("values")
        .or_else(|| item.get("embedding"))
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| "Gemini embedding entry is missing a 'values' array".to_string())
}

fn adapt_systemone_body(upstream_body: &[u8]) -> Result<Vec<u8>, NonChatResponseError> {
    if upstream_body.is_empty() {
        return Err(invalid_upstream("systemone response body is empty"));
    }
    let value: Value = serde_json::from_slice(upstream_body).map_err(|error| {
        invalid_upstream(format!("failed to unmarshal systemone response: {error}"))
    })?;
    let Some(object) = value.as_object() else {
        return Err(invalid_upstream(
            "failed to unmarshal systemone response: response must be a JSON object",
        ));
    };
    let Some(success_raw) = object.get("success") else {
        return Ok(upstream_body.to_vec());
    };
    let success = match success_raw {
        Value::Bool(flag) => *flag,
        _ => {
            return Err(systemone_error(
                "systemone response envelope has an invalid success flag",
            ))
        }
    };
    if !success {
        let message = ["error", "errors", "messages"]
            .iter()
            .find_map(|key| object.get(*key).and_then(systemone_envelope_message))
            .unwrap_or_else(|| "upstream request failed".to_string());
        return Err(systemone_error(message));
    }
    let result = match object.get("result") {
        None | Some(Value::Null) => {
            return Err(systemone_error(
                "systemone response envelope is missing result",
            ))
        }
        Some(result) => result,
    };
    let Some(result_object) = result.as_object() else {
        return Err(systemone_error(
            "systemone response envelope has an invalid result",
        ));
    };
    let model = result_object
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if model.is_empty() && systemone_answers_empty(result_object.get("answers")) {
        return Err(systemone_error(
            "systemone response envelope result is empty",
        ));
    }
    serde_json::to_vec(result).map_err(|error| {
        invalid_upstream(format!("failed to serialize systemone response: {error}"))
    })
}

fn systemone_answers_empty(answers: Option<&Value>) -> bool {
    match answers {
        None | Some(Value::Null) => true,
        Some(Value::Object(object)) => object.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::String(text)) => text.trim().is_empty(),
        _ => false,
    }
}

fn systemone_envelope_message(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Object(object) => ["message", "detail"].iter().find_map(|field| {
            object
                .get(*field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|message| !message.is_empty())
                .map(str::to_string)
        }),
        Value::Array(items) => {
            let messages: Vec<String> = items
                .iter()
                .filter_map(systemone_envelope_message)
                .collect();
            (!messages.is_empty()).then(|| messages.join("; "))
        }
        _ => None,
    }
}

// ---- Endpoint transport -----------------------------------------------------

/// The channel identity every non-chat response carries in its metadata.
#[derive(Debug, Clone)]
struct NonChatEndpointIdentity {
    provider_id: String,
    provider_name: String,
}

impl NonChatEndpointIdentity {
    fn from_custom(endpoint: &CustomChannelRequestEndpoint) -> Self {
        Self {
            provider_id: endpoint.provider_id.clone(),
            provider_name: endpoint.provider_name.clone(),
        }
    }

    fn from_plugin(target: &PluginNonChatTarget) -> Self {
        Self {
            provider_id: target.provider_id.clone(),
            provider_name: target.provider_name.clone(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_endpoint_metadata(
    response: &mut DebugHttpResponse,
    route: &GatewayRoute,
    identity: &NonChatEndpointIdentity,
    requested_model: &str,
    upstream_model_id: &str,
    upstream_url: &str,
) {
    response.cli_key = Some(route.cli_key);
    response.provider_id = Some(identity.provider_id.clone());
    response.provider_name = Some(identity.provider_name.clone());
    response.requested_model = Some(requested_model.to_string());
    response.upstream_model_id = Some(upstream_model_id.to_string());
    response.upstream_url = Some(upstream_url.to_string());
}

fn set_json_content_type(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("content-type")
            && !name.eq_ignore_ascii_case("content-length")
            && !name.eq_ignore_ascii_case("content-encoding")
            && !name.eq_ignore_ascii_case("transfer-encoding")
            && !name.eq_ignore_ascii_case("etag")
            && !name.eq_ignore_ascii_case("content-md5")
    });
    headers.push(("Content-Type".to_string(), "application/json".to_string()));
}

fn classify_transport_error(error: &reqwest::Error) -> GatewayFailureKind {
    if error.is_timeout() {
        GatewayFailureKind::Timeout
    } else {
        GatewayFailureKind::Connection
    }
}

fn accept_header_for(inbound: &InboundNonChatRequest) -> &'static str {
    match inbound.request_type {
        GatewayRequestType::AudioSpeech => match inbound.speech_stream_format {
            Some(AudioSpeechStreamFormat::Sse) => "text/event-stream",
            _ => "*/*",
        },
        GatewayRequestType::AudioTranscriptions | GatewayRequestType::AudioTranslations => {
            if inbound.stream_requested {
                "text/event-stream"
            } else {
                "*/*"
            }
        }
        GatewayRequestType::ImageEdit => {
            if inbound.stream_requested {
                "text/event-stream"
            } else {
                "application/json"
            }
        }
        _ => "application/json",
    }
}

fn streaming_fallback_content_type(inbound: &InboundNonChatRequest) -> &'static str {
    match inbound.speech_stream_format {
        Some(AudioSpeechStreamFormat::Audio) => "application/octet-stream",
        Some(AudioSpeechStreamFormat::Sse) => "text/event-stream",
        None => "text/event-stream",
    }
}

#[allow(clippy::too_many_arguments)]
fn non_chat_adapt_failure_response(
    route: &GatewayRoute,
    identity: &NonChatEndpointIdentity,
    requested_model: &str,
    upstream_model_id: &str,
    url: &str,
    status: u16,
    body_bytes: &[u8],
    capture_headers: Option<Vec<(String, String)>>,
    decoded_body: Vec<u8>,
    plugin_account: Option<&str>,
    error: NonChatResponseError,
) -> DebugHttpResponse {
    let mut response = plugin_failure_response(route, 502, error.code, &error.message);
    response.upstream_request_body = Some(body_bytes.to_vec());
    response.upstream_request_headers = capture_headers;
    response.upstream_response_body_bytes = decoded_body.len() as u64;
    response.upstream_response_body = Some(decoded_body);
    response.upstream_status_code = Some(status);
    response.upstream_url = Some(url.to_string());
    response.provider_id = Some(identity.provider_id.clone());
    response.provider_name = Some(identity.provider_name.clone());
    response.requested_model = Some(requested_model.to_string());
    response.upstream_model_id = Some(upstream_model_id.to_string());
    response.plugin_account = plugin_account.map(str::to_string);
    response.note = error.message;
    response
}

/// Send one non-chat upstream request with custom-channel key rotation,
/// header overrides, proxy selection and failure classification.
///
/// Shared by create/streaming requests and video task `GET`/`DELETE`.
#[allow(clippy::too_many_arguments)]
async fn send_non_chat_upstream_request(
    context: &GatewayRuntimeContext,
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    route: &GatewayRoute,
    endpoint: &CustomChannelRequestEndpoint,
    url: &reqwest::Url,
    method: reqwest::Method,
    content_type: &str,
    accept_header: &str,
    body: Option<&[u8]>,
    stream_requested: bool,
    initial_key: Option<&str>,
    rate_limit_session: Option<&channel_rate_limit::CustomRateLimitSession>,
) -> Result<
    Result<(reqwest::Response, Vec<(String, String)>), RateLimitRejection>,
    GatewayForwardError,
> {
    let settings = context.settings_snapshot();
    let app_config = effective_app_config_for_route(&settings, route);
    let client = if stream_requested {
        crate::http_client::client_streaming_with_proxy_selection(db, endpoint.proxy.as_ref()).await
    } else {
        crate::http_client::client_with_proxy_selection(
            db,
            endpoint.proxy.as_ref(),
            app_config.non_streaming_timeout_secs.max(1),
            true,
        )
        .await
    }
    .map_err(|message| {
        GatewayForwardError::new(
            format!("Failed to build HTTP client for non-chat upstream: {message}"),
            GatewayFailureKind::Connection,
        )
    })?;

    let session_key = model_router::extract_session_key(&request.headers, &request.body);
    let keys = &endpoint.api_keys;
    let multi_key = keys.len() > 1;
    let mut current_key = initial_key.map(str::to_string).unwrap_or_else(|| {
        if multi_key {
            custom_channels::select_custom_channel_key(
                &endpoint.provider_id,
                &endpoint.key_strategy,
                session_key.as_deref(),
                keys,
            )
            .unwrap_or_else(|| endpoint.api_key.clone())
        } else {
            endpoint.api_key.clone()
        }
    });
    let mut key_switches_left = if multi_key {
        keys.len().min(MAX_CUSTOM_CHANNEL_KEY_SWITCHES)
    } else {
        0
    };
    let mut tried_keys: HashSet<String> = HashSet::new();
    loop {
        let sent_headers = build_non_chat_request_headers(
            &endpoint.protocol,
            &current_key,
            &endpoint.header_overrides,
            content_type,
            accept_header,
        );
        let mut builder = client
            .request(method.clone(), url.clone())
            .headers(build_header_map(&sent_headers));
        if let Some(body) = body {
            builder = builder.body(body.to_vec());
        }
        let response = builder.send().await.map_err(|error| {
            GatewayForwardError::new(
                describe_reqwest_error(&error),
                classify_transport_error(&error),
            )
        })?;
        let status = response.status().as_u16();
        if multi_key && key_switches_left > 0 && matches!(status, 401 | 429) {
            let cooldown = if status == 401 {
                CUSTOM_CHANNEL_AUTH_COOLDOWN
            } else {
                response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|raw| {
                        gateway_bridge::parse_retry_after_header(Some(raw), SystemTime::now())
                    })
                    .unwrap_or(CUSTOM_CHANNEL_RATE_LIMIT_COOLDOWN)
            };
            custom_channels::mark_custom_channel_key_cooldown(
                &endpoint.provider_id,
                &current_key,
                cooldown,
            );
            tried_keys.insert(current_key.clone());
            let scheduled = custom_channels::select_custom_channel_key(
                &endpoint.provider_id,
                &endpoint.key_strategy,
                session_key.as_deref(),
                keys,
            )
            .filter(|next| !tried_keys.contains(next));
            let mut ordered = channel_rate_limit::ordered_custom_key_candidates(
                &endpoint.provider_id,
                scheduled.as_deref().unwrap_or_default(),
                keys,
                &tried_keys,
            );
            if ordered.iter().any(|key| {
                !custom_channels::is_custom_channel_key_cooling(&endpoint.provider_id, key)
            }) {
                ordered.retain(|key| {
                    !custom_channels::is_custom_channel_key_cooling(&endpoint.provider_id, key)
                });
            }
            let next = if let Some(session) = rate_limit_session
                .filter(|session| session.effective_has_per_credential())
            {
                session.clear_lease();
                if ordered.is_empty() {
                    None
                } else {
                    match channel_rate_limit::admit_custom_key(session, &ordered).await {
                        Ok(next) => Some(next),
                        Err(rejection) => {
                            // No other usable key is left; keep the real
                            // upstream 401/429 response instead of replacing
                            // it with a local rate limit error.
                            log::debug!(
                                "custom channel key switch failed ({}, {}); keeping upstream {} response",
                                endpoint.provider_id,
                                rejection.message,
                                status
                            );
                            session.clear_lease();
                            None
                        }
                    }
                }
            } else {
                ordered.first().cloned()
            };
            if let Some(next) = next {
                key_switches_left -= 1;
                current_key = next;
                drop(response);
                continue;
            }
        }
        if status < 400 && !current_key.trim().is_empty() {
            custom_channels::record_custom_channel_key_success(
                &endpoint.provider_id,
                &endpoint.key_strategy,
                session_key.as_deref(),
                &current_key,
            );
        }
        return Ok(Ok((response, sent_headers)));
    }
}

// ---- Non-chat endpoint routing types ---------------------------------------

#[derive(Clone)]
struct PluginNonChatEndpoint {
    target: PluginNonChatTarget,
    base_url: String,
    npm: String,
    reference: PluginProviderRef,
    initial_account: String,
}

enum NonChatEndpoint {
    Custom(CustomChannelRequestEndpoint),
    Plugin(PluginNonChatEndpoint),
}

impl NonChatEndpoint {
    fn identity(&self) -> NonChatEndpointIdentity {
        match self {
            Self::Custom(endpoint) => NonChatEndpointIdentity::from_custom(endpoint),
            Self::Plugin(endpoint) => NonChatEndpointIdentity::from_plugin(&endpoint.target),
        }
    }

    fn format(&self) -> ChannelEndpointFormat {
        match self {
            Self::Custom(endpoint) => endpoint.format,
            Self::Plugin(endpoint) => endpoint.target.target_format,
        }
    }

    fn upstream_model_id(&self, fallback: &str) -> String {
        match self {
            Self::Custom(endpoint) => endpoint
                .upstream_model_id
                .clone()
                .unwrap_or_else(|| fallback.to_string()),
            Self::Plugin(endpoint) => endpoint.target.upstream_model_id.clone(),
        }
    }

    fn supports_systemone_images(&self) -> bool {
        match self {
            Self::Custom(_) => true,
            Self::Plugin(endpoint) => endpoint.target.supports_systemone_images,
        }
    }

    fn plugin_account_hint(&self) -> Option<&str> {
        match self {
            Self::Custom(_) => None,
            Self::Plugin(endpoint) => Some(endpoint.initial_account.as_str()),
        }
    }
}

/// Build the gateway reference for one plugin provider. A pinned account is
/// authoritative and never rotates (Single); no pin keeps the provider's
/// configured auto-rotation.
pub(super) fn plugin_provider_reference(
    plugin_spec: &str,
    provider_id: &str,
    pinned_account: Option<&str>,
) -> PluginProviderRef {
    match pinned_account
        .map(str::trim)
        .filter(|account| !account.is_empty())
    {
        Some(account) => PluginProviderRef {
            plugin_spec: plugin_spec.to_string(),
            provider_id: provider_id.to_string(),
            account_key: Some(account.to_string()),
            account_strategy: PluginAccountStrategy::Single,
        },
        None => PluginProviderRef {
            plugin_spec: plugin_spec.to_string(),
            provider_id: provider_id.to_string(),
            account_key: None,
            account_strategy: PluginAccountStrategy::AutoRotate,
        },
    }
}

async fn build_plugin_non_chat_endpoint(
    manager: &PluginManagerState,
    target: PluginNonChatTarget,
    lookup_model: &str,
    pinned_account: Option<&str>,
    session_key: Option<&str>,
) -> Result<PluginNonChatEndpoint, String> {
    let reference =
        plugin_provider_reference(&target.plugin_spec, &target.provider_id, pinned_account);
    let initial_account =
        gateway_bridge::select_plugin_account_with_session(manager, &reference, session_key);
    let resolved = gateway_bridge::resolve_plugin_provider_endpoint_for_account(
        manager,
        Some(&reference.plugin_spec),
        &reference.provider_id,
        lookup_model,
        AiProtocol::OpenAiChat,
        Some(initial_account.as_str()),
    )
    .await?;
    Ok(PluginNonChatEndpoint {
        target,
        base_url: resolved.base_url,
        npm: resolved.npm,
        reference,
        initial_account,
    })
}

fn merge_non_chat_queries(base: Option<&str>, request: Option<&str>) -> Option<String> {
    match (
        base.map(str::trim).filter(|query| !query.is_empty()),
        request.map(str::trim).filter(|query| !query.is_empty()),
    ) {
        (Some(base), Some(request)) => Some(format!("{base}&{request}")),
        (Some(base), None) => Some(base.to_string()),
        (None, Some(request)) => Some(request.to_string()),
        (None, None) => None,
    }
}

/// A plugin provider's base URL already carries the API version (for example
/// `.../v1` or `.../v2`), so the leading `/v1` of the default non-chat path is
/// dropped before joining it onto the base path.
fn plugin_relative_path(default_path: &str) -> String {
    if default_path == "/v1" {
        return String::new();
    }
    if let Some(rest) = default_path.strip_prefix("/v1/") {
        return format!("/{rest}");
    }
    default_path.to_string()
}

fn build_plugin_url(
    base_url: &str,
    relative_path: &str,
    query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err("Plugin provider base URL is empty".to_string());
    }
    let mut url = reqwest::Url::parse(trimmed)
        .map_err(|error| format!("Invalid plugin upstream base URL '{trimmed}': {error}"))?;
    let base_query = url.query().map(str::to_string);
    let base_path = url.path().trim_end_matches('/').to_string();
    let relative_suffix = relative_path.to_ascii_lowercase();
    let already_ends_with_relative = relative_path.len() > 1
        && relative_path.starts_with('/')
        && base_path.to_ascii_lowercase().ends_with(&relative_suffix);
    let appended_path = if already_ends_with_relative {
        ""
    } else {
        relative_path
    };
    let mut combined_path = String::with_capacity(base_path.len() + appended_path.len() + 1);
    combined_path.push_str(&base_path);
    combined_path.push_str(appended_path);
    if combined_path.is_empty() {
        combined_path.push('/');
    }
    if !combined_path.starts_with('/') {
        combined_path.insert(0, '/');
    }
    url.set_path(&combined_path);
    let merged_query = merge_non_chat_queries(base_query.as_deref(), query);
    url.set_query(merged_query.as_deref());
    Ok(url)
}

pub(super) fn build_plugin_non_chat_url(
    base_url: &str,
    format: ChannelEndpointFormat,
    request_type: GatewayRequestType,
    upstream_model: &str,
    gemini_batch: bool,
    query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let default_path =
        default_non_chat_path(format, request_type, upstream_model, gemini_batch).ok_or_else(
            || {
                format!(
                    "Unsupported non-chat endpoint protocol '{}'",
                    format.protocol()
                )
            },
        )?;
    build_plugin_url(base_url, &plugin_relative_path(&default_path), query)
}

pub(super) fn build_plugin_video_task_url(
    base_url: &str,
    upstream_task_id: &str,
    query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let relative_path = format!("/videos/{}", encode_path_segment(upstream_task_id));
    build_plugin_url(base_url, &relative_path, query)
}

pub(super) fn is_plugin_placeholder_url(url: &reqwest::Url) -> bool {
    reqwest::Url::parse(gateway_bridge::PLUGIN_LOADER_FETCH_PLACEHOLDER_BASE_URL)
        .ok()
        .is_some_and(|placeholder| url.host_str() == placeholder.host_str())
}

/// Only real HTTP(S) URLs are checked for a self-loop. Virtual schemes
/// (`agy://...`) and the loader-fetch placeholder URL are owned by the plugin
/// host and never hit this gateway over TCP.
async fn ensure_plugin_non_chat_loopback(
    url: &reqwest::Url,
    context: &GatewayRuntimeContext,
) -> Result<(), GatewayForwardError> {
    if !matches!(url.scheme(), "http" | "https") || is_plugin_placeholder_url(url) {
        return Ok(());
    }
    ensure_not_self_loopback(url, &context.self_loopback_listen_addrs())
        .await
        .map_err(|message| GatewayForwardError::new(message, GatewayFailureKind::Connection))
}

async fn ensure_plugin_url_string_loopback(
    upstream_url: &str,
    context: &GatewayRuntimeContext,
) -> Result<(), GatewayForwardError> {
    if let Ok(url) = reqwest::Url::parse(upstream_url) {
        ensure_plugin_non_chat_loopback(&url, context).await?;
    }
    Ok(())
}

const PLUGIN_FORWARDED_SESSION_HEADERS: [&str; 6] = [
    "x-magpie-session",
    "x-claude-code-session-id",
    "x-session-id",
    "session_id",
    "x-openai-conversation-id",
    "conversation-id",
];

/// Headers sent to the plugin host. Credentials never leave the host, so only
/// the content type, Accept and the session/caller headers the plugin may need
/// are forwarded.
pub(super) fn build_plugin_request_headers(
    request: &DebugHttpRequest,
    content_type: &str,
    accept_header: &str,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if !content_type.trim().is_empty() {
        if let Ok(value) = HeaderValue::from_str(content_type) {
            headers.insert(HeaderName::from_static("content-type"), value);
        }
    }
    if !accept_header.trim().is_empty() {
        if let Ok(value) = HeaderValue::from_str(accept_header) {
            headers.insert(HeaderName::from_static("accept"), value);
        }
    }
    for (name, value) in &request.headers {
        let lower = name.trim().to_ascii_lowercase();
        let forward = PLUGIN_FORWARDED_SESSION_HEADERS.contains(&lower.as_str())
            || lower.starts_with("x-magpie-caller-");
        if !forward {
            continue;
        }
        let (Ok(header_name), Ok(header_value)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(value),
        ) else {
            continue;
        };
        headers.insert(header_name, header_value);
    }
    headers
}

fn header_map_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect()
}

/// Load the request overlays stored for a plugin provider channel. A store
/// failure degrades to no overlays so a broken settings row never blocks
/// forwarding.
pub(super) fn load_plugin_provider_request_overlays(
    db: &SqliteDbState,
    provider_id: &str,
) -> crate::plugins::types::PluginProviderRequestOverlays {
    match crate::plugins::store::get_provider_request_overlays(db, provider_id) {
        Ok(overlays) => overlays,
        Err(error) => {
            log::warn!(
                "Failed to load request overlays for plugin provider '{}': {error}",
                provider_id
            );
            crate::plugins::types::PluginProviderRequestOverlays::default()
        }
    }
}

/// Apply channel-level header overrides to plugin request headers with the
/// same case-insensitive replace semantics custom channels use.
pub(super) fn apply_plugin_request_header_overrides(
    headers: &mut HeaderMap,
    overrides: &[CustomHeaderOverride],
) {
    if overrides.is_empty() {
        return;
    }
    let mut pairs = header_map_pairs(headers);
    custom_channels::apply_header_overrides_to_vec(&mut pairs, overrides);
    *headers = build_header_map(&pairs);
}

/// Apply channel-level body overrides to a JSON plugin request body.
pub(super) fn apply_plugin_body_overrides(body: &mut Value, overrides: &[CustomBodyOverride]) {
    if !overrides.is_empty() {
        custom_channels::apply_custom_body_overrides(overrides, body);
    }
}

/// Collect a whole plugin reply body with the same timeout and size guard as
/// a direct upstream response. Bun already decoded any content encoding.
async fn collect_plugin_reply_body(
    body: DebugBodyStream,
    timeout_secs: u64,
) -> Result<Vec<u8>, GatewayForwardError> {
    let mut stream = body;
    let collected = tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), async {
        let mut collected = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| {
                GatewayForwardError::new(
                    format!("Failed to read plugin response body: {error}"),
                    GatewayFailureKind::Connection,
                )
            })?;
            if collected.len().saturating_add(chunk.len()) > MAX_DECOMPRESSED_BODY_BYTES {
                return Err(GatewayForwardError::new(
                    format!(
                        "Plugin response body exceeded {MAX_DECOMPRESSED_BODY_BYTES} bytes"
                    ),
                    GatewayFailureKind::GatewayParse,
                ));
            }
            collected.extend_from_slice(&chunk);
        }
        Ok(collected)
    })
    .await;
    match collected {
        Ok(result) => result,
        Err(_) => Err(GatewayForwardError::new(
            "Timed out waiting for the plugin response body".to_string(),
            GatewayFailureKind::Timeout,
        )),
    }
}

struct BufferedNonChatResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    upstream_request_body: Vec<u8>,
    upstream_request_headers: Option<Vec<(String, String)>>,
    plugin_account: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn build_non_chat_streaming_response(
    route: &GatewayRoute,
    identity: &NonChatEndpointIdentity,
    inbound: &InboundNonChatRequest,
    upstream_model_id: &str,
    upstream_url: &str,
    status: u16,
    mut headers: Vec<(String, String)>,
    stream: DebugBodyStream,
    upstream_request_body: Vec<u8>,
    upstream_request_headers: Option<Vec<(String, String)>>,
    plugin_account: Option<String>,
) -> DebugHttpResponse {
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        headers.push((
            "Content-Type".to_string(),
            streaming_fallback_content_type(inbound).to_string(),
        ));
    }
    let mut response = json_response(
        status,
        status_text_for(status),
        Value::Null,
        &route.route_name,
        Some(upstream_url.to_string()),
        "non-chat streaming upstream response",
    );
    response.headers = headers;
    response.body.clear();
    response.response_body_bytes = 0;
    response.is_streaming = true;
    response.body_stream = Some(stream);
    response.upstream_request_body = Some(upstream_request_body);
    response.upstream_request_headers = upstream_request_headers;
    response.upstream_status_code = Some(status);
    response.plugin_account = plugin_account;
    apply_endpoint_metadata(
        &mut response,
        route,
        identity,
        &inbound.requested_model,
        upstream_model_id,
        upstream_url,
    );
    response
}

/// Shape an upstream non-2xx answer while preserving its status, headers and
/// body for the client.
#[allow(clippy::too_many_arguments)]
fn non_chat_status_error_response(
    route: &GatewayRoute,
    identity: &NonChatEndpointIdentity,
    requested_model: &str,
    upstream_model_id: &str,
    upstream_url: &str,
    status: u16,
    response_headers: Vec<(String, String)>,
    decoded_body: Vec<u8>,
    upstream_request_body: Option<&[u8]>,
    capture_headers: Option<Vec<(String, String)>>,
    plugin_account: Option<&str>,
    note: String,
) -> DebugHttpResponse {
    let failure_kind =
        classify_status_failure(status).unwrap_or(GatewayFailureKind::UpstreamBadRequest);
    let category = model_health::classify_failure(failure_kind).category;
    let decoded_len = decoded_body.len() as u64;
    let mut response = json_response(
        status,
        status_text_for(status),
        Value::Null,
        &route.route_name,
        Some(upstream_url.to_string()),
        &note,
    );
    response.headers = response_headers;
    if response.headers.is_empty() {
        response
            .headers
            .push(("Content-Type".to_string(), "application/json".to_string()));
    }
    response.body = decoded_body.clone();
    response.response_body_bytes = decoded_len;
    response.upstream_request_body = upstream_request_body.map(|body| body.to_vec());
    response.upstream_request_headers = capture_headers;
    response.upstream_response_body = Some(decoded_body);
    response.upstream_response_body_bytes = decoded_len;
    response.upstream_status_code = Some(status);
    response.error_category = Some(category.to_string());
    response.plugin_account = plugin_account.map(str::to_string);
    response.note = note;
    apply_endpoint_metadata(
        &mut response,
        route,
        identity,
        requested_model,
        upstream_model_id,
        upstream_url,
    );
    response
}

#[allow(clippy::too_many_arguments)]
fn shape_non_chat_buffered_response(
    route: &GatewayRoute,
    identity: &NonChatEndpointIdentity,
    inbound: &InboundNonChatRequest,
    upstream_format: ChannelEndpointFormat,
    upstream_model_id: &str,
    upstream_url: &str,
    response: BufferedNonChatResponse,
    response_bridge: Option<&NonChatResponseBridge>,
) -> DebugHttpResponse {
    let BufferedNonChatResponse {
        status,
        mut headers,
        body: decoded_body,
        upstream_request_body,
        upstream_request_headers: capture_headers,
        plugin_account,
    } = response;
    let is_success_status = (200..400).contains(&status);
    if !is_success_status {
        return non_chat_status_error_response(
            route,
            identity,
            &inbound.requested_model,
            upstream_model_id,
            upstream_url,
            status,
            headers,
            decoded_body,
            Some(&upstream_request_body),
            capture_headers,
            plugin_account.as_deref(),
            format!("non-chat upstream returned status {status}"),
        );
    }
    match inbound.request_type {
        GatewayRequestType::AudioSpeech => {
            if !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            {
                headers.push(("Content-Type".to_string(), "audio/mpeg".to_string()));
            }
            let body_len = decoded_body.len() as u64;
            let mut response = json_response(
                status,
                status_text_for(status),
                Value::Null,
                &route.route_name,
                Some(upstream_url.to_string()),
                "non-chat audio speech upstream response",
            );
            response.headers = headers;
            response.body = decoded_body;
            response.response_body_bytes = body_len;
            response.upstream_request_body = Some(upstream_request_body);
            response.upstream_request_headers = capture_headers;
            response.upstream_response_body_bytes = body_len;
            response.upstream_status_code = Some(status);
            response.plugin_account = plugin_account;
            apply_endpoint_metadata(
                &mut response,
                route,
                identity,
                &inbound.requested_model,
                upstream_model_id,
                upstream_url,
            );
            response
        }
        GatewayRequestType::AudioTranscriptions | GatewayRequestType::AudioTranslations => {
            let media_type = headers
                .iter()
                .find_map(|(name, value)| {
                    name.eq_ignore_ascii_case("content-type")
                        .then(|| normalized_media_type(value))
                })
                .unwrap_or_default();
            let is_json_content_type =
                media_type == "application/json" || media_type.ends_with("+json");
            let token_usage: TokenUsage = if is_json_content_type {
                match parse_json_object(&decoded_body) {
                    Ok(_) => from_non_chat_response_body(&decoded_body),
                    Err(error) => {
                        return non_chat_adapt_failure_response(
                            route,
                            identity,
                            &inbound.requested_model,
                            upstream_model_id,
                            upstream_url,
                            status,
                            &upstream_request_body,
                            capture_headers,
                            decoded_body,
                            plugin_account.as_deref(),
                            error,
                        )
                    }
                }
            } else if media_type.is_empty()
                && serde_json::from_slice::<Value>(&decoded_body)
                    .ok()
                    .is_some_and(|value| value.is_object())
            {
                from_non_chat_response_body(&decoded_body)
            } else {
                TokenUsage::default()
            };
            let body_len = decoded_body.len() as u64;
            let mut response = json_response(
                status,
                status_text_for(status),
                Value::Null,
                &route.route_name,
                Some(upstream_url.to_string()),
                "non-chat audio response",
            );
            response.headers = headers;
            response.token_usage = token_usage;
            response.body = decoded_body.clone();
            response.response_body_bytes = body_len;
            response.upstream_request_body = Some(upstream_request_body);
            response.upstream_request_headers = capture_headers;
            response.upstream_response_body = Some(decoded_body);
            response.upstream_response_body_bytes = body_len;
            response.upstream_status_code = Some(status);
            response.plugin_account = plugin_account;
            apply_endpoint_metadata(
                &mut response,
                route,
                identity,
                &inbound.requested_model,
                upstream_model_id,
                upstream_url,
            );
            response
        }
        _ => match adapt_success_body(inbound, upstream_format, &decoded_body, response_bridge) {
            Ok(adapted_body) => {
                let adapted_len = adapted_body.len() as u64;
                let decoded_len = decoded_body.len() as u64;
                set_json_content_type(&mut headers);
                let mut response = json_response(
                    status,
                    status_text_for(status),
                    Value::Null,
                    &route.route_name,
                    Some(upstream_url.to_string()),
                    "non-chat upstream response",
                );
                response.headers = headers;
                response.token_usage = from_non_chat_response_body(&adapted_body);
                response.body = adapted_body;
                response.response_body_bytes = adapted_len;
                response.upstream_request_body = Some(upstream_request_body);
                response.upstream_request_headers = capture_headers;
                response.upstream_response_body = Some(decoded_body);
                response.upstream_response_body_bytes = decoded_len;
                response.upstream_status_code = Some(status);
                response.plugin_account = plugin_account;
                apply_endpoint_metadata(
                    &mut response,
                    route,
                    identity,
                    &inbound.requested_model,
                    upstream_model_id,
                    upstream_url,
                );
                response
            }
            Err(error) => non_chat_adapt_failure_response(
                route,
                identity,
                &inbound.requested_model,
                upstream_model_id,
                upstream_url,
                status,
                &upstream_request_body,
                capture_headers,
                decoded_body,
                plugin_account.as_deref(),
                error,
            ),
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_non_chat_endpoint(
    context: &GatewayRuntimeContext,
    manager: Option<&PluginManagerState>,
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    route: &GatewayRoute,
    endpoint: &NonChatEndpoint,
    inbound: &InboundNonChatRequest,
    prepared: &PreparedNonChatUpstream,
    upstream_model_id: &str,
    rate_limit_models: &[String],
    rate_limit_enabled: bool,
) -> Result<DebugHttpResponse, GatewayForwardError> {
    let lease_slot: Arc<Mutex<Option<channel_rate_limit::ChannelRateLimitLease>>> =
        Arc::new(Mutex::new(None));
    let result = match endpoint {
        NonChatEndpoint::Custom(custom_endpoint) => {
            let identity = NonChatEndpointIdentity::from_custom(custom_endpoint);
            let session_key =
                model_router::extract_session_key(&request.headers, &request.body);
            let preferred_key = if custom_endpoint.api_keys.len() > 1 {
                custom_channels::select_custom_channel_key(
                    &custom_endpoint.provider_id,
                    &custom_endpoint.key_strategy,
                    session_key.as_deref(),
                    &custom_endpoint.api_keys,
                )
                .unwrap_or_else(|| custom_endpoint.api_key.clone())
            } else {
                custom_endpoint.api_key.clone()
            };
            let mut selected_key = preferred_key.clone();
            let mut rate_limit_session: Option<channel_rate_limit::CustomRateLimitSession> = None;
            if rate_limit_enabled {
                if let (Some(config), Some(manager)) = (
                    custom_endpoint
                        .rate_limit
                        .clone()
                        .filter(ChannelRateLimitConfig::is_active),
                    manager,
                ) {
                    let session = channel_rate_limit::CustomRateLimitSession::new(
                        Arc::clone(manager.rate_limiter()),
                        custom_endpoint.provider_id.clone(),
                        config,
                        rate_limit_models.to_vec(),
                        Arc::clone(&lease_slot),
                    );
                    let ordered = channel_rate_limit::ordered_custom_key_candidates(
                        &custom_endpoint.provider_id,
                        &preferred_key,
                        &custom_endpoint.api_keys,
                        &HashSet::new(),
                    );
                    match channel_rate_limit::admit_custom_key(&session, &ordered).await {
                        Ok(key) => {
                            selected_key = key;
                            rate_limit_session = Some(session);
                        }
                        Err(rejection) => {
                            let mut response = channel_rate_limit::local_rate_limit_response(
                                route,
                                &rejection,
                                Some(&identity.provider_id),
                                Some(&identity.provider_name),
                            );
                            response.requested_model = Some(inbound.requested_model.clone());
                            response.upstream_model_id = Some(upstream_model_id.to_string());
                            return Ok(response);
                        }
                    }
                }
            }
            execute_custom_non_chat_endpoint(
                context,
                request,
                db,
                route,
                custom_endpoint,
                inbound,
                &prepared.body,
                prepared.response_bridge.as_ref(),
                upstream_model_id,
                Some(&selected_key),
                rate_limit_session.as_ref(),
            )
            .await
        }
        NonChatEndpoint::Plugin(plugin_endpoint) => {
            let Some(manager) = manager else {
                return Err(GatewayForwardError::new(
                    "The plugin runtime is not available in this build session.",
                    GatewayFailureKind::Connection,
                ));
            };
            let identity = NonChatEndpointIdentity::from_plugin(&plugin_endpoint.target);
            let mut effective_endpoint = plugin_endpoint.clone();
            let mut rate_limit_session: Option<Arc<channel_rate_limit::PluginRateLimitSession>> =
                None;
            if rate_limit_enabled {
                if let Some(config) = channel_rate_limit::provider_rate_limit_config(
                    manager.rate_limiter(),
                    db,
                    &plugin_endpoint.reference.provider_id,
                ) {
                    let session = Arc::new(channel_rate_limit::PluginRateLimitSession::new(
                        Arc::clone(manager.rate_limiter()),
                        plugin_endpoint.reference.provider_id.clone(),
                        config,
                        rate_limit_models.to_vec(),
                        Arc::clone(&lease_slot),
                    ));
                    let candidate_accounts = gateway_bridge::ordered_plugin_account_candidates(
                        manager,
                        &plugin_endpoint.reference.provider_id,
                    );
                    match channel_rate_limit::select_and_admit_plugin_account(
                        &session,
                        plugin_endpoint.reference.account_strategy,
                        &plugin_endpoint.initial_account,
                        &candidate_accounts,
                    )
                    .await
                    {
                        Ok(selected_account) => {
                            if selected_account != plugin_endpoint.initial_account {
                                effective_endpoint.initial_account = selected_account.clone();
                                match gateway_bridge::resolve_plugin_provider_endpoint_for_account(
                                    manager,
                                    Some(&plugin_endpoint.reference.plugin_spec),
                                    &plugin_endpoint.reference.provider_id,
                                    upstream_model_id,
                                    AiProtocol::OpenAiChat,
                                    Some(&selected_account),
                                )
                                .await
                                {
                                    Ok(resolved) => {
                                        effective_endpoint.base_url = resolved.base_url;
                                        effective_endpoint.npm = resolved.npm;
                                    }
                                    Err(message) => {
                                        let mut response = plugin_failure_response(
                                            route,
                                            502,
                                            "plugin_provider_unavailable",
                                            &message,
                                        );
                                        response.requested_model =
                                            Some(inbound.requested_model.clone());
                                        response.upstream_model_id =
                                            Some(upstream_model_id.to_string());
                                        return Ok(response);
                                    }
                                }
                            }
                            rate_limit_session = Some(session);
                        }
                        Err(rejection) => {
                            let mut response = channel_rate_limit::local_rate_limit_response(
                                route,
                                &rejection,
                                Some(&identity.provider_id),
                                Some(&identity.provider_name),
                            );
                            response.requested_model = Some(inbound.requested_model.clone());
                            response.upstream_model_id = Some(upstream_model_id.to_string());
                            return Ok(response);
                        }
                    }
                }
            }
            execute_plugin_non_chat_endpoint(
                context,
                manager,
                request,
                db,
                route,
                &effective_endpoint,
                inbound,
                prepared,
                upstream_model_id,
                rate_limit_session,
            )
            .await
        }
    };
    match result {
        Ok(mut response) => {
            if response.rate_limit_rejection.is_none() {
                let lease = lease_slot.lock().ok().and_then(|mut slot| slot.take());
                channel_rate_limit::attach_rate_limit_lease(&mut response, lease);
            }
            Ok(response)
        }
        Err(error) => Err(error),
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_custom_non_chat_endpoint(
    context: &GatewayRuntimeContext,
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    route: &GatewayRoute,
    endpoint: &CustomChannelRequestEndpoint,
    inbound: &InboundNonChatRequest,
    prepared_body: &PreparedRequestBody,
    response_bridge: Option<&NonChatResponseBridge>,
    upstream_model_id: &str,
    initial_key: Option<&str>,
    rate_limit_session: Option<&channel_rate_limit::CustomRateLimitSession>,
) -> Result<DebugHttpResponse, GatewayForwardError> {
    let settings = context.settings_snapshot();
    let stream_requested = inbound.stream_requested;
    let query = strip_gateway_api_key_query(route.query.as_deref());
    let gemini_batch = gemini_batch_for_upstream(inbound, endpoint.format);
    let url = build_non_chat_url(
        &endpoint.base_url,
        endpoint.custom_path.as_deref(),
        endpoint.format,
        inbound.request_type,
        upstream_model_id,
        gemini_batch,
        query.as_deref(),
    )
    .map_err(|message| GatewayForwardError::new(message, GatewayFailureKind::GatewayParse))?;
    ensure_not_self_loopback(&url, &context.self_loopback_listen_addrs())
        .await
        .map_err(|message| GatewayForwardError::new(message, GatewayFailureKind::Connection))?;

    let identity = NonChatEndpointIdentity::from_custom(endpoint);
    let accept_header = accept_header_for(inbound);
    let (body_bytes, request_content_type) = match prepared_body {
        PreparedRequestBody::Json(value) => {
            let mut final_body = value.clone();
            if !endpoint.body_overrides.is_empty() {
                custom_channels::apply_custom_body_overrides(
                    &endpoint.body_overrides,
                    &mut final_body,
                );
            }
            let body_bytes = serde_json::to_vec(&final_body).map_err(|error| {
                GatewayForwardError::new(
                    format!("Failed to serialize non-chat request body: {error}"),
                    GatewayFailureKind::GatewayParse,
                )
            })?;
            (body_bytes, "application/json".to_string())
        }
        PreparedRequestBody::Multipart { content_type, body } => {
            (body.clone(), content_type.clone())
        }
    };

    let (http_response, sent_headers) = match send_non_chat_upstream_request(
        context,
        request,
        db,
        route,
        endpoint,
        &url,
        reqwest::Method::POST,
        &request_content_type,
        accept_header,
        Some(&body_bytes),
        stream_requested,
        initial_key,
        rate_limit_session,
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(rejection)) => {
            let mut response = channel_rate_limit::local_rate_limit_response(
                route,
                &rejection,
                Some(&identity.provider_id),
                Some(&identity.provider_name),
            );
            response.requested_model = Some(inbound.requested_model.clone());
            response.upstream_model_id = Some(upstream_model_id.to_string());
            return Ok(response);
        }
        Err(error) => return Err(error),
    };

    let status = http_response.status().as_u16();
    let is_success_status = (200..400).contains(&status);
    let upstream_headers = filtered_response_headers(http_response.headers());
    let capture_headers = settings.store_headers.then(|| sent_headers.clone());

    if is_success_status && stream_requested {
        let stream = http_response.bytes_stream().map(|chunk| {
            chunk
                .map(|bytes| bytes.to_vec())
                .map_err(|error| describe_reqwest_error(&error))
        });
        return Ok(build_non_chat_streaming_response(
            route,
            &identity,
            inbound,
            upstream_model_id,
            url.as_str(),
            status,
            upstream_headers,
            Box::pin(stream),
            body_bytes,
            capture_headers,
            None,
        ));
    }

    let content_encoding = get_content_encoding_from_pairs(&upstream_headers);
    let raw_body = http_response
        .bytes()
        .await
        .map_err(|error| {
            GatewayForwardError::new(
                describe_reqwest_error(&error),
                classify_transport_error(&error),
            )
        })?
        .to_vec();
    let (decoded_body, decompressed) = maybe_decompress_encoded_body(
        content_encoding.as_deref(),
        raw_body,
        MAX_DECOMPRESSED_BODY_BYTES,
    )
    .map_err(|error| {
        GatewayForwardError::new(
            format!("Failed to decompress non-chat upstream response: {error}"),
            GatewayFailureKind::GatewayParse,
        )
    })?;
    let mut response_headers = upstream_headers;
    if decompressed {
        strip_decoded_entity_headers(&mut response_headers);
    }
    Ok(shape_non_chat_buffered_response(
        route,
        &identity,
        inbound,
        endpoint.format,
        upstream_model_id,
        url.as_str(),
        BufferedNonChatResponse {
            status,
            headers: response_headers,
            body: decoded_body,
            upstream_request_body: body_bytes,
            upstream_request_headers: capture_headers,
            plugin_account: None,
        },
        response_bridge,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn execute_plugin_non_chat_endpoint(
    context: &GatewayRuntimeContext,
    manager: &PluginManagerState,
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    route: &GatewayRoute,
    endpoint: &PluginNonChatEndpoint,
    inbound: &InboundNonChatRequest,
    prepared: &PreparedNonChatUpstream,
    upstream_model_id: &str,
    rate_limit_session: Option<Arc<channel_rate_limit::PluginRateLimitSession>>,
) -> Result<DebugHttpResponse, GatewayForwardError> {
    match endpoint.target.transport {
        PluginNonChatTransport::GeminiGenerateContentImage => {
            return execute_plugin_gemini_image_endpoint(
                context,
                manager,
                request,
                db,
                route,
                endpoint,
                inbound,
                upstream_model_id,
                rate_limit_session,
            )
            .await;
        }
        PluginNonChatTransport::StandardOpenAiCompat => {}
    }
    let settings = context.settings_snapshot();
    let identity = NonChatEndpointIdentity::from_plugin(&endpoint.target);
    let stream_requested = inbound.stream_requested;
    let query = strip_gateway_api_key_query(route.query.as_deref());
    let upstream_format = endpoint.target.target_format;
    let gemini_batch = gemini_batch_for_upstream(inbound, upstream_format);
    let url = build_plugin_non_chat_url(
        &endpoint.base_url,
        upstream_format,
        inbound.request_type,
        upstream_model_id,
        gemini_batch,
        query.as_deref(),
    )
    .map_err(|message| GatewayForwardError::new(message, GatewayFailureKind::GatewayParse))?;
    ensure_plugin_non_chat_loopback(&url, context).await?;

    let overlays = load_plugin_provider_request_overlays(db, &endpoint.reference.provider_id);
    let accept_header = accept_header_for(inbound);
    let (body_bytes, request_content_type) = match &prepared.body {
        PreparedRequestBody::Json(value) => {
            let mut final_body = value.clone();
            apply_plugin_body_overrides(&mut final_body, &overlays.body_overrides);
            let body_bytes = serde_json::to_vec(&final_body).map_err(|error| {
                GatewayForwardError::new(
                    format!("Failed to serialize non-chat request body: {error}"),
                    GatewayFailureKind::GatewayParse,
                )
            })?;
            (body_bytes, "application/json".to_string())
        }
        PreparedRequestBody::Multipart { content_type, body } => {
            (body.clone(), content_type.clone())
        }
    };
    let mut headers = build_plugin_request_headers(request, &request_content_type, accept_header);
    apply_plugin_request_header_overrides(&mut headers, &overlays.header_overrides);
    let session_key = model_router::extract_session_key(&request.headers, &request.body);
    let timeout_secs = effective_app_config_for_route(&settings, route)
        .non_streaming_timeout_secs
        .max(1);
    let reply = gateway_bridge::send_via_plugin_host_with_account_check(
        manager,
        &endpoint.reference,
        &endpoint.npm,
        upstream_model_id,
        url.as_str(),
        "POST",
        &headers,
        &body_bytes,
        None,
        &endpoint.initial_account,
        session_key.as_deref(),
        None,
        {
            let rate_limit_session = rate_limit_session.clone();
            move |next_account| {
                let rate_limit_session = rate_limit_session.clone();
                async move {
                    match rate_limit_session {
                        Some(session) => session.admit_account(&next_account).await.is_ok(),
                        None => true,
                    }
                }
            }
        },
    )
    .await
    .map_err(|message| {
        GatewayForwardError::new(
            format!("Plugin upstream request failed: {message}"),
            GatewayFailureKind::Connection,
        )
    })?;
    let plugin_account = Some(reply.account.clone());
    let status = reply.status;
    let upstream_headers = filtered_response_headers(&reply.headers);
    let capture_headers = settings.store_headers.then(|| header_map_pairs(&headers));
    let is_success_status = (200..400).contains(&status);
    if is_success_status && stream_requested {
        return Ok(build_non_chat_streaming_response(
            route,
            &identity,
            inbound,
            upstream_model_id,
            url.as_str(),
            status,
            upstream_headers,
            reply.body,
            body_bytes,
            capture_headers,
            plugin_account,
        ));
    }
    let decoded_body = collect_plugin_reply_body(reply.body, timeout_secs).await?;
    Ok(shape_non_chat_buffered_response(
        route,
        &identity,
        inbound,
        upstream_format,
        upstream_model_id,
        url.as_str(),
        BufferedNonChatResponse {
            status,
            headers: upstream_headers,
            body: decoded_body,
            upstream_request_body: body_bytes,
            upstream_request_headers: capture_headers,
            plugin_account,
        },
        prepared.response_bridge.as_ref(),
    ))
}

#[allow(clippy::too_many_arguments)]
async fn execute_plugin_gemini_image_endpoint(
    context: &GatewayRuntimeContext,
    manager: &PluginManagerState,
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    route: &GatewayRoute,
    endpoint: &PluginNonChatEndpoint,
    inbound: &InboundNonChatRequest,
    upstream_model_id: &str,
    rate_limit_session: Option<Arc<channel_rate_limit::PluginRateLimitSession>>,
) -> Result<DebugHttpResponse, GatewayForwardError> {
    if inbound.stream_requested {
        return Ok(bad_request_response(
            route,
            "streaming is not supported for Gemini generateContent image models",
        ));
    }
    let parse_result = match inbound.request_type {
        GatewayRequestType::ImageGeneration => match &inbound.body_format {
            InboundBodyFormat::Json => {
                gemini_image::parse_openai_image_generation_input(&inbound.raw_body)
            }
            InboundBodyFormat::Multipart { .. } => {
                Err("image generation requests must use application/json".to_string())
            }
        },
        GatewayRequestType::ImageEdit => match &inbound.body_format {
            InboundBodyFormat::Json => {
                gemini_image::parse_openai_image_edit_json_input(&inbound.raw_body)
            }
            InboundBodyFormat::Multipart { content_type } => {
                gemini_image::parse_openai_image_edit_multipart_input(content_type, &request.body)
            }
        },
        _ => Err(format!(
            "Gemini image transport does not serve {} requests",
            inbound.request_type.as_str()
        )),
    };
    let input = match parse_result {
        Ok(input) => input,
        Err(message) => return Ok(bad_request_response(route, &message)),
    };
    let settings = context.settings_snapshot();
    let identity = NonChatEndpointIdentity::from_plugin(&endpoint.target);
    let overlays = load_plugin_provider_request_overlays(db, &endpoint.reference.provider_id);
    let mut upstream_body_value =
        gemini_image::build_gemini_generate_content_body(&input, upstream_model_id);
    apply_plugin_body_overrides(&mut upstream_body_value, &overlays.body_overrides);
    let request_body_bytes = serde_json::to_vec(&upstream_body_value).map_err(|error| {
        GatewayForwardError::new(
            format!("Failed to serialize Gemini image request body: {error}"),
            GatewayFailureKind::GatewayParse,
        )
    })?;
    let target_url =
        gemini_image::build_gemini_image_target_url(&endpoint.base_url, upstream_model_id);
    ensure_plugin_url_string_loopback(&target_url, context).await?;
    let mut headers =
        build_plugin_request_headers(request, "application/json", "application/json");
    apply_plugin_request_header_overrides(&mut headers, &overlays.header_overrides);
    let capture_headers = settings.store_headers.then(|| header_map_pairs(&headers));
    let session_key = model_router::extract_session_key(&request.headers, &request.body);
    let timeout_secs = effective_app_config_for_route(&settings, route)
        .non_streaming_timeout_secs
        .max(1);
    let mut current_account = endpoint.initial_account.clone();
    let mut results = Vec::with_capacity(input.n);
    let mut last_status = 200_u16;
    let mut last_plugin_account: Option<String> = None;
    let mut last_raw_body: Option<Vec<u8>> = None;
    for _ in 0..input.n {
        let reply = gateway_bridge::send_via_plugin_host_with_account_check(
            manager,
            &endpoint.reference,
            &endpoint.npm,
            upstream_model_id,
            &target_url,
            "POST",
            &headers,
            &request_body_bytes,
            None,
            &current_account,
            session_key.as_deref(),
            None,
            {
                let rate_limit_session = rate_limit_session.clone();
                move |next_account| {
                    let rate_limit_session = rate_limit_session.clone();
                    async move {
                        match rate_limit_session {
                            Some(session) => session.admit_account(&next_account).await.is_ok(),
                            None => true,
                        }
                    }
                }
            },
        )
        .await
        .map_err(|message| {
            GatewayForwardError::new(
                format!("Plugin upstream request failed: {message}"),
                GatewayFailureKind::Connection,
            )
        })?;
        let plugin_account = reply.account.clone();
        let status = reply.status;
        let reply_headers = filtered_response_headers(&reply.headers);
        let response_body = collect_plugin_reply_body(reply.body, timeout_secs).await?;
        last_status = status;
        last_plugin_account = Some(plugin_account.clone());
        current_account = plugin_account;
        last_raw_body = Some(response_body.clone());
        if !(200..300).contains(&status) {
            return Ok(non_chat_status_error_response(
                route,
                &identity,
                &inbound.requested_model,
                upstream_model_id,
                &target_url,
                status,
                reply_headers,
                response_body,
                Some(&request_body_bytes),
                capture_headers,
                last_plugin_account.as_deref(),
                format!("Gemini image upstream returned status {status}"),
            ));
        }
        let content_type = reply_headers
            .iter()
            .find_map(|(name, value)| {
                name.eq_ignore_ascii_case("content-type")
                    .then_some(value.as_str())
            })
            .unwrap_or_default()
            .to_string();
        match gemini_image::parse_gemini_image_response(&content_type, &response_body) {
            Ok(result) => results.push(result),
            Err(message) => {
                return Ok(non_chat_adapt_failure_response(
                    route,
                    &identity,
                    &inbound.requested_model,
                    upstream_model_id,
                    &target_url,
                    status,
                    &request_body_bytes,
                    capture_headers,
                    response_body,
                    last_plugin_account.as_deref(),
                    invalid_upstream(message),
                ));
            }
        }
    }
    let response_body_value = gemini_image::build_openai_images_response(&results);
    let response_body = serde_json::to_vec(&response_body_value).map_err(|error| {
        GatewayForwardError::new(
            format!("Failed to serialize Gemini image response: {error}"),
            GatewayFailureKind::GatewayParse,
        )
    })?;
    let response_body_len = response_body.len() as u64;
    let token_usage = from_non_chat_response_body(&response_body);
    let upstream_response_body_bytes = last_raw_body
        .as_ref()
        .map_or(0, |body| body.len() as u64);
    let mut response = json_response(
        200,
        status_text_for(200),
        Value::Null,
        &route.route_name,
        Some(target_url.clone()),
        "non-chat Gemini image upstream response",
    );
    response.headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    response.token_usage = token_usage;
    response.body = response_body;
    response.response_body_bytes = response_body_len;
    response.upstream_request_body = Some(request_body_bytes);
    response.upstream_request_headers = capture_headers;
    response.upstream_response_body = last_raw_body;
    response.upstream_response_body_bytes = upstream_response_body_bytes;
    response.upstream_status_code = Some(last_status);
    response.plugin_account = last_plugin_account;
    apply_endpoint_metadata(
        &mut response,
        route,
        &identity,
        &inbound.requested_model,
        upstream_model_id,
        &target_url,
    );
    Ok(response)
}

#[allow(clippy::too_many_arguments)]
fn transport_failure_response(
    route: &GatewayRoute,
    identity: &NonChatEndpointIdentity,
    requested_model: &str,
    upstream_model_id: &str,
    message: &str,
    category: &str,
    plugin_account: Option<&str>,
) -> DebugHttpResponse {
    let mut response = json_response(
        502,
        "Bad Gateway",
        json!({"error": "upstream_forward_failed", "message": message}),
        &route.route_name,
        None,
        "non-chat upstream request failed before a response was available",
    );
    response.cli_key = Some(route.cli_key);
    response.provider_id = Some(identity.provider_id.clone());
    response.provider_name = Some(identity.provider_name.clone());
    response.requested_model = Some(requested_model.to_string());
    response.upstream_model_id = Some(upstream_model_id.to_string());
    response.error_category = Some(category.to_string());
    response.plugin_account = plugin_account.map(str::to_string);
    response
}

fn bad_request_response(route: &GatewayRoute, message: &str) -> DebugHttpResponse {
    plugin_failure_response(route, 400, "invalid_request", message)
}

// ---- Video task persistence and task operations ----------------------------

fn video_task_not_found_response(route: &GatewayRoute) -> DebugHttpResponse {
    plugin_failure_response(
        route,
        404,
        "video_task_not_found",
        "Video task was not found.",
    )
}

pub(super) fn record_video_task_from_response(
    db: &SqliteDbState,
    provider_id: &str,
    endpoint_format: ChannelEndpointFormat,
    inbound: &InboundNonChatRequest,
    upstream_model_id: &str,
    api_key_id: Option<&str>,
    response: &DebugHttpResponse,
) {
    if !(200..300).contains(&response.status_code) {
        log::warn!(
            "Video create upstream returned status {}; never recorded a video task",
            response.status_code
        );
        return;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&response.body) else {
        log::warn!("Video create response is not JSON; never recorded a video task");
        return;
    };
    let Some(task_id) = value
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        log::warn!("Video create response has no task id; never recorded a video task");
        return;
    };
    let record = VideoTaskRecord {
        task_id: task_id.to_string(),
        channel_id: provider_id.to_string(),
        endpoint_format,
        upstream_task_id: task_id.to_string(),
        requested_model: inbound.requested_model.clone(),
        upstream_model: upstream_model_id.to_string(),
        api_key_id: api_key_id.map(str::to_string),
        // Plugin replies name the account that served them; custom channels
        // have no plugin account and stay unpinned.
        account_key: response.plugin_account.clone(),
        created_at: Utc::now().to_rfc3339(),
    };
    if let Err(error) = video_tasks::put_video_task(db, &record) {
        log::warn!("Failed to persist video task '{}': {}", record.task_id, error);
    }
}

/// Verify that the authenticated API key owns a video task and may still use
/// the channel that owns it.
///
/// A key that did not create the task gets the same `404` as a missing task so
/// the response never reveals other keys' tasks; a key that still owns the
/// task but lost its channel scope gets `403`.
fn authorize_video_task_access(
    route: &GatewayRoute,
    task: &VideoTaskRecord,
    auth_key: Option<&AuthenticatedApiKey>,
) -> Result<(), DebugHttpResponse> {
    if let Some(key) = auth_key {
        if task.api_key_id.as_deref() != Some(key.id.as_str()) {
            return Err(video_task_not_found_response(route));
        }
        if !key.allows_channel(&task.channel_id) {
            return Err(plugin_failure_response(
                route,
                403,
                "api_key_channel_forbidden",
                "This API key is not allowed to use the channel that owns this video task.",
            ));
        }
        if !key.allows_model(&task.requested_model) {
            return Err(plugin_model_forbidden_response(route, &task.requested_model));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn finish_video_task_response(
    db: &SqliteDbState,
    route: &GatewayRoute,
    inbound_format: ChannelEndpointFormat,
    task: &VideoTaskRecord,
    requested_model: &str,
    upstream_model: &str,
    method: &reqwest::Method,
    identity: &NonChatEndpointIdentity,
    upstream_format: ChannelEndpointFormat,
    upstream_url: &str,
    status: u16,
    mut response_headers: Vec<(String, String)>,
    decoded_body: Vec<u8>,
    capture_headers: Option<Vec<(String, String)>>,
    plugin_account: Option<String>,
) -> DebugHttpResponse {
    let is_success = (200..300).contains(&status);
    if !is_success {
        let mut response = json_response(
            status,
            status_text_for(status),
            Value::Null,
            &route.route_name,
            Some(upstream_url.to_string()),
            "video task upstream returned an error status",
        );
        response.headers = response_headers;
        if response.headers.is_empty() {
            response
                .headers
                .push(("Content-Type".to_string(), "application/json".to_string()));
        }
        let failure_kind =
            classify_status_failure(status).unwrap_or(GatewayFailureKind::UpstreamBadRequest);
        let category = model_health::classify_failure(failure_kind).category;
        let decoded_len = decoded_body.len() as u64;
        response.body = decoded_body.clone();
        response.response_body_bytes = decoded_len;
        response.upstream_request_headers = capture_headers;
        response.upstream_response_body = Some(decoded_body);
        response.upstream_response_body_bytes = decoded_len;
        response.upstream_status_code = Some(status);
        response.error_category = Some(category.to_string());
        response.plugin_account = plugin_account;
        response.note = format!("video task upstream returned status {status}");
        apply_endpoint_metadata(
            &mut response,
            route,
            identity,
            requested_model,
            upstream_model,
            upstream_url,
        );
        return response;
    }
    match method.as_str() {
        "DELETE" => {
            if let Err(error) = video_tasks::delete_video_task(db, &task.task_id) {
                log::warn!(
                    "Failed to delete video task '{}' record: {}",
                    task.task_id,
                    error
                );
            }
            let mut response = if inbound_format == ChannelEndpointFormat::SeedanceVideo {
                let mut response = empty_response(
                    204,
                    "No Content",
                    &route.route_name,
                    "video task deleted",
                );
                response.upstream_request_headers = capture_headers;
                response.upstream_response_body = Some(decoded_body.clone());
                response.upstream_response_body_bytes = decoded_body.len() as u64;
                response.upstream_status_code = Some(status);
                response
            } else {
                let mut response = json_response(
                    200,
                    status_text_for(200),
                    json!({
                        "id": task.task_id,
                        "object": "video.deleted",
                        "deleted": true,
                    }),
                    &route.route_name,
                    Some(upstream_url.to_string()),
                    "video task deleted",
                );
                response.upstream_request_headers = capture_headers;
                response.upstream_response_body = Some(decoded_body.clone());
                response.upstream_response_body_bytes = decoded_body.len() as u64;
                response.upstream_status_code = Some(status);
                response.token_usage = from_non_chat_response_body(&response.body);
                response
            };
            response.plugin_account = plugin_account;
            apply_endpoint_metadata(
                &mut response,
                route,
                identity,
                requested_model,
                upstream_model,
                upstream_url,
            );
            response
        }
        _ => match adapt_video_task_get_response(
            inbound_format,
            upstream_format,
            task,
            &decoded_body,
        ) {
            Ok(adapted_body) => {
                let adapted_len = adapted_body.len() as u64;
                let decoded_len = decoded_body.len() as u64;
                set_json_content_type(&mut response_headers);
                let mut response = json_response(
                    status,
                    status_text_for(status),
                    Value::Null,
                    &route.route_name,
                    Some(upstream_url.to_string()),
                    "video task upstream response",
                );
                response.headers = response_headers;
                response.token_usage = from_non_chat_response_body(&adapted_body);
                response.body = adapted_body;
                response.response_body_bytes = adapted_len;
                response.upstream_request_headers = capture_headers;
                response.upstream_response_body = Some(decoded_body);
                response.upstream_response_body_bytes = decoded_len;
                response.upstream_status_code = Some(status);
                response.plugin_account = plugin_account;
                apply_endpoint_metadata(
                    &mut response,
                    route,
                    identity,
                    requested_model,
                    upstream_model,
                    upstream_url,
                );
                response
            }
            Err(error) => {
                let mut response = plugin_failure_response(route, 502, error.code, &error.message);
                response.upstream_request_headers = capture_headers;
                response.upstream_response_body_bytes = decoded_body.len() as u64;
                response.upstream_response_body = Some(decoded_body);
                response.upstream_status_code = Some(status);
                response.plugin_account = plugin_account;
                response.note = error.message;
                apply_endpoint_metadata(
                    &mut response,
                    route,
                    identity,
                    requested_model,
                    upstream_model,
                    upstream_url,
                );
                response
            }
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn route_video_task_request(
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
    route: &GatewayRoute,
    plugin_route: &PluginRoute,
    inbound_format: ChannelEndpointFormat,
    task_id: &str,
    auth_key: Option<&AuthenticatedApiKey>,
    options: &GatewayRequestOptions,
) -> DebugHttpResponse {
    let task = match video_tasks::get_video_task(db, task_id) {
        Ok(Some(task)) => task,
        Ok(None) => return video_task_not_found_response(route),
        Err(error) => {
            return plugin_failure_response(route, 502, "video_task_store_unavailable", &error)
        }
    };
    if let Err(response) = authorize_video_task_access(route, &task, auth_key) {
        return response;
    }
    if !model_router::is_model_router_provider(&plugin_route.provider_id, None)
        && plugin_route.provider_id != task.channel_id
    {
        return video_task_not_found_response(route);
    }
    let method = if request.method == "DELETE" {
        reqwest::Method::DELETE
    } else {
        reqwest::Method::GET
    };
    let query = strip_gateway_api_key_query(route.query.as_deref());
    let settings = context.settings_snapshot();
    if custom_channels::is_custom_provider(&task.channel_id, None) {
        let endpoint = match custom_channels::resolve_custom_channel_endpoint_for_request(
            db,
            &task.channel_id,
            &task.requested_model,
            GatewayRequestType::Video,
            Some(task.endpoint_format),
        ) {
            Ok(endpoint) => endpoint,
            Err(error @ CustomChannelEndpointResolveError::NotCapable { .. }) => {
                return plugin_failure_response(
                    route,
                    501,
                    "unsupported_endpoint",
                    &error.to_string(),
                );
            }
            Err(error) => {
                return plugin_failure_response(
                    route,
                    502,
                    "custom_channel_unavailable",
                    &error.to_string(),
                )
            }
        };
        let identity = NonChatEndpointIdentity::from_custom(&endpoint);
        let url = match build_video_task_url(
            &endpoint.base_url,
            endpoint.custom_path.as_deref(),
            endpoint.format,
            &task.upstream_task_id,
            query.as_deref(),
        ) {
            Ok(url) => url,
            Err(message) => {
                return plugin_failure_response(route, 502, "upstream_forward_failed", &message)
            }
        };
        if let Err(message) =
            ensure_not_self_loopback(&url, &context.self_loopback_listen_addrs()).await
        {
            return transport_failure_response(
                route,
                &identity,
                &task.requested_model,
                &task.upstream_model,
                &message,
                "connection",
                None,
            );
        }
        let (http_response, sent_headers) = match send_non_chat_upstream_request(
            context,
            request,
            db,
            route,
            &endpoint,
            &url,
            method.clone(),
            "",
            "application/json",
            None,
            false,
            None,
            None,
        )
        .await
        {
            Ok(Ok(pair)) => pair,
            Ok(Err(rejection)) => {
                let mut response = channel_rate_limit::local_rate_limit_response(
                    route,
                    &rejection,
                    Some(&identity.provider_id),
                    Some(&identity.provider_name),
                );
                response.requested_model = Some(task.requested_model.clone());
                response.upstream_model_id = Some(task.upstream_model.clone());
                return response;
            }
            Err(error) => {
                let category = model_health::classify_failure(error.kind).category;
                let message = sanitize_attempt_error_text(context, &error.message);
                return transport_failure_response(
                    route,
                    &identity,
                    &task.requested_model,
                    &task.upstream_model,
                    &message,
                    category,
                    None,
                );
            }
        };
        let capture_headers = settings.store_headers.then(|| sent_headers.clone());
        let status = http_response.status().as_u16();
        let upstream_headers = filtered_response_headers(http_response.headers());
        let content_encoding = get_content_encoding_from_pairs(&upstream_headers);
        let raw_body = match http_response.bytes().await {
            Ok(bytes) => bytes.to_vec(),
            Err(error) => {
                let failure_kind = classify_transport_error(&error);
                let category = model_health::classify_failure(failure_kind).category;
                let message =
                    sanitize_attempt_error_text(context, &describe_reqwest_error(&error));
                return transport_failure_response(
                    route,
                    &identity,
                    &task.requested_model,
                    &task.upstream_model,
                    &message,
                    category,
                    None,
                );
            }
        };
        let (decoded_body, decompressed) = match maybe_decompress_encoded_body(
            content_encoding.as_deref(),
            raw_body,
            MAX_DECOMPRESSED_BODY_BYTES,
        ) {
            Ok(pair) => pair,
            Err(error) => {
                return plugin_failure_response(
                    route,
                    502,
                    "invalid_upstream_response",
                    &format!("Failed to decompress video upstream response: {error}"),
                );
            }
        };
        let mut response_headers = upstream_headers;
        if decompressed {
            strip_decoded_entity_headers(&mut response_headers);
        }
        return finish_video_task_response(
            db,
            route,
            inbound_format,
            &task,
            &task.requested_model,
            &task.upstream_model,
            &method,
            &identity,
            endpoint.format,
            url.as_str(),
            status,
            response_headers,
            decoded_body,
            capture_headers,
            None,
        );
    }

    let Some(manager) = context.plugin_manager.as_ref() else {
        return plugin_failure_response(
            route,
            503,
            "plugin_runtime_missing",
            "The plugin runtime is not available in this build session.",
        );
    };
    let rows = match gateway_bridge::list_plugin_provider_rows(manager, false).await {
        Ok(rows) => rows,
        Err(message) => {
            return plugin_failure_response(route, 502, "plugin_provider_unavailable", &message)
        }
    };
    let row = match gateway_bridge::find_plugin_provider_row(&rows, None, &task.channel_id) {
        Ok(row) => row,
        Err(message) => {
            return plugin_failure_response(route, 502, "plugin_provider_unavailable", &message)
        }
    };
    if !gateway_bridge::is_direct_local_caller(options.peer_ip, &request.headers)
        && gateway_bridge::is_local_folder_provider_cached(manager, &row.id, Some(&row.spec))
    {
        return plugin_failure_response(
            route,
            403,
            "local_folder_only",
            "This plugin channel runs a local folder on this computer and only allows direct local requests.",
        );
    }
    let lookup_model = if task.upstream_model.trim().is_empty() {
        task.requested_model.as_str()
    } else {
        task.upstream_model.as_str()
    };
    let target = match gateway_bridge::resolve_plugin_non_chat_target(
        row,
        lookup_model,
        GatewayRequestType::Video,
        inbound_format,
    ) {
        Ok(target) => target,
        Err(PluginNonChatResolveError::DecideUnsaid(message)) => {
            return bad_request_response(route, &message);
        }
        Err(PluginNonChatResolveError::NotCapable {
            available_capabilities,
        }) => {
            let message = format!(
                "Plugin channel '{}' has no endpoint capable of {} requests for model '{}' (available capabilities: {}).",
                task.channel_id,
                GatewayRequestType::Video.as_str(),
                lookup_model,
                if available_capabilities.is_empty() {
                    "none".to_string()
                } else {
                    available_capabilities.join(", ")
                }
            );
            return plugin_failure_response(route, 501, "unsupported_endpoint", &message);
        }
    };
    let session_key = model_router::extract_session_key(&request.headers, &request.body);
    // The account that created the task is pinned: a stored `account_key`
    // makes the reference Single, so a 401/429 never switches to another
    // account for this task's GET/DELETE.
    let endpoint = match build_plugin_non_chat_endpoint(
        manager,
        target,
        lookup_model,
        task.account_key.as_deref(),
        session_key.as_deref(),
    )
    .await
    {
        Ok(endpoint) => endpoint,
        Err(message) => {
            return plugin_failure_response(route, 502, "plugin_provider_unavailable", &message)
        }
    };
    let identity = NonChatEndpointIdentity::from_plugin(&endpoint.target);
    let upstream_model_id = if task.upstream_model.trim().is_empty() {
        endpoint.target.upstream_model_id.clone()
    } else {
        task.upstream_model.clone()
    };
    let url = match build_plugin_video_task_url(
        &endpoint.base_url,
        &task.upstream_task_id,
        query.as_deref(),
    ) {
        Ok(url) => url,
        Err(message) => {
            return plugin_failure_response(route, 502, "upstream_forward_failed", &message)
        }
    };
    if let Err(error) = ensure_plugin_non_chat_loopback(&url, context).await {
        let message = sanitize_attempt_error_text(context, &error.message);
        return transport_failure_response(
            route,
            &identity,
            &task.requested_model,
            &upstream_model_id,
            &message,
            "connection",
            Some(endpoint.initial_account.as_str()),
        );
    }
    let overlays = load_plugin_provider_request_overlays(db, &endpoint.reference.provider_id);
    let mut headers = build_plugin_request_headers(request, "", "application/json");
    apply_plugin_request_header_overrides(&mut headers, &overlays.header_overrides);
    let timeout_secs = effective_app_config_for_route(&settings, route)
        .non_streaming_timeout_secs
        .max(1);
    let reply = match gateway_bridge::send_via_plugin_host_with_account_check(
        manager,
        &endpoint.reference,
        &endpoint.npm,
        &upstream_model_id,
        url.as_str(),
        method.as_str(),
        &headers,
        &[],
        None,
        &endpoint.initial_account,
        session_key.as_deref(),
        None,
        |_account| std::future::ready(true),
    )
    .await
    {
        Ok(reply) => reply,
        Err(message) => {
            let message = sanitize_attempt_error_text(
                context,
                &format!("Plugin upstream request failed: {message}"),
            );
            return transport_failure_response(
                route,
                &identity,
                &task.requested_model,
                &upstream_model_id,
                &message,
                "connection",
                Some(endpoint.initial_account.as_str()),
            );
        }
    };
    let plugin_account = Some(reply.account.clone());
    let capture_headers = settings
        .store_headers
        .then(|| header_map_pairs(&headers));
    let status = reply.status;
    let upstream_headers = filtered_response_headers(&reply.headers);
    let decoded_body = match collect_plugin_reply_body(reply.body, timeout_secs).await {
        Ok(body) => body,
        Err(error) => {
            let category = model_health::classify_failure(error.kind).category;
            let message = sanitize_attempt_error_text(context, &error.message);
            return transport_failure_response(
                route,
                &identity,
                &task.requested_model,
                &upstream_model_id,
                &message,
                category,
                plugin_account.as_deref(),
            );
        }
    };
    finish_video_task_response(
        db,
        route,
        inbound_format,
        &task,
        &task.requested_model,
        &upstream_model_id,
        &method,
        &identity,
        endpoint.target.target_format,
        url.as_str(),
        status,
        upstream_headers,
        decoded_body,
        capture_headers,
        plugin_account,
    )
}

// ---- Direct plugin route handler -------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) async fn route_plugin_non_chat_request(
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
    route: &GatewayRoute,
    plugin_route: &PluginRoute,
    request_type: GatewayRequestType,
    inbound_format: ChannelEndpointFormat,
    auth_key: Option<&AuthenticatedApiKey>,
    options: &GatewayRequestOptions,
) -> DebugHttpResponse {
    if request_type == GatewayRequestType::Video {
        if let Some(task_id) = plugin_route.video_task_id.as_deref() {
            return route_video_task_request(
                request,
                db,
                context,
                route,
                plugin_route,
                inbound_format,
                task_id,
                auth_key,
                options,
            )
            .await;
        }
    }
    let inbound = match parse_inbound_request(
        request,
        request_type,
        inbound_format,
        &plugin_route.forwarded_path,
    ) {
        Ok(inbound) => inbound,
        Err(message) => return bad_request_response(route, &message),
    };
    if let Some(key) = auth_key {
        if !key.allows_model(&inbound.requested_model) {
            return plugin_model_forbidden_response(route, &inbound.requested_model);
        }
    }
    if model_router::is_model_router_provider(&plugin_route.provider_id, None) {
        return forward_non_chat_model_router(
            request, db, context, route, &inbound, auth_key, options,
        )
        .await;
    }
    let rate_limit_enabled = !channel_rate_limit::request_is_rate_limit_exempt(request, options);
    let manager = context.plugin_manager.as_ref();
    let endpoint: NonChatEndpoint;
    if custom_channels::is_custom_provider(&plugin_route.provider_id, None) {
        let resolved = match custom_channels::resolve_custom_channel_endpoint_for_request(
            db,
            &plugin_route.provider_id,
            &inbound.requested_model,
            inbound.request_type,
            Some(inbound.inbound_format),
        ) {
            Ok(endpoint) => endpoint,
            Err(error @ CustomChannelEndpointResolveError::NotCapable { .. }) => {
                return plugin_failure_response(
                    route,
                    501,
                    "unsupported_endpoint",
                    &error.to_string(),
                );
            }
            Err(error) => {
                return plugin_failure_response(
                    route,
                    502,
                    "custom_channel_unavailable",
                    &error.to_string(),
                )
            }
        };
        endpoint = NonChatEndpoint::Custom(resolved);
    } else {
        let Some(manager) = manager else {
            return plugin_failure_response(
                route,
                503,
                "plugin_runtime_missing",
                "The plugin runtime is not available in this build session.",
            );
        };
        let rows = match gateway_bridge::list_plugin_provider_rows(manager, false).await {
            Ok(rows) => rows,
            Err(message) => {
                return plugin_failure_response(
                    route,
                    502,
                    "plugin_provider_unavailable",
                    &message,
                )
            }
        };
        let row = match gateway_bridge::find_plugin_provider_row(
            &rows,
            None,
            &plugin_route.provider_id,
        ) {
            Ok(row) => row,
            Err(message) => {
                return plugin_failure_response(route, 404, "plugin_provider_not_found", &message)
            }
        };
        if !gateway_bridge::is_direct_local_caller(options.peer_ip, &request.headers)
            && gateway_bridge::is_local_folder_provider_cached(manager, &row.id, Some(&row.spec))
        {
            return plugin_failure_response(
                route,
                403,
                "local_folder_only",
                "This plugin channel runs a local folder on this computer and only allows direct local requests.",
            );
        }
        let target = match gateway_bridge::resolve_plugin_non_chat_target(
            row,
            &inbound.requested_model,
            inbound.request_type,
            inbound.inbound_format,
        ) {
            Ok(target) => target,
            Err(PluginNonChatResolveError::DecideUnsaid(message)) => {
                let mut response = bad_request_response(route, &message);
                response.provider_id = Some(row.id.clone());
                response.provider_name = Some(if row.name.trim().is_empty() {
                    row.id.clone()
                } else {
                    row.name.clone()
                });
                response.requested_model = Some(inbound.requested_model.clone());
                return response;
            }
            Err(PluginNonChatResolveError::NotCapable {
                available_capabilities,
            }) => {
                let message = format!(
                    "Plugin channel '{}' has no endpoint capable of {} requests for model '{}' (available capabilities: {}).",
                    plugin_route.provider_id,
                    inbound.request_type.as_str(),
                    inbound.requested_model,
                    if available_capabilities.is_empty() {
                        "none".to_string()
                    } else {
                        available_capabilities.join(", ")
                    }
                );
                let mut response =
                    plugin_failure_response(route, 501, "unsupported_endpoint", &message);
                response.provider_id = Some(row.id.clone());
                response.provider_name = Some(if row.name.trim().is_empty() {
                    row.id.clone()
                } else {
                    row.name.clone()
                });
                response.requested_model = Some(inbound.requested_model.clone());
                return response;
            }
        };
        let lookup_model = target.upstream_model_id.clone();
        let session_key = model_router::extract_session_key(&request.headers, &request.body);
        let resolved = match build_plugin_non_chat_endpoint(
            manager,
            target,
            &lookup_model,
            plugin_route.account_key.as_deref(),
            session_key.as_deref(),
        )
        .await
        {
            Ok(endpoint) => endpoint,
            Err(message) => {
                return plugin_failure_response(
                    route,
                    502,
                    "plugin_provider_unavailable",
                    &message,
                )
            }
        };
        endpoint = NonChatEndpoint::Plugin(resolved);
    }
    let upstream_model_id = endpoint.upstream_model_id(&inbound.requested_model);
    let prepared = match prepare_non_chat_upstream(
        &inbound,
        &request.body,
        endpoint.format(),
        &upstream_model_id,
        endpoint.supports_systemone_images(),
    ) {
        Ok(prepared) => prepared,
        Err(message) => return bad_request_response(route, &message),
    };
    let identity = endpoint.identity();
    let rate_limit_models = channel_rate_limit::rate_limit_candidate_models(&[
        upstream_model_id.as_str(),
        inbound.requested_model.as_str(),
    ]);
    match execute_non_chat_endpoint(
        context,
        manager,
        request,
        db,
        route,
        &endpoint,
        &inbound,
        &prepared,
        &upstream_model_id,
        &rate_limit_models,
        rate_limit_enabled,
    )
    .await
    {
        Ok(response) => {
            if inbound.request_type == GatewayRequestType::Video {
                record_video_task_from_response(
                    db,
                    &identity.provider_id,
                    endpoint.format(),
                    &inbound,
                    &upstream_model_id,
                    auth_key.map(|key| key.id.as_str()),
                    &response,
                );
            }
            response
        }
        Err(error) => {
            let category = model_health::classify_failure(error.kind).category;
            let message = sanitize_attempt_error_text(context, &error.message);
            transport_failure_response(
                route,
                &identity,
                &inbound.requested_model,
                &upstream_model_id,
                &message,
                category,
                endpoint.plugin_account_hint(),
            )
        }
    }
}

// ---- Model router fan-out ---------------------------------------------------

fn non_chat_response_failure_kind(response: &DebugHttpResponse) -> Option<GatewayFailureKind> {
    if (200..400).contains(&response.status_code) {
        if response.error_category.is_none() {
            return None;
        }
        return Some(match response.error_category.as_deref() {
            Some("api_key_channel_forbidden") => GatewayFailureKind::RequestSchema,
            _ => GatewayFailureKind::UpstreamBadRequest,
        });
    }
    Some(
        classify_status_failure(response.status_code)
            .unwrap_or(GatewayFailureKind::UpstreamBadRequest),
    )
}

fn duration_millis(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

fn non_chat_attempt_entry(
    response: &DebugHttpResponse,
    context: &GatewayRuntimeContext,
    started_at: chrono::DateTime<Utc>,
    started: Instant,
    sticky_hit: Option<bool>,
) -> GatewayProviderAttempt {
    GatewayProviderAttempt {
        provider_id: response.provider_id.clone(),
        provider_name: response.provider_name.clone(),
        upstream_model_id: response.upstream_model_id.clone(),
        upstream_model_name: response.upstream_model_name.clone(),
        status_code: Some(response.status_code),
        success: (200..400).contains(&response.status_code) && response.error_category.is_none(),
        error_category: response.error_category.clone(),
        error_message: extract_attempt_error_summary(response, context),
        attempt_count: response.provider_attempt_count.max(1),
        total_attempt_count: response.attempt_count.max(1),
        started_at: Some(started_at),
        duration_ms: Some(duration_millis(started.elapsed())),
        retry_wait_ms: None,
        sticky_hit,
    }
}

struct SkippedAttemptInfo {
    provider_id: String,
    provider_name: Option<String>,
    upstream_model_id: String,
    error_category: &'static str,
    error_message: String,
    sticky_hit: Option<bool>,
}

#[allow(clippy::too_many_arguments)]
fn push_skipped_attempt(
    attempts: &mut Vec<GatewayProviderAttempt>,
    total_attempt_count: &mut u32,
    info: SkippedAttemptInfo,
    context: &GatewayRuntimeContext,
) {
    *total_attempt_count = total_attempt_count.saturating_add(1);
    attempts.push(GatewayProviderAttempt {
        provider_id: Some(info.provider_id),
        provider_name: info.provider_name,
        upstream_model_id: Some(info.upstream_model_id),
        upstream_model_name: None,
        status_code: None,
        success: false,
        error_category: Some(info.error_category.to_string()),
        error_message: Some(sanitize_attempt_error_text(context, &info.error_message)),
        attempt_count: 1,
        total_attempt_count: *total_attempt_count,
        started_at: Some(Utc::now()),
        duration_ms: Some(0),
        retry_wait_ms: None,
        sticky_hit: info.sticky_hit,
    });
}

async fn forward_non_chat_model_router(
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
    route: &GatewayRoute,
    inbound: &InboundNonChatRequest,
    auth_key: Option<&AuthenticatedApiKey>,
    options: &GatewayRequestOptions,
) -> DebugHttpResponse {
    let requested_model = inbound.requested_model.clone();
    let direct_local_caller =
        gateway_bridge::is_direct_local_caller(options.peer_ip, &request.headers);
    let route_record = match model_router::get_model_route_by_model_id(db, &requested_model) {
        Ok(Some(record)) if record.enabled => record,
        // An exact route that exists but is disabled stays authoritative: the
        // `[1m]` fallback only applies when no exact route exists at all.
        Ok(Some(_)) => return model_router_not_found_response(route, &requested_model),
        Ok(None) => {
            let stripped_model = strip_one_m_context_marker(&requested_model);
            if stripped_model == requested_model.as_str() || stripped_model.trim().is_empty() {
                return model_router_not_found_response(route, &requested_model);
            }
            match model_router::get_model_route_by_model_id(db, stripped_model) {
                Ok(Some(record)) if record.enabled => record,
                Ok(_) => return model_router_not_found_response(route, &requested_model),
                Err(error) => {
                    return plugin_failure_response(route, 502, "model_router_unavailable", &error)
                }
            }
        }
        Err(error) => {
            return plugin_failure_response(route, 502, "model_router_unavailable", &error)
        }
    };
    if !route_record.targets.iter().any(|target| target.enabled) {
        return model_router_not_found_response(route, &requested_model);
    }
    let Some(manager) = context.plugin_manager.as_ref() else {
        return plugin_failure_response(
            route,
            503,
            "plugin_runtime_missing",
            "The plugin runtime is not available in this build session.",
        );
    };
    let policy = match manager.settings() {
        Ok(settings) => model_router::ModelRouterPolicy::from_settings(&settings),
        Err(error) => {
            return plugin_failure_response(route, 500, "plugin_settings_unavailable", &error)
        }
    };
    refresh_health_registry(context);

    let (session_key, session_source) =
        model_router::extract_session_key_with_source(&request.headers, &request.body)
            .map(|(key, source)| (Some(key), Some(source)))
            .unwrap_or((None, None));
    let mut condition_context =
        model_router::route_has_enabled_conditions(&route_record).then(|| {
            model_router::ModelRouteEvalContext::from_http_request(
                None,
                &route.forwarded_path,
                route.query.as_deref(),
                &request.headers,
                &request.body,
            )
        });
    // Single pass over the route's targets: compute the condition-only verdict
    // (for the 403 vs 503 distinction) and the ids allowed by both conditions
    // and the API key. Only allowed targets are rate-limit pre-evaluated.
    let mut any_enabled_matches_conditions = false;
    let mut matched_target_ids: HashSet<String> = HashSet::new();
    for target in &route_record.targets {
        if !target.enabled {
            continue;
        }
        let conditions_match = match condition_context.as_mut() {
            Some(eval_context) => {
                model_router::matches_target_when(target.when.as_ref(), eval_context)
            }
            None => true,
        };
        if !conditions_match {
            continue;
        }
        any_enabled_matches_conditions = true;
        if auth_key.map_or(true, |key| key.allows_channel(&target.provider_id)) {
            matched_target_ids.insert(target.id.clone());
        }
    }
    let rate_limit_enabled = channel_rate_limit::gateway_request_rate_limit_enabled(
        request,
        options.provider_override_id.is_some(),
        options.disable_health_mutation,
    );
    let rate_limit_evaluations: HashMap<String, ChannelRateLimitEvaluation> =
        if rate_limit_enabled {
            route_record
                .targets
                .iter()
                .filter(|target| matched_target_ids.contains(&target.id))
                .filter_map(|target| {
                    channel_rate_limit::evaluate_channel_rate_limit(
                        context,
                        db,
                        &target.provider_id,
                        &[target.target_model.as_str(), requested_model.as_str()],
                    )
                    .map(|evaluation| (target.id.clone(), evaluation))
                })
                .collect()
        } else {
            HashMap::new()
        };
    let targets = manager
        .model_router()
        .select_targets_matching_with_meta_and_rate_limit(
            &route_record,
            &policy,
            session_key.as_deref(),
            |target| matched_target_ids.contains(&target.id),
            |target| !is_model_available(context, &model_router_health_key(route, target)),
            |target| {
                rate_limit_evaluations
                    .get(&target.id)
                    .map(|evaluation| model_router::ModelRouteRateLimitHint {
                        exhausted: evaluation.exhausted,
                        concurrency_busy: evaluation.concurrency_busy,
                        load_ratio: evaluation.max_ratio,
                        concurrency_waiting: evaluation.concurrency_waiting,
                    })
                    .unwrap_or_default()
            },
        );
    if targets.is_empty() {
        if any_enabled_matches_conditions && auth_key.is_some() {
            return plugin_failure_response(
                route,
                403,
                "api_key_channel_forbidden",
                "This API key is not allowed to use any channel of this model route.",
            );
        }
        if route_record.targets.iter().any(|target| target.enabled) {
            return plugin_failure_response(
                route,
                503,
                "model_router_no_matching_targets",
                "No model route channel matched the configured conditions for this request.",
            );
        }
        return model_router_not_found_response(route, &requested_model);
    }
    let mut skipped_by_health: Vec<String> = Vec::new();
    let mut skipped_by_local_folder: Vec<String> = Vec::new();
    let mut skipped_by_rate_limit: Vec<String> = Vec::new();
    let mut best_rate_limit_rejection: Option<RateLimitRejection> = None;
    let mut targets = targets;
    if !options.disable_health_mutation {
        targets.retain(|selected| {
            let available =
                is_model_available(context, &model_router_health_key(route, &selected.target));
            if !available && !skipped_by_health.contains(&selected.target.provider_id) {
                skipped_by_health.push(selected.target.provider_id.clone());
            }
            available
        });
    }
    if rate_limit_enabled {
        targets.retain(|selected| {
            let Some(evaluation) = rate_limit_evaluations.get(&selected.target.id) else {
                return true;
            };
            if !evaluation.exhausted {
                return true;
            }
            if !skipped_by_rate_limit.contains(&selected.target.provider_id) {
                skipped_by_rate_limit.push(selected.target.provider_id.clone());
            }
            if let Some(rejection) = evaluation.rejection.as_ref() {
                channel_rate_limit::update_best_rejection(
                    &mut best_rate_limit_rejection,
                    rejection,
                );
            }
            false
        });
    }

    let mut provider_attempts: Vec<GatewayProviderAttempt> = Vec::new();
    let mut total_attempt_count = 0_u32;
    let mut last_failure_response: Option<DebugHttpResponse> = None;
    let mut unsupported_endpoint: Option<(String, Vec<String>)> = None;
    let mut local_bad_request: Option<DebugHttpResponse> = None;
    let mut health_changed = false;

    for selected in targets {
        let target = selected.target;
        let sticky_hit = selected.sticky_hit.then_some(true);
        let plugin_spec = target.plugin_spec.trim();
        let is_custom = custom_channels::is_custom_provider(
            &target.provider_id,
            (!plugin_spec.is_empty()).then_some(plugin_spec),
        );
        let endpoint: NonChatEndpoint = if is_custom {
            match custom_channels::resolve_custom_channel_endpoint_for_request(
                db,
                &target.provider_id,
                &target.target_model,
                inbound.request_type,
                Some(inbound.inbound_format),
            ) {
                Ok(endpoint) => {
                    if !model_router::custom_models_contain_target(
                        &endpoint.models,
                        &target.target_model,
                    ) {
                        continue;
                    }
                    NonChatEndpoint::Custom(endpoint)
                }
                Err(CustomChannelEndpointResolveError::NotCapable {
                    available_protocols,
                    ..
                }) => {
                    let message = format!(
                        "Channel '{}' has no endpoint capable of {} requests (available protocols: {}).",
                        target.provider_id,
                        inbound.request_type.as_str(),
                        if available_protocols.is_empty() {
                            "none".to_string()
                        } else {
                            available_protocols.join(", ")
                        }
                    );
                    log::warn!("Model route target '{}': {}", target.id, message);
                    push_skipped_attempt(
                        &mut provider_attempts,
                        &mut total_attempt_count,
                        SkippedAttemptInfo {
                            provider_id: target.provider_id.clone(),
                            provider_name: None,
                            upstream_model_id: target.target_model.clone(),
                            error_category: "unsupported_endpoint",
                            error_message: message,
                            sticky_hit,
                        },
                        context,
                    );
                    unsupported_endpoint
                        .get_or_insert((target.provider_id.clone(), available_protocols));
                    continue;
                }
                Err(error) => {
                    if !options.disable_health_mutation {
                        manager.model_router().record_failure(&target.id);
                    }
                    let message = error.to_string();
                    log::warn!(
                        "Model route target '{}' (channel '{}', model '{}') failed to resolve its channel: {}",
                        target.id,
                        target.provider_id,
                        target.target_model,
                        sanitize_attempt_error_text(context, &message),
                    );
                    push_skipped_attempt(
                        &mut provider_attempts,
                        &mut total_attempt_count,
                        SkippedAttemptInfo {
                            provider_id: target.provider_id.clone(),
                            provider_name: None,
                            upstream_model_id: target.target_model.clone(),
                            error_category: "channel_resolve_failed",
                            error_message: message,
                            sticky_hit,
                        },
                        context,
                    );
                    continue;
                }
            }
        } else {
            let rows = match gateway_bridge::list_plugin_provider_rows(manager, false).await {
                Ok(rows) => rows,
                Err(message) => {
                    if !options.disable_health_mutation {
                        manager.model_router().record_failure(&target.id);
                    }
                    log::warn!(
                        "Model route target '{}' (channel '{}', model '{}') failed to resolve its channel: {}",
                        target.id,
                        target.provider_id,
                        target.target_model,
                        sanitize_attempt_error_text(context, &message),
                    );
                    push_skipped_attempt(
                        &mut provider_attempts,
                        &mut total_attempt_count,
                        SkippedAttemptInfo {
                            provider_id: target.provider_id.clone(),
                            provider_name: None,
                            upstream_model_id: target.target_model.clone(),
                            error_category: "channel_resolve_failed",
                            error_message: message,
                            sticky_hit,
                        },
                        context,
                    );
                    continue;
                }
            };
            let row = match gateway_bridge::find_plugin_provider_row(
                &rows,
                (!plugin_spec.is_empty()).then_some(plugin_spec),
                &target.provider_id,
            ) {
                Ok(row) => row,
                Err(message) => {
                    if !options.disable_health_mutation {
                        manager.model_router().record_failure(&target.id);
                    }
                    log::warn!(
                        "Model route target '{}' (channel '{}', model '{}') failed to resolve its channel: {}",
                        target.id,
                        target.provider_id,
                        target.target_model,
                        sanitize_attempt_error_text(context, &message),
                    );
                    push_skipped_attempt(
                        &mut provider_attempts,
                        &mut total_attempt_count,
                        SkippedAttemptInfo {
                            provider_id: target.provider_id.clone(),
                            provider_name: None,
                            upstream_model_id: target.target_model.clone(),
                            error_category: "channel_resolve_failed",
                            error_message: message,
                            sticky_hit,
                        },
                        context,
                    );
                    continue;
                }
            };
            let plugin_target = match gateway_bridge::resolve_plugin_non_chat_target(
                row,
                &target.target_model,
                inbound.request_type,
                inbound.inbound_format,
            ) {
                Ok(plugin_target) => plugin_target,
                Err(PluginNonChatResolveError::NotCapable {
                    available_capabilities,
                }) => {
                    let message = format!(
                        "Channel '{}' has no endpoint capable of {} requests for model '{}' (available capabilities: {}).",
                        target.provider_id,
                        inbound.request_type.as_str(),
                        target.target_model,
                        if available_capabilities.is_empty() {
                            "none".to_string()
                        } else {
                            available_capabilities.join(", ")
                        }
                    );
                    log::warn!("Model route target '{}': {}", target.id, message);
                    push_skipped_attempt(
                        &mut provider_attempts,
                        &mut total_attempt_count,
                        SkippedAttemptInfo {
                            provider_id: target.provider_id.clone(),
                            provider_name: None,
                            upstream_model_id: target.target_model.clone(),
                            error_category: "unsupported_endpoint",
                            error_message: message,
                            sticky_hit,
                        },
                        context,
                    );
                    unsupported_endpoint
                        .get_or_insert((target.provider_id.clone(), available_capabilities));
                    continue;
                }
                Err(PluginNonChatResolveError::DecideUnsaid(message)) => {
                    log::warn!("Model route target '{}': {}", target.id, message);
                    push_skipped_attempt(
                        &mut provider_attempts,
                        &mut total_attempt_count,
                        SkippedAttemptInfo {
                            provider_id: target.provider_id.clone(),
                            provider_name: (!row.name.trim().is_empty()).then(|| row.name.clone()),
                            upstream_model_id: target.target_model.clone(),
                            error_category: "invalid_request",
                            error_message: message.clone(),
                            sticky_hit,
                        },
                        context,
                    );
                    let mut response =
                        plugin_failure_response(route, 400, "invalid_request", &message);
                    response.provider_id = Some(target.provider_id.clone());
                    response.provider_name = (!row.name.trim().is_empty())
                        .then(|| row.name.clone());
                    response.requested_model = Some(requested_model.clone());
                    response.upstream_model_id = Some(target.target_model.clone());
                    response.attempt_count = total_attempt_count;
                    response.provider_attempt_count = 1;
                    response.provider_attempts = provider_attempts.clone();
                    local_bad_request = Some(response);
                    continue;
                }
            };
            let lookup_model = plugin_target.upstream_model_id.clone();
            match build_plugin_non_chat_endpoint(
                manager,
                plugin_target,
                &lookup_model,
                None,
                session_key.as_deref(),
            )
            .await
            {
                Ok(endpoint) => NonChatEndpoint::Plugin(endpoint),
                Err(message) => {
                    if !options.disable_health_mutation {
                        manager.model_router().record_failure(&target.id);
                    }
                    log::warn!(
                        "Model route target '{}' (channel '{}', model '{}') failed to resolve its channel: {}",
                        target.id,
                        target.provider_id,
                        target.target_model,
                        sanitize_attempt_error_text(context, &message),
                    );
                    push_skipped_attempt(
                        &mut provider_attempts,
                        &mut total_attempt_count,
                        SkippedAttemptInfo {
                            provider_id: target.provider_id.clone(),
                            provider_name: None,
                            upstream_model_id: target.target_model.clone(),
                            error_category: "channel_resolve_failed",
                            error_message: message,
                            sticky_hit,
                        },
                        context,
                    );
                    continue;
                }
            }
        };
        if let NonChatEndpoint::Plugin(plugin_endpoint) = &endpoint {
            if !direct_local_caller
                && gateway_bridge::is_local_folder_provider_cached(
                    manager,
                    &plugin_endpoint.target.provider_id,
                    Some(&plugin_endpoint.target.plugin_spec),
                )
            {
                if !skipped_by_local_folder.contains(&target.provider_id) {
                    skipped_by_local_folder.push(target.provider_id.clone());
                }
                continue;
            }
        }

        let upstream_model_id = endpoint.upstream_model_id(&target.target_model);
        let prepared = match prepare_non_chat_upstream(
            inbound,
            &request.body,
            endpoint.format(),
            &upstream_model_id,
            endpoint.supports_systemone_images(),
        ) {
            Ok(prepared) => prepared,
            Err(message) => {
                total_attempt_count = total_attempt_count.saturating_add(1);
                let identity = endpoint.identity();
                let mut response =
                    plugin_failure_response(route, 400, "invalid_request", &message);
                response.provider_id = Some(identity.provider_id.clone());
                response.provider_name = Some(identity.provider_name.clone());
                response.requested_model = Some(requested_model.clone());
                response.upstream_model_id = Some(upstream_model_id.clone());
                response.attempt_count = total_attempt_count;
                response.provider_attempt_count = 1;
                response.provider_attempts = provider_attempts.clone();
                local_bad_request = Some(response);
                continue;
            }
        };
        let identity = endpoint.identity();
        let rate_limit_models = channel_rate_limit::rate_limit_candidate_models(&[
            upstream_model_id.as_str(),
            inbound.requested_model.as_str(),
            target.target_model.as_str(),
        ]);

        let attempt_count_before = total_attempt_count;
        total_attempt_count = total_attempt_count.saturating_add(1);
        let attempt_number = total_attempt_count;
        let health_key = model_router_health_key(route, &target);
        manager.model_router().record_attempt(&target.id);
        let started_at = Utc::now();
        let started = Instant::now();
        match execute_non_chat_endpoint(
            context,
            Some(manager),
            request,
            db,
            route,
            &endpoint,
            inbound,
            &prepared,
            &upstream_model_id,
            &rate_limit_models,
            rate_limit_enabled,
        )
        .await
        {
            Ok(mut response) => {
                response.requested_model = Some(requested_model.clone());
                response.upstream_model_id = Some(upstream_model_id.clone());
                response.attempt_count = attempt_number;
                response.provider_attempt_count = 1;
                if let Some(rejection) = response.rate_limit_rejection.clone() {
                    response.error_category = Some(rejection.error_code().to_string());
                    // A local admission rejection is not an upstream attempt:
                    // roll the attempt counter back like the chat model router.
                    manager.model_router().rollback_last_attempt(&target.id);
                    total_attempt_count = attempt_count_before;
                    channel_rate_limit::update_best_rejection(
                        &mut best_rate_limit_rejection,
                        &rejection,
                    );
                    response.failover = !provider_attempts.is_empty();
                    let entry = non_chat_attempt_entry(
                        &response,
                        context,
                        started_at,
                        started,
                        sticky_hit,
                    );
                    log::warn!(
                        "Model route '{}' target '{}' (channel '{}' / '{}', model '{}') locally rate limited ({}): {}",
                        route_record.model_id,
                        target.id,
                        identity.provider_id,
                        identity.provider_name,
                        upstream_model_id,
                        rejection.error_code(),
                        rejection.message,
                    );
                    provider_attempts.push(entry);
                    last_failure_response = Some(response);
                    continue;
                }
                if let Some(failure_kind) = non_chat_response_failure_kind(&response) {
                    if !options.disable_health_mutation {
                        manager.model_router().record_failure(&target.id);
                        health_changed |= record_health_failure(context, &health_key, failure_kind);
                    }
                    response.failover = !provider_attempts.is_empty();
                    let entry =
                        non_chat_attempt_entry(&response, context, started_at, started, sticky_hit);
                    log::warn!(
                        "Model route '{}' target '{}' (channel '{}' / '{}', model '{}') failed ({}): {}",
                        route_record.model_id,
                        target.id,
                        identity.provider_id,
                        identity.provider_name,
                        upstream_model_id,
                        entry.error_category.as_deref().unwrap_or("unknown"),
                        entry
                            .error_message
                            .as_deref()
                            .unwrap_or("no upstream error message"),
                    );
                    provider_attempts.push(entry);
                    last_failure_response = Some(response);
                    continue;
                }
                if !options.disable_health_mutation {
                    manager.model_router().record_success_with_meta(
                        session_key.as_deref(),
                        &route_record.model_id,
                        &target.id,
                        policy.sticky_ttl(),
                        model_router::StickyRecordMeta {
                            provider_id: &target.provider_id,
                            target_model: &target.target_model,
                            account_key: response.plugin_account.as_deref(),
                            session_source: session_source.unwrap_or_default(),
                            api_key_id: auth_key.map(|key| key.id.as_str()),
                            api_key_name: auth_key.map(|key| key.name.as_str()),
                            sticky_hit: sticky_hit.unwrap_or(false),
                        },
                    );
                    health_changed |= record_health_success(context, &health_key);
                }
                response.failover = !provider_attempts.is_empty();
                if inbound.request_type == GatewayRequestType::Video {
                    record_video_task_from_response(
                        db,
                        &identity.provider_id,
                        endpoint.format(),
                        inbound,
                        &upstream_model_id,
                        auth_key.map(|key| key.id.as_str()),
                        &response,
                    );
                }
                provider_attempts.push(non_chat_attempt_entry(
                    &response,
                    context,
                    started_at,
                    started,
                    sticky_hit,
                ));
                response.provider_attempts = provider_attempts;
                save_health_registry_if_needed(context, health_changed);
                return response;
            }
            Err(error) => {
                let failure_kind = error.kind;
                if !options.disable_health_mutation {
                    manager.model_router().record_failure(&target.id);
                    health_changed |= record_health_failure(context, &health_key, failure_kind);
                }
                let category = model_health::classify_failure(failure_kind).category;
                let message = sanitize_attempt_error_text(context, &error.message);
                let mut response = transport_failure_response(
                    route,
                    &identity,
                    &requested_model,
                    &upstream_model_id,
                    &message,
                    category,
                    endpoint.plugin_account_hint(),
                );
                response.attempt_count = attempt_number;
                response.provider_attempt_count = 1;
                response.failover = !provider_attempts.is_empty();
                log::warn!(
                    "Model route '{}' target '{}' (channel '{}' / '{}', model '{}') failed before a response was available ({}): {}",
                    route_record.model_id,
                    target.id,
                    identity.provider_id,
                    identity.provider_name,
                    upstream_model_id,
                    category,
                    message,
                );
                provider_attempts.push(non_chat_attempt_entry(
                    &response,
                    context,
                    started_at,
                    started,
                    sticky_hit,
                ));
                last_failure_response = Some(response);
                continue;
            }
        }
    }

    save_health_registry_if_needed(context, health_changed);
    if last_failure_response.is_none()
        && unsupported_endpoint.is_none()
        && local_bad_request.is_none()
        && provider_attempts.is_empty()
        && !skipped_by_local_folder.is_empty()
    {
        let mut response = plugin_failure_response(
            route,
            403,
            "local_folder_only",
            "This model route only offers local-folder channels, which only allow direct local requests.",
        );
        response.requested_model = Some(requested_model);
        response.attempt_count = total_attempt_count;
        response.provider_attempt_count = 1;
        response.failover = false;
        response.provider_attempts = provider_attempts;
        return response;
    }
    if last_failure_response.is_none()
        && unsupported_endpoint.is_none()
        && local_bad_request.is_none()
        && provider_attempts.is_empty()
        && !skipped_by_rate_limit.is_empty()
    {
        if let Some(rejection) = best_rate_limit_rejection.as_ref() {
            let mut response =
                channel_rate_limit::local_rate_limit_response(route, rejection, None, None);
            response.requested_model = Some(requested_model);
            response.attempt_count = total_attempt_count;
            response.provider_attempt_count = 1;
            response.failover = false;
            response.provider_attempts = provider_attempts;
            return response;
        }
    }
    if last_failure_response.is_none()
        && unsupported_endpoint.is_none()
        && local_bad_request.is_none()
        && provider_attempts.is_empty()
        && !skipped_by_health.is_empty()
    {
        let mut response = json_response(
            503,
            "Service Unavailable",
            json!({
                "error": "model_temporarily_unavailable",
                "message": "All model route channels for this model are cooling down; no upstream request was attempted.",
                "skipped_providers": skipped_by_health,
            }),
            &route.route_name,
            None,
            "all model route channels for this model are cooling down",
        );
        response.cli_key = Some(route.cli_key);
        response.requested_model = Some(requested_model);
        response.error_category = Some("cooling_down".to_string());
        return response;
    }
    if let Some(mut response) = last_failure_response {
        if response.rate_limit_rejection.is_some() {
            if let Some(rejection) = best_rate_limit_rejection.as_ref() {
                channel_rate_limit::apply_local_rate_limit_rejection(&mut response, rejection);
            }
        }
        response.requested_model = Some(requested_model);
        response.attempt_count = total_attempt_count;
        if response.provider_attempt_count == 0 {
            response.provider_attempt_count = 1;
        }
        response.failover = provider_attempts.len() > 1;
        response.provider_attempts = provider_attempts;
        return response;
    }
    if let Some(mut response) = local_bad_request {
        response.failover = provider_attempts.len() > 1;
        response.provider_attempts = provider_attempts;
        return response;
    }
    let mut response = if let Some((provider_id, available_capabilities)) = unsupported_endpoint {
        plugin_failure_response(
            route,
            501,
            "unsupported_endpoint",
            &format!(
                "No model route target for '{}' exposes an endpoint capable of {} requests (target '{}', available capabilities: {}).",
                requested_model,
                inbound.request_type.as_str(),
                provider_id,
                if available_capabilities.is_empty() {
                    "none".to_string()
                } else {
                    available_capabilities.join(", ")
                }
            ),
        )
    } else {
        plugin_failure_response(
            route,
            502,
            "model_router_targets_unavailable",
            "No model route channel could be resolved for this request",
        )
    };
    response.requested_model = Some(requested_model);
    response.attempt_count = total_attempt_count;
    response.provider_attempt_count = 1;
    response.failover = provider_attempts.len() > 1;
    response.provider_attempts = provider_attempts;
    response
}

// ---- Magpie root non-chat surface ------------------------------------------

fn replace_request_body(request: &DebugHttpRequest, body: Vec<u8>) -> DebugHttpRequest {
    let mut headers = request.headers.clone();
    for (name, value) in headers.iter_mut() {
        if name.eq_ignore_ascii_case("content-length") {
            *value = body.len().to_string();
        }
    }
    DebugHttpRequest {
        id: request.id,
        method: request.method.clone(),
        path: request.path.clone(),
        headers,
        body,
    }
}

fn magpie_invalid_model_response(message: &str) -> DebugHttpResponse {
    let mut response = magpie_error_response(
        400,
        "invalid_model",
        message,
        Some(GatewayCliKey::OpenCode),
    );
    response.error_category = Some("invalid_model".to_string());
    response
}

fn magpie_non_chat_route(
    magpie_route: &MagpieCompatRoute,
    provider_id: Option<&str>,
) -> GatewayRoute {
    GatewayRoute {
        cli_key: GatewayCliKey::OpenCode,
        route_name: MAGPIE_ROUTE_NAME,
        forwarded_path: magpie_route.forwarded_path.clone(),
        query: magpie_route.query.clone(),
        agent_id: None,
        source_protocol_override: None,
        plugin_provider_id: provider_id.map(str::to_string),
        preserve_explicit_reasoning_effort: false,
    }
}

/// Answer a Magpie root `GET/DELETE /v1/videos/{id}` request.
///
/// The task record names the owning channel and endpoint format, so the root
/// surface can forward the query/delete to that channel and convert the
/// response to OpenAI Video shape. Authentication and task ownership reuse the
/// same rules as the `/plugin/*` surface: another key's task is a `404`, and a
/// key that lost access to the owning channel is a `403`.
async fn route_magpie_video_task_request(
    request: &DebugHttpRequest,
    context: &GatewayRuntimeContext,
    magpie_route: &MagpieCompatRoute,
    inbound_format: ChannelEndpointFormat,
    task_id: &str,
    options: &GatewayRequestOptions,
) -> DebugHttpResponse {
    if !matches!(request.method.as_str(), "GET" | "DELETE") {
        let mut response = magpie_method_not_allowed("GET and DELETE");
        response.cli_key = Some(GatewayCliKey::OpenCode);
        return response;
    }
    let auth_key = match authorize_magpie_compat_request(context, request, options) {
        Ok(key) => key,
        Err(response) => return response,
    };
    let Some(db) = context.db.as_ref() else {
        let route = magpie_non_chat_route(magpie_route, None);
        return plugin_failure_response(
            &route,
            503,
            "gateway_provider_state_missing",
            "Proxy gateway was started without database access",
        );
    };
    let task = {
        let route = magpie_non_chat_route(magpie_route, None);
        match video_tasks::get_video_task(db, task_id) {
            Ok(Some(task)) => task,
            Ok(None) => return video_task_not_found_response(&route),
            Err(error) => {
                return plugin_failure_response(&route, 502, "video_task_store_unavailable", &error)
            }
        }
    };
    let plugin_route = PluginRoute {
        provider_id: task.channel_id.clone(),
        forwarded_path: magpie_route.forwarded_path.clone(),
        query: magpie_route.query.clone(),
        kind: PluginRouteKind::NonChat {
            request_type: GatewayRequestType::Video,
            inbound_format,
        },
        account_key: None,
        allow_gateway_host_token: true,
        video_task_id: Some(task.task_id.clone()),
    };
    let route = magpie_non_chat_route(magpie_route, Some(&task.channel_id));
    let mut response = route_video_task_request(
        request,
        db,
        context,
        &route,
        &plugin_route,
        inbound_format,
        task_id,
        auth_key.as_ref(),
        options,
    )
    .await;
    // Attribute the request to the key that authenticated it, matching the
    // `/plugin/*` path: a 403 channel rejection is not usage, and an exempt
    // request (GET task polling) keeps only the name/outcome attribution so it
    // never enters the per-key request-log quota baseline.
    if let Some(key) = auth_key.as_ref() {
        if !matches!(
            response.error_category.as_deref(),
            Some("api_key_channel_forbidden" | "api_key_model_forbidden")
        ) && channel_rate_limit::gateway_request_rate_limit_enabled(
            request,
            options.provider_override_id.is_some(),
            options.disable_health_mutation,
        ) {
            response.api_key_id = Some(key.id.clone());
        }
        apply_plugin_api_key_auth(&mut response, Some(key), Some("api_key"));
    } else if super::upstream::is_trusted_gateway_host_request(request, options) {
        apply_plugin_api_key_auth(&mut response, None, Some("host_token"));
    }
    // Only successful responses carry the Magpie route headers: a `404`/`403`
    // for another key's task must not reveal the task's channel or model.
    if (200..300).contains(&response.status_code) {
        let composite_model = format!("{}/{}", task.channel_id, task.requested_model);
        attach_magpie_route_headers(&mut response, &task.channel_id, &composite_model);
        if let Some(session) = magpie_session_header(request) {
            context.record_magpie_session_route(
                &session,
                super::MagpieSessionRoute {
                    provider: task.channel_id,
                    model: composite_model,
                    account: response.plugin_account.clone(),
                },
            );
        }
    }
    response
}

pub(super) async fn route_magpie_non_chat_request(
    request: &DebugHttpRequest,
    context: &GatewayRuntimeContext,
    magpie_route: &MagpieCompatRoute,
    request_type: GatewayRequestType,
    inbound_format: ChannelEndpointFormat,
    options: &GatewayRequestOptions,
) -> DebugHttpResponse {
    if let Some(task_id) = magpie_route.video_task_id.as_deref() {
        return route_magpie_video_task_request(
            request,
            context,
            magpie_route,
            inbound_format,
            task_id,
            options,
        )
        .await;
    }
    if request.method != "POST" {
        let mut response = magpie_method_not_allowed("POST");
        response.cli_key = Some(GatewayCliKey::OpenCode);
        return response;
    }
    let content_type = header_value(&request.headers, "content-type").map(str::to_string);
    let is_multipart = content_type
        .as_deref()
        .is_some_and(is_multipart_form_data);
    let (provider_id, model_id, rewritten_body) = if is_multipart {
        let content_type = content_type.as_deref().unwrap_or_default();
        let parts = match parse_multipart_parts(content_type, &request.body) {
            Ok(parts) => parts,
            Err(message) => {
                let mut response = magpie_error_response(
                    400,
                    "invalid_request",
                    &message,
                    Some(GatewayCliKey::OpenCode),
                );
                response.error_category = Some("invalid_request".to_string());
                return response;
            }
        };
        let composite_model =
            multipart_field_from_parts(&parts, &request.body, "model").unwrap_or_default();
        let Some((provider_id, model_id)) = split_magpie_composite_model(&composite_model) else {
            return magpie_invalid_model_response(
                "The multipart 'model' field must name a model as '<provider>/<model>'.",
            );
        };
        let Some(rewritten_body) =
            rewrite_multipart_text_field(content_type, &request.body, "model", &model_id)
        else {
            return magpie_invalid_model_response(
                "The multipart request must include a text 'model' field.",
            );
        };
        (provider_id, model_id, rewritten_body)
    } else {
        let Some((provider_id, model_id)) = split_magpie_model(&request.body) else {
            return magpie_invalid_model_response(
                "The request body must name a model as '<provider>/<model>'.",
            );
        };
        let Some(rewritten_body) = rewrite_magpie_model(&request.body, &model_id) else {
            return magpie_error_response(
                400,
                "invalid_model",
                "The request body must be a JSON object naming a model.",
                Some(GatewayCliKey::OpenCode),
            );
        };
        (provider_id, model_id, rewritten_body)
    };
    let pinned_account =
        match resolve_magpie_account(context, request, &provider_id, GatewayCliKey::OpenCode) {
            Ok(account) => account,
            Err(response) => return response,
        };
    let rewritten_request = replace_request_body(request, rewritten_body);
    let plugin_route = PluginRoute {
        provider_id: provider_id.clone(),
        forwarded_path: magpie_route.forwarded_path.clone(),
        query: magpie_route.query.clone(),
        kind: PluginRouteKind::NonChat {
            request_type,
            inbound_format,
        },
        account_key: pinned_account,
        allow_gateway_host_token: true,
        video_task_id: None,
    };
    let mut response =
        route_plugin_request(&rewritten_request, context, &plugin_route, options).await;
    response.route_name = MAGPIE_ROUTE_NAME.to_string();
    let composite_model = format!("{provider_id}/{model_id}");
    attach_magpie_route_headers(&mut response, &provider_id, &composite_model);
    if let Some(session) = magpie_session_header(request) {
        context.record_magpie_session_route(
            &session,
            super::MagpieSessionRoute {
                provider: provider_id,
                model: composite_model,
                account: response.plugin_account.clone(),
            },
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::super::upstream::{route_request_with_options, GatewayRequestOptions};
    use super::*;
    use crate::coding::proxy_gateway::types::ProxyGatewaySettings;
    use crate::plugins::custom_channels::{CustomChannelCreateInput, CustomChannelModel};
    use crate::plugins::gateway_bridge::{PluginModelInfo, PluginProviderRow};
    use crate::plugins::model_router::{
        upsert_model_route, ModelRouteTargetInput, PluginModelRouteUpsertInput,
    };
    use crate::plugins::types::InstalledPluginRecord;

    fn setup(
        rows: Vec<PluginProviderRow>,
    ) -> (tempfile::TempDir, SqliteDbState, GatewayRuntimeContext) {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        db.with_conn(|conn| {
            crate::db::helpers::db_put(
                conn,
                crate::db::schema::DbTable::Settings,
                "app",
                &json!({"proxy_mode": "direct"}),
            )
        })
        .unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        manager.gateway().seed_provider_rows_for_test(rows);
        let settings = ProxyGatewaySettings {
            request_log_enabled: false,
            metrics_enabled: false,
            ..ProxyGatewaySettings::default()
        };
        let paths = crate::coding::proxy_gateway::paths::ProxyGatewayPaths::new(dir.path());
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths))
            .with_plugin_manager(manager);
        (dir, db, context)
    }

    fn local_folder_embedding_row(id: &str, spec: &str) -> PluginProviderRow {
        PluginProviderRow {
            id: id.to_string(),
            spec: spec.to_string(),
            name: format!("Channel {id}"),
            api: format!("https://{id}.example/v1"),
            npm: "@ai-sdk/openai-compatible".to_string(),
            models: vec![PluginModelInfo {
                id: "embed-1".to_string(),
                name: "Embed 1".to_string(),
                npm: "@ai-sdk/openai-compatible".to_string(),
                serves: "embedding".to_string(),
                ..PluginModelInfo::default()
            }],
            ..PluginProviderRow::default()
        }
    }

    fn insert_local_folder_plugin(db: &SqliteDbState, spec: &str, provider_id: &str) {
        crate::plugins::store::upsert_installed_plugin(
            db,
            &InstalledPluginRecord {
                id: spec.to_string(),
                spec: spec.to_string(),
                package_name: spec.to_string(),
                display_name: spec.to_string(),
                version: "1.0.0".to_string(),
                kind: crate::plugins::types::PluginKind::Provider,
                enabled: true,
                source_type: "local".to_string(),
                has_provider_entry: true,
                providers: vec![provider_id.to_string()],
                local_folder_providers: vec![provider_id.to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    fn remote_request(path: &str, body: &Value) -> DebugHttpRequest {
        let body = serde_json::to_vec(body).unwrap();
        DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: path.to_string(),
            headers: vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("Content-Length".to_string(), body.len().to_string()),
                ("X-Forwarded-For".to_string(), "203.0.113.9".to_string()),
            ],
            body,
        }
    }

    fn spawn_embedding_upstream() -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut raw = Vec::new();
            let mut buffer = [0u8; 4096];
            let mut expected_total: Option<usize> = None;
            loop {
                let Ok(read) = stream.read(&mut buffer) else {
                    break;
                };
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..read]);
                if expected_total.is_none() {
                    if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                (name.trim() == "content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected_total = Some(end + 4 + length);
                    }
                }
                if expected_total.is_some_and(|total| raw.len() >= total) {
                    break;
                }
            }
            let body = r#"{"object":"list","data":[{"object":"embedding","embedding":[0.5],"index":0}],"model":"vendor-embed","usage":{"prompt_tokens":1,"total_tokens":1}}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.flush();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn local_folder_plugin_rejects_forwarded_remote_embeddings_request() {
        let (_dir, db, context) = setup(vec![local_folder_embedding_row(
            "local-cli",
            "local-folder-plugin",
        )]);
        insert_local_folder_plugin(&db, "local-folder-plugin", "local-cli");

        let response = route_request_with_options(
            &remote_request(
                "/plugin/local-cli/v1/embeddings",
                &json!({"model": "embed-1", "input": "hello"}),
            ),
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(
            response.status_code,
            403,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(
            response.error_category.as_deref(),
            Some("local_folder_only")
        );
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"], "local_folder_only");
    }

    #[tokio::test]
    async fn non_chat_model_router_skips_local_folder_target_and_surfaces_custom_channel() {
        let upstream_base_url = spawn_embedding_upstream();
        let (_dir, db, context) = setup(vec![local_folder_embedding_row(
            "local-cli",
            "local-folder-plugin",
        )]);
        insert_local_folder_plugin(&db, "local-folder-plugin", "local-cli");
        let custom_channel_id = custom_channels::create_custom_channel(
            &db,
            CustomChannelCreateInput {
                name: "Embeddings".to_string(),
                protocol: "openai-embeddings".to_string(),
                base_url: upstream_base_url.clone(),
                api_key: "sk-embed".to_string(),
                key_strategy: None,
                header_overrides: None,
                body_overrides: None,
                transform_options: None,
                endpoints: None,
                model_protocols: None,
                tags: None,
                models: vec![CustomChannelModel {
                    id: "vendor-embed".to_string(),
                    name: String::new(),
                    api_id: "vendor-embed".to_string(),
                }],
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                usage_query: None,
                enabled: Some(true),
                remark: None,
                proxy: None,
                rate_limit: None,
            },
        )
        .unwrap()
        .id;
        upsert_model_route(
            &db,
            PluginModelRouteUpsertInput {
                model_id: "mixed-embed-route".to_string(),
                model_type: Some("embedding".to_string()),
                load_balancer_strategy: Some("failover".to_string()),
                targets: Some(vec![
                    ModelRouteTargetInput {
                        id: Some("target-local".to_string()),
                        plugin_spec: Some("local-folder-plugin".to_string()),
                        provider_id: "local-cli".to_string(),
                        target_model: "embed-1".to_string(),
                        priority: Some(0),
                        weight: Some(100),
                        ..ModelRouteTargetInput::default()
                    },
                    ModelRouteTargetInput {
                        id: Some("target-custom".to_string()),
                        provider_id: custom_channel_id.clone(),
                        target_model: "vendor-embed".to_string(),
                        priority: Some(1),
                        weight: Some(100),
                        ..ModelRouteTargetInput::default()
                    },
                ]),
                ..PluginModelRouteUpsertInput::default()
            },
        )
        .unwrap();

        let response = route_request_with_options(
            &remote_request(
                "/plugin/model-router/v1/embeddings",
                &json!({"model": "mixed-embed-route", "input": "hello"}),
            ),
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(
            response.status_code,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(response.provider_id.as_deref(), Some(custom_channel_id.as_str()));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["data"][0]["embedding"], json!([0.5]));
        let registry = context
            .health_registry
            .as_ref()
            .expect("paths install the health registry");
        let items = registry.lock().unwrap().health_items();
        assert!(
            !items.iter().any(|item| item.provider_id == "local-cli"),
            "the skipped local-folder target must not be scored: {items:?}"
        );
    }

    #[tokio::test]
    async fn non_chat_model_router_all_local_folder_answers_403_local_folder_only() {
        let (_dir, db, context) = setup(vec![local_folder_embedding_row(
            "local-cli",
            "local-folder-plugin",
        )]);
        insert_local_folder_plugin(&db, "local-folder-plugin", "local-cli");
        upsert_model_route(
            &db,
            PluginModelRouteUpsertInput {
                model_id: "local-embed-route".to_string(),
                model_type: Some("embedding".to_string()),
                load_balancer_strategy: Some("failover".to_string()),
                targets: Some(vec![ModelRouteTargetInput {
                    id: Some("target-local".to_string()),
                    plugin_spec: Some("local-folder-plugin".to_string()),
                    provider_id: "local-cli".to_string(),
                    target_model: "embed-1".to_string(),
                    priority: Some(0),
                    weight: Some(100),
                    ..ModelRouteTargetInput::default()
                }]),
                ..PluginModelRouteUpsertInput::default()
            },
        )
        .unwrap();

        let response = route_request_with_options(
            &remote_request(
                "/plugin/model-router/v1/embeddings",
                &json!({"model": "local-embed-route", "input": "hello"}),
            ),
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(
            response.status_code,
            403,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(
            response.error_category.as_deref(),
            Some("local_folder_only")
        );
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"], "local_folder_only");
        let registry = context
            .health_registry
            .as_ref()
            .expect("paths install the health registry");
        let items = registry.lock().unwrap().health_items();
        assert!(
            !items.iter().any(|item| item.provider_id == "local-cli"),
            "a skipped local-folder target must not be scored: {items:?}"
        );
    }
}
