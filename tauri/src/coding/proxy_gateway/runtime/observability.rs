use super::compat::codex_aux_task::classify_codex_aux_task;
use super::http_io::{header_value, normalized_media_type, DebugHttpRequest, DebugHttpResponse};
use super::routes::split_request_target;
use super::upstream::request_skips_privacy;
use super::GatewayRuntimeContext;
use crate::coding::proxy_gateway::paths::ProxyGatewayPaths;
use crate::coding::proxy_gateway::request_log;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{
    normalize_service_tier, service_tier_cost_multiplier, GatewayAuxiliaryMetadata, GatewayCliKey,
    GatewayRequestLogDetail, GatewayRequestLogSummary, GatewayRequestTransport,
    GatewayStreamOutcome, GatewayUsageRecordedEvent, GatewayUsageTool, ProxyGatewaySettings,
};
use crate::coding::proxy_gateway::usage_parser::{
    stable_usage_request_id_for_app_type, TokenUsage,
};
use crate::coding::proxy_gateway::usage_stats::{self, RecordRequestSummaryOutcome};
use crate::host::Emitter;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static TRACE_RUN_ID: OnceLock<String> = OnceLock::new();

/// Arrival times in the trailing minute. This is independent of persisted usage,
/// which records completion time and can also contain imported session records.
#[derive(Default)]
pub(super) struct RequestRateWindow {
    arrivals: VecDeque<(Instant, GatewayCliKey)>,
}

impl RequestRateWindow {
    pub(super) fn record(&mut self, now: Instant, cli_key: GatewayCliKey) {
        self.expire(now);
        self.arrivals.push_back((now, cli_key));
    }

    pub(super) fn counts_by_cli(&mut self, now: Instant) -> HashMap<GatewayCliKey, u64> {
        self.expire(now);
        let mut counts = HashMap::new();
        for (_, cli_key) in &self.arrivals {
            *counts.entry(*cli_key).or_default() += 1;
        }
        counts
    }

    #[cfg(test)]
    fn count(&mut self, now: Instant) -> u64 {
        self.counts_by_cli(now).values().sum()
    }

    fn expire(&mut self, now: Instant) {
        while self
            .arrivals
            .front()
            .is_some_and(|(arrival, _)| now.duration_since(*arrival) >= Duration::from_secs(60))
        {
            self.arrivals.pop_front();
        }
    }
}

fn final_upstream_reasoning_effort(response: &DebugHttpResponse) -> Option<String> {
    // A local schema failure can retain the original client body without sending it.
    if response.error_category.as_deref() == Some("request_schema")
        && response.upstream_url.is_none()
        && response.upstream_response_body.is_none()
    {
        return None;
    }
    let body: Value = serde_json::from_slice(response.upstream_request_body.as_deref()?).ok()?;
    let target_protocol = response.target_protocol?;
    // Codex only appends a mid-session effort change as a
    // `configuration_update` input item; prefer its latest effort over the
    // starting top-level value (cc-switch 866a655f7).
    if target_protocol == AiProtocol::OpenAiResponses {
        if let Some(effort) =
            super::compat::codex_responses::codex_configuration_update_effort(&body)
                .map(str::trim)
                .filter(|effort| !effort.is_empty())
                .map(str::to_ascii_lowercase)
        {
            if effort == "disabled" {
                return Some("persistent".to_string());
            }
            return Some(effort);
        }
    }
    let effort_paths: &[&str] = match target_protocol {
        AiProtocol::OpenAiChat => &["/reasoning_effort", "/reasoning/effort"],
        AiProtocol::OpenAiResponses => &["/reasoning/effort"],
        AiProtocol::AnthropicMessages => &["/output_config/effort"],
        AiProtocol::GeminiNative => &[
            "/generationConfig/thinkingConfig/thinkingLevel",
            "/generation_config/thinking_config/thinking_level",
        ],
    };
    effort_paths.iter().find_map(|path| {
        let effort = body.pointer(path)?.as_str()?.trim();
        if effort.is_empty() {
            return None;
        }
        let normalized = effort.to_ascii_lowercase();
        // Codex's persistent tier travels on the Responses wire as
        // `reasoning.effort="disabled"` (openai/codex#40799). The wire body is
        // never rewritten here; only the displayed/logged dialect name is
        // normalized back to `persistent`.
        if target_protocol == AiProtocol::OpenAiResponses && normalized == "disabled" {
            return Some("persistent".to_string());
        }
        Some(normalized)
    })
}

/// Canonical service tier the request asked the upstream for.
///
/// Only OpenAI Chat / Responses requests carry `service_tier` (Codex Fast mode
/// writes `priority`/`fast`, Ultrafast writes `ultrafast`). This is the billing
/// fallback for the tier the upstream confirmed: an upstream that never echoes
/// a premium tier (the ChatGPT-backed Codex route returns `default`) would
/// otherwise record every Fast request at the standard price.
fn final_upstream_service_tier(response: &DebugHttpResponse) -> Option<&'static str> {
    // A local schema failure can retain the original client body without sending it.
    if response.error_category.as_deref() == Some("request_schema")
        && response.upstream_url.is_none()
        && response.upstream_response_body.is_none()
    {
        return None;
    }
    let body: Value = serde_json::from_slice(response.upstream_request_body.as_deref()?).ok()?;
    match response.target_protocol? {
        AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => body
            .pointer("/service_tier")
            .and_then(Value::as_str)
            .and_then(normalize_service_tier),
        AiProtocol::AnthropicMessages | AiProtocol::GeminiNative => None,
    }
}

pub(super) fn record_gateway_observability(
    request: &DebugHttpRequest,
    response: &DebugHttpResponse,
    context: &GatewayRuntimeContext,
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
) {
    record_gateway_observability_with_transport(
        request,
        response,
        context,
        started_at,
        ended_at,
        Default::default(),
        Default::default(),
        None,
    );
}

pub(super) fn record_gateway_observability_with_transport(
    request: &DebugHttpRequest,
    response: &DebugHttpResponse,
    context: &GatewayRuntimeContext,
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
    transport: super::super::types::GatewayRequestTransport,
    request_kind: super::super::types::GatewayRequestKind,
    websocket: Option<super::super::types::GatewayWebSocketMetadata>,
) {
    record_gateway_observability_inner(
        request,
        response,
        context,
        started_at,
        ended_at,
        transport,
        request_kind,
        websocket,
    );
    // Remove the live row only after the usage row (and `usage-log-recorded`)
    // have been published, so the UI can replace it by `trace_id` without a
    // gap. This also covers every early return above and non-recorded requests.
    if let Some(live) = response.live_request.as_ref() {
        live.finish();
    }
}

fn record_gateway_observability_inner(
    request: &DebugHttpRequest,
    response: &DebugHttpResponse,
    context: &GatewayRuntimeContext,
    started_at: DateTime<Utc>,
    ended_at: DateTime<Utc>,
    transport: super::super::types::GatewayRequestTransport,
    request_kind: super::super::types::GatewayRequestKind,
    websocket: Option<super::super::types::GatewayWebSocketMetadata>,
) {
    let Some(paths) = context.paths.as_ref() else {
        return;
    };
    let (request_path, _) = split_request_target(&request.path);
    if should_skip_observability(&request.method, &request_path) {
        return;
    }

    let duration_ms = ended_at
        .signed_duration_since(started_at)
        .num_milliseconds()
        .max(0) as u64;
    // Any path that reaches observability after `privacy.begin` must attach the
    // request mapping. If a local early return forgot it, fail closed: omit
    // every body/header and never log an unredacted error string.
    let privacy_unavailable = response.privacy.is_none()
        && response.privacy_skip.is_none()
        && context.privacy.enabled()
        && !request_skips_privacy(request);
    let privacy_usage = response.privacy.as_ref().map(|privacy| {
        let mut usage = response.token_usage.clone();
        usage.merge_max(privacy.usage());
        usage
    });
    let usage = privacy_usage.as_ref().unwrap_or(&response.token_usage);
    let input_tokens = usage.input_tokens;
    let output_tokens = usage.output_tokens;
    let cache_read_tokens = usage.cache_read_tokens;
    let cache_creation_tokens = usage.cache_creation_tokens;
    let cache_creation_1h_tokens = usage.cache_creation_1h_tokens;
    let total_tokens = usage.total_tokens();
    let app_type_override = app_type_for_request(
        request,
        context.paths.as_ref(),
        context.plugin_manager.as_ref(),
    );
    let effective_app_type = app_type_override
        .as_deref()
        .or_else(|| response.cli_key.map(|cli_key| cli_key.as_str()));
    enqueue_middleware_usage(
        context,
        request,
        response,
        usage,
        duration_ms,
        effective_app_type,
    );
    let settings = context.settings_snapshot();
    // Route-key WebSocket auxiliary turns now carry their own metadata from the
    // relay. This fallback only classifies early failures and non-routed tasks
    // (auto-review/review/compact), where no auxiliary model was applied.
    let websocket_aux = (transport == GatewayRequestTransport::Websocket
        && response.cli_key == Some(GatewayCliKey::Codex))
    .then(|| classify_codex_aux_task(request))
    .flatten();
    let aux_task = response
        .aux_task
        .or_else(|| websocket_aux.as_ref().map(|task| task.kind()));
    let aux_route_source = response
        .aux_route_source
        .clone()
        .or_else(|| websocket_aux.as_ref().map(|_| "none".to_string()));
    let auxiliary = response.auxiliary.clone().or_else(|| {
        websocket_aux.as_ref().map(|task| GatewayAuxiliaryMetadata {
            configured_mode: None,
            raw_kind: Some(task.raw_kind()),
            target_protocol: response
                .target_protocol
                .map(|protocol| protocol.as_str().to_string()),
            shaped: false,
            route_applied: false,
            route_error: None,
        })
    });
    // The live row pre-generates this id at the gateway entrance, so reusing it
    // here keeps the in-flight `trace_id` and the persisted one identical.
    let fallback_trace_id = response
        .live_request
        .as_ref()
        .map(|live| live.trace_id())
        .filter(|trace_id| !trace_id.is_empty())
        .unwrap_or_else(|| process_local_trace_id(request));
    let upstream_response_body_snapshot = response.upstream_response_body_snapshot();
    // Prefer upstream envelope id for stable usage keys (cc-switch c9ac6efd).
    // Fallback remains process-local so request-list/detail still have a unique id.
    let trace_id = match effective_app_type {
        Some(app_type) => stable_usage_request_id_for_app_type(
            app_type,
            response.provider_id.as_deref(),
            usage.envelope_id.as_deref(),
            &fallback_trace_id,
        ),
        None => fallback_trace_id,
    };

    let should_record_summary = settings.request_log_enabled || settings.metrics_enabled;
    if should_record_summary {
        // Derive success from the stream verdict, not the HTTP status code.
        // Once `write_streaming_body` has written `HTTP/1.1 200`, a later
        // mid-stream failure can no longer change that code; the outcome
        // enum records what actually reached the client.
        let success = match response.stream_outcome {
            GatewayStreamOutcome::NotStreaming => is_success_status(response.status_code),
            _ => response.stream_outcome.is_success(),
        };
        // Build compact fields first (no body/header yet) so usage-key resolution can
        // decide skip/collision before we write expensive JSONL detail.
        //
        // The upstream's own tier confirmation wins; an echo carrying no premium
        // tier (explicit `default`) is indistinguishable from an upstream that
        // never implements the echo, so the requested tier keeps billing. The
        // provider's multiplier for that tier is resolved here so a later provider
        // edit cannot rewrite the cost of an already-recorded request.
        let billed_service_tier = response
            .served_service_tier
            .clone()
            .or_else(|| final_upstream_service_tier(response).map(ToString::to_string));
        let service_tier_multiplier = billed_service_tier.as_deref().map(|service_tier| {
            service_tier_cost_multiplier(
                response.fast_cost_multiplier.as_deref(),
                response.ultrafast_cost_multiplier.as_deref(),
                Some(service_tier),
            )
        });
        // A streaming `onEvent` middleware can only report its rewrites after
        // `write_streaming_body` consumed the stream; observability runs after
        // that, so merge the live state once more here (deduplicated).
        let mut detail_observations = response.observations.clone();
        if let Some(state) = &response.middleware_state {
            detail_observations.merge_middleware_rewrites(
                &state.request_rewrites(),
                &state.provider_rewrites(),
                &state.response_rewrites(),
            );
        }
        let mut detail = GatewayRequestLogDetail {
            privacy: response.privacy.as_ref().map(|privacy| privacy.detail()),
            websocket,
            auxiliary: auxiliary.clone(),
            // Detail-only observation markers: they stay in the JSONL record and
            // are deliberately absent from the compact SQLite summary.
            native_tools: detail_observations.native_tools.clone(),
            rewrites: detail_observations.rewrites.clone(),
            summary: GatewayRequestLogSummary {
                app_type_override: app_type_override.clone(),
                transport,
                request_kind,
                aux_task,
                aux_route_source: aux_route_source.clone(),
                usage_metadata: None,
                trace_id,
                data_source: None,
                started_at,
                ended_at,
                cli_key: app_type_override
                    .as_deref()
                    .and_then(usage_stats::cli_key_from_app_type)
                    .or_else(|| response.cli_key.map(Into::into)),
                route_name: response.route_name.clone(),
                method: request.method.clone(),
                path: request_log::redact_request_path(&request.path),
                provider_id: response.provider_id.clone(),
                provider_name: response.provider_name.clone(),
                provider_type: response.provider_type.clone(),
                cost_multiplier: response.cost_multiplier.clone(),
                pricing_model_source: response.pricing_model_source.clone(),
                pricing_model: None,
                pricing_tier: None,
                requested_model: response.requested_model.clone(),
                upstream_model_id: response.upstream_model_id.clone(),
                upstream_model_name: response.upstream_model_name.clone(),
                reasoning_effort: final_upstream_reasoning_effort(response),
                service_tier: billed_service_tier,
                service_tier_multiplier,
                compaction_mode: response.compaction_mode.clone(),
                // Never persist a plaintext query credential. Plugin hosts can
                // report an SDK-normalized URL, so redact the final value here
                // regardless of where it came from.
                upstream_url: response
                    .upstream_url
                    .as_deref()
                    .map(request_log::redact_request_path),
                status_code: (transport == super::super::types::GatewayRequestTransport::Http
                    || request_kind == super::super::types::GatewayRequestKind::WebsocketHandshake)
                    .then_some(response.status_code),
                upstream_status_code: response.upstream_status_code,
                success,
                error_category: response.error_category.clone(),
                error_message: (!success).then(|| {
                    if let Some(privacy) = response.privacy.as_ref() {
                        privacy.log_text(&response.note)
                    } else if privacy_unavailable || response.privacy_skip.is_some() {
                        // An intentional skip has no mapping to restore, so the
                        // raw note must go through stateless rule redaction.
                        context.privacy.redact_log_text(&response.note)
                    } else {
                        response.note.clone()
                    }
                }),
                stream_outcome: (response.stream_outcome != GatewayStreamOutcome::NotStreaming)
                    .then_some(response.stream_outcome),
                duration_ms,
                attempt_count: response.provider_attempt_count.max(1),
                total_attempt_count: response.attempt_count.max(1),
                failover: response.failover,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                cache_creation_1h_tokens,
                total_tokens,
                request_body_bytes: request.body.len() as u64,
                response_body_bytes: response.response_body_bytes,
                is_streaming: response.is_streaming,
                first_token_ms: response.first_token_ms,
                detail_file: None,
                detail_offset: None,
                api_key_id: response.api_key_id.clone(),
                client_ip: response.client_ip.clone(),
                user_agent: response.user_agent.clone(),
                auth_outcome: response.auth_outcome.clone(),
                api_key_name: response.api_key_name.clone(),
            },
            request_headers: None,
            request_body: None,
            upstream_request_body: None,
            upstream_request_headers: None,
            plugin_request_body: None,
            response_headers: None,
            upstream_response_body: None,
            response_body: None,
            provider_attempts: response.provider_attempts.clone(),
        };

        let summary_outcome = if let Some(db) = context.db.as_ref() {
            match usage_stats::record_request_summary(db, &settings, &detail) {
                Ok(outcome) => Some(outcome),
                Err(error) => {
                    log::warn!("Failed to record proxy gateway request summary: {error}");
                    None
                }
            }
        } else {
            // No DB: still allow JSONL detail under the provisional stable/fallback id.
            Some(RecordRequestSummaryOutcome::Written {
                request_id: detail.summary.trace_id.clone(),
                collision: false,
                total_cost_usd: Decimal::ZERO,
            })
        };

        let Some(summary_outcome) = summary_outcome else {
            return;
        };

        match summary_outcome {
            RecordRequestSummaryOutcome::Skipped => {
                // Identical proxy semantic replay with existing detail: do not rewrite
                // JSONL, recount, or emit events.
            }
            RecordRequestSummaryOutcome::NeedsDetail { request_id } => {
                // Summary already exists; only retry JSONL detail attachment.
                if let Some(live) = response.live_request.as_ref() {
                    live.retag(&request_id);
                }
                detail.summary.trace_id = request_id;
                maybe_write_request_detail(
                    context,
                    paths,
                    &settings,
                    request,
                    response,
                    upstream_response_body_snapshot.as_ref(),
                    &mut detail,
                );
            }
            RecordRequestSummaryOutcome::Written {
                request_id,
                collision: _,
                total_cost_usd,
            } => {
                // The usage key can be envelope-derived or a collision fallback;
                // adopt it before the live row disappears so both rows agree.
                if let Some(live) = response.live_request.as_ref() {
                    live.retag(&request_id);
                }
                // Keep SQLite request_id and JSONL trace_id identical, including collision keys.
                detail.summary.trace_id = request_id;
                maybe_write_request_detail(
                    context,
                    paths,
                    &settings,
                    request,
                    response,
                    upstream_response_body_snapshot.as_ref(),
                    &mut detail,
                );
                // Real-time API key cost quota write-back: only the exact cost of
                // the row actually written is accumulated once.
                if total_cost_usd > Decimal::ZERO {
                    if let (Some(api_key_id), Some(manager)) = (
                        response.api_key_id.as_deref(),
                        context.plugin_manager.as_ref(),
                    ) {
                        manager.api_keys().record_usage_cost(api_key_id, total_cost_usd);
                    }
                }
                emit_usage_recorded_event(context, &detail.summary);
            }
        }
    }
}

fn maybe_write_request_detail(
    context: &GatewayRuntimeContext,
    paths: &ProxyGatewayPaths,
    settings: &ProxyGatewaySettings,
    request: &DebugHttpRequest,
    response: &DebugHttpResponse,
    upstream_response_body_snapshot: Option<&(Vec<u8>, u64)>,
    detail: &mut GatewayRequestLogDetail,
) {
    if !settings.request_log_enabled {
        return;
    }

    let privacy_blocked = response
        .error_category
        .as_deref()
        .is_some_and(|category| category.starts_with("privacy_"));
    let privacy_skipped = response.privacy_skip.is_some();
    let privacy_unavailable = response.privacy.is_none()
        && !privacy_skipped
        && context.privacy.enabled()
        && !request_skips_privacy(request);
    let request_content_type = header_value(&request.headers, "content-type");
    let response_content_type = header_value(&response.headers, "content-type");
    let request_is_multipart = request_content_type
        .is_some_and(|content_type| normalized_media_type(content_type) == "multipart/form-data");
    let store_body = |body: &[u8],
                      original_len: u64,
                      enabled: bool,
                      capture_truncated: bool,
                      content_type: Option<&str>,
                      is_multipart: bool| {
        // An intentional skip has no mapping to redact with; persist no body at
        // all rather than the raw payload.
        if !enabled || privacy_skipped {
            return None;
        }
        if let Some(metadata) = binary_body_metadata(body, original_len, content_type, is_multipart)
        {
            return Some(metadata);
        }
        if let Some(privacy) = &response.privacy {
            let redacted = privacy.log_body(body, original_len);
            return stored_body_text(
                redacted.as_bytes(),
                redacted.len() as u64,
                true,
                settings.log_max_body_size_kb,
                capture_truncated && (redacted.len() as u64) < original_len,
            );
        }
        if privacy_blocked || privacy_unavailable {
            return Some("[privacy: blocked request body omitted]".into());
        }
        stored_body_text(
            body,
            original_len,
            true,
            settings.log_max_body_size_kb,
            capture_truncated,
        )
    };
    detail.privacy = if let Some(skip) = &response.privacy_skip {
        Some(super::super::privacy::PrivacyDetail {
            provider_skipped: skip.provider_skipped_id().map(str::to_string),
            route_to: skip.route_to_model().map(str::to_string),
            log_redacted: true,
            ..Default::default()
        })
    } else {
        response
            .privacy
            .as_ref()
            .map(|privacy| {
                let mut detail = privacy.detail();
                detail.log_redacted = settings.store_request_body || settings.store_response_body;
                detail
            })
            .or_else(|| {
                (privacy_blocked || privacy_unavailable).then(|| {
                    super::super::privacy::PrivacyDetail {
                        failed: true,
                        log_redacted: true,
                        ..Default::default()
                    }
                })
            })
    };
    detail.request_headers = (settings.store_headers && !privacy_unavailable && !privacy_skipped)
        .then(|| request_log::redact_headers(&request.headers));
    detail.request_body = store_body(
        &request.body,
        request.body.len() as u64,
        settings.store_request_body,
        false,
        request_content_type,
        request_is_multipart,
    );
    detail.upstream_request_body = response.upstream_request_body.as_deref().and_then(|body| {
        store_body(
            body,
            body.len() as u64,
            settings.store_request_body,
            false,
            request_is_multipart
                .then_some(request_content_type)
                .flatten(),
            request_is_multipart,
        )
    });
    // Headers actually sent upstream are *always* redacted: the values are
    // raw at this point, unlike `request_headers` which came from the client.
    detail.upstream_request_headers =
        if settings.store_headers && !privacy_blocked && !privacy_unavailable && !privacy_skipped {
            response
                .upstream_request_headers
                .as_ref()
                .map(|headers| request_log::redact_headers(headers))
        } else {
            None
        };
    // The plugin's own body duplicates the gateway body in the common case;
    // keep it only when it explains a real difference.
    detail.plugin_request_body = response.plugin_request_body.as_deref().and_then(|body| {
        store_body(
            body,
            response.plugin_request_body_bytes,
            settings.store_request_body,
            response.plugin_request_body_truncated,
            None,
            false,
        )
    });
    let effective_upstream_body = detail
        .upstream_request_body
        .as_ref()
        .or(detail.request_body.as_ref());
    if detail.plugin_request_body.as_ref() == effective_upstream_body {
        detail.plugin_request_body = None;
    }
    detail.response_headers = (settings.store_headers && !privacy_unavailable && !privacy_skipped)
        .then(|| request_log::redact_headers(&response.headers));
    detail.upstream_response_body =
        upstream_response_body_snapshot.and_then(|(body, original_len)| {
            store_body(
                body,
                *original_len,
                settings.store_response_body,
                false,
                response_content_type,
                false,
            )
        });
    detail.response_body = store_body(
        &response.body,
        response.response_body_bytes,
        settings.store_response_body,
        false,
        response_content_type,
        false,
    );
    if let Some(privacy) = &response.privacy {
        for headers in [
            &mut detail.request_headers,
            &mut detail.upstream_request_headers,
            &mut detail.response_headers,
        ]
        .into_iter()
        .flatten()
        {
            for value in headers.values_mut() {
                *value = privacy.log_text(value);
            }
        }
        for attempt in &mut detail.provider_attempts {
            if let Some(message) = &mut attempt.error_message {
                *message = privacy.log_text(message);
            }
        }
    } else if privacy_blocked || privacy_unavailable || privacy_skipped {
        detail.request_headers = None;
        detail.response_headers = None;
        if privacy_unavailable || privacy_skipped {
            for attempt in &mut detail.provider_attempts {
                if let Some(message) = &mut attempt.error_message {
                    *message = context.privacy.redact_log_text(message);
                }
            }
        }
    }

    // Originals never enter the record; they are only reachable through the
    // explicit reveal command while this process keeps them in memory.
    if let Some(privacy) = &response.privacy {
        super::super::privacy::reveal::remember(&detail.summary.trace_id, &privacy.hit_originals());
    }

    // The summary row was written before the JSONL detail; copy the resolved
    // pricing metadata so JSONL reads match the SQLite summary/fallback path.
    if let Some(db) = context.db.as_ref() {
        if let Ok(Some((pricing_model, pricing_tier))) =
            usage_stats::request_log_pricing_metadata(db, &detail.summary.trace_id)
        {
            detail.summary.pricing_model = pricing_model;
            detail.summary.pricing_tier = pricing_tier;
        }
    }

    let record = request_log::new_request_log_record(detail.clone());
    match request_log::write_request_log(paths, settings, &record) {
        Ok(Some(location)) => {
            detail.summary.detail_file = Some(location.detail_file);
            detail.summary.detail_offset = Some(location.detail_offset);
            // Best-effort: attach locator to the existing SQLite summary row.
            if let Some(db) = context.db.as_ref() {
                if let Err(error) = usage_stats::update_request_detail_locator(
                    db,
                    &detail.summary.trace_id,
                    detail.summary.detail_file.as_deref(),
                    detail.summary.detail_offset,
                ) {
                    log::warn!("Failed to attach gateway detail locator to summary: {error}");
                }
            }
        }
        Ok(None) => {}
        Err(error) => {
            log::warn!("Failed to record proxy gateway request detail: {error}");
        }
    }
}

/// `/agent/<id>/...` requests are attributed to the agent package's declared
/// `gateway.usageGroup` when present, otherwise to the opaque `agent:<id>`
/// bucket. They never masquerade as the protocol family that served them.
///
/// Sibling packages may share one `takeoverScope` (Antigravity App + CLI), so
/// the manifest lives under the scope rather than the agent id. Discovery is
/// consulted first to map the id to its scope; the id-keyed manifest stays as
/// the fallback for unloaded plugins and tests without a plugin manager.
fn agent_app_type_from_path(
    request_target: &str,
    paths: Option<&crate::coding::proxy_gateway::paths::ProxyGatewayPaths>,
    plugin_manager: Option<&crate::plugins::PluginManagerState>,
) -> Option<String> {
    let (path, _) = split_request_target(request_target);
    let rest = path.strip_prefix("/agent/")?;
    let agent_id = rest.split('/').next()?;
    if agent_id.is_empty() {
        return None;
    }
    let usage_group_for_scope = |scope: &str| {
        paths
            .and_then(|paths| {
                crate::coding::proxy_gateway::cli_proxy::agent::manifest_runtime_metadata(
                    paths, scope,
                )
            })
            .and_then(|metadata| metadata.usage_group)
            .map(|usage_group| usage_group.trim().to_string())
            .filter(|usage_group| !usage_group.is_empty())
    };
    if let Some(manager) = plugin_manager {
        if let Ok(discovery) = crate::plugins::agent_rt::discovery_for_manager(manager) {
            if let Some(agent) = discovery.agents.iter().find(|agent| agent.id == agent_id) {
                if let Some(usage_group) = agent
                    .gateway
                    .usage_group
                    .as_deref()
                    .map(str::trim)
                    .filter(|usage_group| !usage_group.is_empty())
                {
                    return Some(usage_group.to_string());
                }
                if let Some(usage_group) = usage_group_for_scope(agent.takeover_scope()) {
                    return Some(usage_group);
                }
            }
        }
    }
    if let Some(usage_group) = usage_group_for_scope(agent_id) {
        return Some(usage_group);
    }
    Some(format!("agent:{agent_id}"))
}

/// Resolve the usage `app_type` attribution for one request.
///
/// `/agent/<id>/...` keeps the agent manifest attribution. Every `/plugin/*`
/// and Magpie root `/v1/*` route — including probes and model catalogs that
/// reach observability (non-GET/HEAD 405s, plugin model lists) — serves direct
/// plugin API traffic, so it follows `x-magpie-caller-agent` when it names a
/// valid plugin agent or a known built-in usage tool other than the aggregate
/// agent bucket, and otherwise falls back to the built-in `plugin` dimension.
/// Native CLI routes return `None` so the caller keeps its `route.cli_key`
/// attribution.
pub(super) fn app_type_for_request(
    request: &DebugHttpRequest,
    paths: Option<&crate::coding::proxy_gateway::paths::ProxyGatewayPaths>,
    plugin_manager: Option<&crate::plugins::PluginManagerState>,
) -> Option<String> {
    if let Some(app_type) = agent_app_type_from_path(&request.path, paths, plugin_manager) {
        return Some(app_type);
    }
    if super::routes::match_plugin_route(&request.path).is_some()
        || super::routes::match_magpie_compat_route(&request.path).is_some()
    {
        return Some(plugin_caller_app_type(request));
    }
    None
}

/// The caller hint for `/plugin/*` and Magpie root traffic.
///
/// Only a valid dynamic `agent:<id>` or a known built-in usage tool other than
/// `GatewayUsageTool::Agent` is accepted (built-in names match
/// case-insensitively and normalize to `as_str()`); every missing, malformed or
/// unknown value falls back to the built-in `plugin` bucket so no unreadable
/// `app_type` can ever reach the database.
fn plugin_caller_app_type(request: &DebugHttpRequest) -> String {
    let fallback = GatewayUsageTool::Plugin.as_str();
    let Some(raw) = header_value(&request.headers, "x-magpie-caller-agent") else {
        return fallback.to_string();
    };
    let decoded = super::upstream::percent_decode(raw.trim());
    let value = decoded.trim();
    if let Some(agent_id) = value.strip_prefix("agent:") {
        if crate::plugins::agent_rt::is_valid_agent_id(agent_id) {
            return value.to_string();
        }
    }
    let normalized = value.to_ascii_lowercase();
    if let Some(tool) = usage_stats::cli_key_from_app_type(&normalized) {
        if tool != GatewayUsageTool::Agent {
            return tool.as_str().to_string();
        }
    }
    fallback.to_string()
}

fn emit_usage_recorded_event(context: &GatewayRuntimeContext, summary: &GatewayRequestLogSummary) {
    let Some(app_handle) = context.app_handle.as_ref() else {
        return;
    };
    let Some(cli_key) = summary.cli_key else {
        return;
    };

    let payload = GatewayUsageRecordedEvent {
        cli_key: Some(cli_key),
        trace_id: Some(summary.trace_id.clone()),
        data_source: "proxy".to_string(),
        inserted_records: 1,
    };
    if let Err(error) = app_handle.emit("usage-log-recorded", payload) {
        log::warn!("Failed to emit gateway usage recorded event: {error}");
    }
}

pub(super) fn should_skip_observability(method: &str, request_path: &str) -> bool {
    if method == "GET" && request_path == "/health" {
        return true;
    }
    // Classic OpenAI billing endpoints are API-key self-service queries, not
    // model traffic: they must not create request rows or live entries.
    if super::routes::match_billing_route(request_path).is_some() {
        return true;
    }
    // The internal Bun host notification route is local plumbing, never model
    // traffic, regardless of the method it was probed with.
    if request_path == "/v1/magpie/notify" {
        return true;
    }
    // Magpie's read-only root surface (catalog, cached quota labels, one
    // session's route) is not model traffic and must not create request rows.
    if matches!(method, "GET" | "HEAD")
        && matches!(
            request_path,
            "/v1/models" | "/v1/magpie/quotas" | "/v1/magpie/route"
        )
    {
        return true;
    }
    // Direct plugin route probes are local health checks: like the CLI route
    // probes below, they must not create request rows or touch statistics.
    if matches!(method, "GET" | "HEAD")
        && super::routes::match_plugin_route(request_path)
            .is_some_and(|route| route.kind == super::routes::PluginRouteKind::Probe)
    {
        return true;
    }
    matches!(method, "GET" | "HEAD")
        && matches!(
            request_path,
            "/anthropic" | "/openai/v1" | "/grok/v1" | "/gemini/v1beta"
        )
}

/// The USD cost of one request for the `onUsage` row, computed with the same
/// synchronous pricing path `record_request_summary` uses. `None` when the
/// model has no price entry (unpriced is not free).
fn middleware_usage_cost(
    context: &GatewayRuntimeContext,
    response: &DebugHttpResponse,
    usage: &TokenUsage,
) -> Option<f64> {
    use rust_decimal::Decimal;
    use std::str::FromStr;

    let db = context.db.as_ref()?;
    let model = response
        .upstream_model_id
        .as_deref()
        .or(response.requested_model.as_deref())
        .filter(|model| !model.trim().is_empty())?;
    let input_tokens = usage.input_tokens.unwrap_or(0);
    let output_tokens = usage.output_tokens.unwrap_or(0);
    let cache_read_tokens = usage.cache_read_tokens.unwrap_or(0);
    let cache_creation_tokens = usage.cache_creation_tokens.unwrap_or(0);
    let cache_creation_1h_tokens = usage.cache_creation_1h_tokens.unwrap_or(0);
    let breakdown = db
        .with_conn(|conn| {
            if !usage_stats::session_model_has_pricing(conn, model) {
                return Ok(None);
            }
            Ok(Some(
                usage_stats::calculate_session_costs_with_1h_and_tiers(
                    conn,
                    model,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    cache_creation_1h_tokens,
                    true,
                )
                .cost,
            ))
        })
        .ok()
        .flatten()?;
    let cost_multiplier = response
        .cost_multiplier
        .as_deref()
        .and_then(|value| Decimal::from_str(value.trim()).ok())
        .unwrap_or(Decimal::ONE);
    // Mirror the summary writer: the tier the upstream confirmed wins, the
    // requested tier is the fallback, and only unset multipliers are 1.0.
    let service_tier = response
        .served_service_tier
        .clone()
        .or_else(|| final_upstream_service_tier(response).map(ToString::to_string));
    let service_tier_multiplier = service_tier
        .as_deref()
        .map(|service_tier| {
            service_tier_cost_multiplier(
                response.fast_cost_multiplier.as_deref(),
                response.ultrafast_cost_multiplier.as_deref(),
                Some(service_tier),
            )
        })
        .and_then(|value| Decimal::from_str(value.trim()).ok())
        .unwrap_or(Decimal::ONE);
    let formatted = usage_stats::format_decimal_cost(
        breakdown.total() * cost_multiplier * service_tier_multiplier,
    );
    formatted.parse::<f64>().ok()
}

/// Hand the settled request to `onUsage` middlewares. Only safe, allowlisted
/// usage fields reach a plugin: no bodies, headers or signed-in credentials.
fn enqueue_middleware_usage(
    context: &GatewayRuntimeContext,
    request: &DebugHttpRequest,
    response: &DebugHttpResponse,
    usage: &TokenUsage,
    duration_ms: u64,
    effective_app_type: Option<&str>,
) {
    let Some(manager) = context.plugin_manager.as_ref() else {
        return;
    };
    let middleware = manager.middleware();
    if !middleware.has_usage_hooks() {
        return;
    }
    let (request_path, _) = split_request_target(&request.path);
    let success = match response.stream_outcome {
        GatewayStreamOutcome::NotStreaming => is_success_status(response.status_code),
        _ => response.stream_outcome.is_success(),
    };
    let cost = middleware_usage_cost(context, response, usage);
    middleware.enqueue_on_usage(middleware_usage_row(
        response,
        usage,
        duration_ms,
        &request_path,
        success,
        cost,
        effective_app_type,
    ));
}

/// The allowlisted row handed to `onUsage`. Pure so its field mapping (and the
/// distinction between a rejected request and a real provider account) is
/// directly testable.
fn middleware_usage_row(
    response: &DebugHttpResponse,
    usage: &TokenUsage,
    duration_ms: u64,
    request_path: &str,
    success: bool,
    cost: Option<f64>,
    effective_app_type: Option<&str>,
) -> Value {
    // Magpie's row fields come first, in its own vocabulary, so a Magpie
    // middleware reading `row.provider` / `row.ttftMs` works unchanged; the
    // gateway's original camelCase fields stay beside them for older plugins.
    // `agent` / `cliKey` follow the same attribution as the persisted summary:
    // plugin and Magpie routes never expose the borrowed pipeline CLI key.
    let cli_key = effective_app_type.or_else(|| response.cli_key.map(|key| key.as_str()));
    let agent = cli_key.unwrap_or_default();
    let model = response
        .upstream_model_id
        .clone()
        .or_else(|| response.requested_model.clone())
        .unwrap_or_default();
    // Real request facts only. `TokenUsage` has no reasoning-token counter, so
    // `reasoning` stays 0 rather than guessing from unrelated fields.
    let reasoning_tokens = 0_u64;
    let rejected = response.error_category.as_deref() == Some("middleware_rejected");
    let provider_account = response.plugin_account.as_deref().unwrap_or("");
    serde_json::json!({
        "time": chrono::Utc::now().timestamp_millis(),
        "operation": response.route_name,
        "agent": agent,
        "provider": response.provider_id,
        "providerAccount": provider_account,
        "model": model,
        "requested": response.requested_model,
        "served": response.upstream_model_id,
        "input": usage.input_tokens.unwrap_or(0),
        "output": usage.output_tokens.unwrap_or(0),
        "cacheRead": usage.cache_read_tokens.unwrap_or(0),
        "cacheWrite": usage.cache_creation_tokens.unwrap_or(0),
        "reasoning": reasoning_tokens,
        "ms": duration_ms,
        "ttftMs": response.first_token_ms.unwrap_or(0),
        "status": response.status_code,
        "errType": response.error_category,
        "kind": response.aux_task.map(|kind| kind.as_str()),
        "rejected": rejected,
        "tries": response.attempt_count,
        "cost": cost,
        // Gateway-native aliases.
        "cliKey": cli_key,
        "route": response.route_name,
        "path": request_path,
        "providerId": response.provider_id,
        "providerName": response.provider_name,
        "requestedModel": response.requested_model,
        "upstreamModel": response.upstream_model_id,
        "stream": response.is_streaming,
        "success": success,
        "durationMs": duration_ms,
        "inputTokens": usage.input_tokens,
        "outputTokens": usage.output_tokens,
        "cacheReadTokens": usage.cache_read_tokens,
        "cacheCreationTokens": usage.cache_creation_tokens,
        "cacheCreation1hTokens": usage.cache_creation_1h_tokens,
        "totalTokens": usage.total_tokens(),
    })
}

fn process_local_trace_id(request: &DebugHttpRequest) -> String {
    let run_id = TRACE_RUN_ID
        .get_or_init(|| format!("{}-{}", std::process::id(), Utc::now().timestamp_micros()));
    format!("gw-{}-{}", run_id, request.id)
}

fn is_success_status(status_code: u16) -> bool {
    (200..=399).contains(&status_code)
}

fn is_binary_log_content_type(content_type: &str) -> bool {
    let media_type = normalized_media_type(content_type);
    if media_type.is_empty() {
        return false;
    }
    if media_type == "application/json" || media_type.ends_with("+json") {
        return false;
    }
    if media_type.starts_with("text/") {
        return false;
    }
    true
}

fn looks_like_binary_bytes(body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    body.contains(&0) || std::str::from_utf8(body).is_err()
}

/// Compact JSONL metadata for bodies that must not be stored as UTF-8 text:
/// multipart uploads and binary responses. The caller still keeps the numeric
/// summary fields (`status_code`, `response_body_bytes`, token usage, ...).
fn binary_body_metadata(
    body: &[u8],
    original_len: u64,
    content_type: Option<&str>,
    is_multipart: bool,
) -> Option<String> {
    if is_multipart {
        let media_type = content_type
            .map(normalized_media_type)
            .filter(|media_type| !media_type.is_empty())
            .unwrap_or_else(|| "multipart/form-data".to_string());
        return Some(format!(
            "[multipart body omitted: content_type={media_type}, bytes={original_len}]"
        ));
    }
    if let Some(content_type) = content_type.filter(|value| !value.trim().is_empty()) {
        if is_binary_log_content_type(content_type) {
            return Some(format!(
                "[binary body omitted: content_type={}, bytes={original_len}]",
                normalized_media_type(content_type)
            ));
        }
        return None;
    }
    looks_like_binary_bytes(body)
        .then(|| format!("[binary body omitted: content_type=unknown, bytes={original_len}]"))
}

fn stored_body_text(
    body: &[u8],
    original_len: u64,
    enabled: bool,
    max_body_size_kb: u64,
    capture_truncated: bool,
) -> Option<String> {
    if !enabled {
        return None;
    }
    let max_bytes = max_body_size_kb.saturating_mul(1024) as usize;
    if max_bytes == 0 {
        return Some(String::new());
    }
    // The plugin host caps its capture at 256 KiB, which can bite before the
    // configured log limit. Such a prefix must never look like a whole body.
    let truncated_before_storage = capture_truncated && (body.len() as u64) < original_len;
    if original_len <= max_bytes as u64 && !truncated_before_storage {
        return Some(String::from_utf8_lossy(body).to_string());
    }
    let mut text = String::from_utf8_lossy(&body[..body.len().min(max_bytes)]).to_string();
    text.push_str(&format!(
        "\n[truncated: stored {} of {} bytes]",
        body.len().min(max_bytes),
        original_len
    ));
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::super::http_io::json_response;
    use super::*;
    use crate::coding::proxy_gateway::types::{GatewayCliKey, GatewayRequestLogFilters};
    use crate::db::SqliteDbState;
    use serde_json::json;

    fn request_with_id(id: u64) -> DebugHttpRequest {
        DebugHttpRequest {
            id,
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// The in-flight row and the persisted row must share one `trace_id`, and
    /// the live entry must be gone once observability has written the usage row.
    #[test]
    fn the_live_request_trace_id_becomes_the_persisted_usage_id() {
        use super::super::live_requests::LiveRequestInit;
        use crate::coding::proxy_gateway::types::{
            GatewayLiveRequestPhase, GatewayRequestKind, GatewayRequestTransport, GatewayUsageTool,
        };

        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings::default(),
            Some(db.clone()),
            Some(paths),
        );
        let live = context.live_requests.begin(LiveRequestInit {
            trace_id: "gw-live-trace".to_string(),
            cli_key: Some(GatewayUsageTool::Claude),
            app_type: "claude".to_string(),
            route_name: "anthropic".to_string(),
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            requested_model: Some("client-model".to_string()),
            reasoning_effort: None,
            service_tier: None,
            request_kind: GatewayRequestKind::Request,
            transport: GatewayRequestTransport::Http,
            phase: GatewayLiveRequestPhase::Waiting,
            is_streaming: false,
            client_ip: None,
            user_agent: None,
        });
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.live_request = Some(live.clone());

        let started_at = Utc::now();
        record_gateway_observability_with_transport(
            &request_with_id(123),
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(10),
            GatewayRequestTransport::Http,
            GatewayRequestKind::Request,
            None,
        );

        assert!(
            context.live_requests.snapshot().is_empty(),
            "the live row must be finished after the usage row is written"
        );
        let logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        assert_eq!(logs.total, 1);
        assert_eq!(logs.data[0].trace_id, "gw-live-trace");
    }

    fn response_with_upstream_body(body: Value) -> DebugHttpResponse {
        let mut response = json_response(200, "OK", json!({"ok": true}), "anthropic", None, "test");
        response.cli_key = Some(GatewayCliKey::Claude);
        response.provider_id = Some("provider-a".to_string());
        response.requested_model = Some("client-model".to_string());
        response.upstream_model_id = Some("upstream-model".to_string());
        response.target_protocol = Some(AiProtocol::OpenAiResponses);
        response.upstream_request_body = Some(serde_json::to_vec(&body).unwrap());
        response
    }

    #[test]
    fn request_rate_uses_a_trailing_minute_and_expires_without_new_arrivals() {
        let mut window = RequestRateWindow::default();
        let start = Instant::now();
        assert_eq!(window.count(start), 0);
        window.record(start, GatewayCliKey::Claude);
        window.record(start, GatewayCliKey::Codex);
        window.record(start + Duration::from_secs(30), GatewayCliKey::Claude);
        assert_eq!(window.count(start + Duration::from_millis(59_999)), 3);
        assert_eq!(
            window.counts_by_cli(start + Duration::from_millis(59_999)),
            HashMap::from([(GatewayCliKey::Claude, 2), (GatewayCliKey::Codex, 1),])
        );
        assert_eq!(window.count(start + Duration::from_secs(60)), 1);
        assert_eq!(
            window.counts_by_cli(start + Duration::from_secs(60)),
            HashMap::from([(GatewayCliKey::Claude, 1)])
        );
        assert_eq!(window.count(start + Duration::from_secs(90)), 0);
        window.record(start + Duration::from_secs(91), GatewayCliKey::Gemini);
        assert_eq!(window.count(start + Duration::from_secs(91)), 1);
    }

    #[test]
    fn final_effort_reads_explicit_upstream_dialects_without_inference() {
        for (protocol, body, expected) in [
            (
                AiProtocol::OpenAiChat,
                json!({"reasoning_effort": " high "}),
                Some("high"),
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"reasoning": {"effort": "xhigh"}}),
                Some("xhigh"),
            ),
            (
                // Responses `disabled` is the wire spelling of Codex's
                // persistent tier; the display layer normalizes it back.
                AiProtocol::OpenAiResponses,
                json!({"reasoning": {"effort": "disabled"}}),
                Some("persistent"),
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"reasoning": {"effort": " Disabled "}}),
                Some("persistent"),
            ),
            (
                // Chat's own `disabled` keeps its meaning.
                AiProtocol::OpenAiChat,
                json!({"reasoning_effort": "disabled"}),
                Some("disabled"),
            ),
            (
                AiProtocol::OpenAiChat,
                json!({"reasoning": {"effort": "disabled"}}),
                Some("disabled"),
            ),
            (
                AiProtocol::AnthropicMessages,
                json!({"output_config": {"effort": "max"}}),
                Some("max"),
            ),
            (
                AiProtocol::GeminiNative,
                json!({"generationConfig": {"thinkingConfig": {"thinkingLevel": "HIGH"}}}),
                Some("high"),
            ),
            (
                AiProtocol::GeminiNative,
                json!({"generation_config": {"thinking_config": {"thinking_level": "low"}}}),
                Some("low"),
            ),
            (
                AiProtocol::OpenAiChat,
                json!({"reasoning_effort": "none"}),
                Some("none"),
            ),
            (
                AiProtocol::OpenAiChat,
                json!({"reasoning": {"effort": "minimal"}}),
                Some("minimal"),
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"reasoning": {"enabled": false}}),
                None,
            ),
            (
                AiProtocol::AnthropicMessages,
                json!({"thinking": {"type": "enabled", "budget_tokens": 8192}}),
                None,
            ),
            (
                AiProtocol::OpenAiChat,
                json!({"model": "gpt-5-high", "reasoning_effort": "  "}),
                None,
            ),
            (
                AiProtocol::OpenAiChat,
                json!({"reasoning_effort": 1, "messages": [{"reasoning_effort": "high"}]}),
                None,
            ),
        ] {
            let mut response = response_with_upstream_body(body.clone());
            response.target_protocol = Some(protocol);
            assert_eq!(
                final_upstream_reasoning_effort(&response).as_deref(),
                expected,
                "{body}"
            );
        }
        let mut response = response_with_upstream_body(json!({"reasoning_effort": "high"}));
        response.target_protocol = Some(AiProtocol::OpenAiChat);
        response.error_category = Some("upstream_bad_request".to_string());
        assert_eq!(
            final_upstream_reasoning_effort(&response).as_deref(),
            Some("high")
        );
        response.error_category = Some("request_schema".to_string());
        assert_eq!(final_upstream_reasoning_effort(&response), None);
        response.upstream_url = Some("https://upstream.test/v1/responses".to_string());
        assert_eq!(
            final_upstream_reasoning_effort(&response).as_deref(),
            Some("high")
        );
        response.error_category = None;
        response.upstream_request_body = Some(b"not json".to_vec());
        assert_eq!(final_upstream_reasoning_effort(&response), None);
        response.upstream_request_body = None;
        assert_eq!(final_upstream_reasoning_effort(&response), None);
    }

    #[test]
    fn final_effort_ignores_fields_from_other_protocols() {
        let mut response = response_with_upstream_body(json!({
            "reasoning_effort": "low",
            "reasoning": { "effort": "medium" },
            "output_config": { "effort": "max" },
            "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
        }));
        response.source_protocol = Some(AiProtocol::AnthropicMessages);
        for (target, expected) in [
            (AiProtocol::OpenAiChat, "low"),
            (AiProtocol::OpenAiResponses, "medium"),
            (AiProtocol::AnthropicMessages, "max"),
            (AiProtocol::GeminiNative, "high"),
        ] {
            response.target_protocol = Some(target);
            assert_eq!(
                final_upstream_reasoning_effort(&response).as_deref(),
                Some(expected)
            );
        }
        response.target_protocol = None;
        assert_eq!(final_upstream_reasoning_effort(&response), None);
        response.target_protocol = Some(AiProtocol::OpenAiResponses);
        response.upstream_request_body = Some(br#"{"reasoning_effort":"high"}"#.to_vec());
        assert_eq!(final_upstream_reasoning_effort(&response), None);
    }

    #[test]
    fn final_service_tier_reads_openai_bodies_only() {
        for (protocol, body, expected) in [
            (
                AiProtocol::OpenAiResponses,
                json!({"service_tier": "priority"}),
                Some("fast"),
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"service_tier": "fast"}),
                Some("fast"),
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"service_tier": " UltraFast "}),
                Some("ultrafast"),
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"service_tier": "default"}),
                None,
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"service_tier": "auto"}),
                None,
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"service_tier": "flex"}),
                None,
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"service_tier": ""}),
                None,
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"service_tier": 2}),
                None,
            ),
            (
                AiProtocol::OpenAiChat,
                json!({"service_tier": "priority"}),
                Some("fast"),
            ),
            (
                AiProtocol::AnthropicMessages,
                json!({"service_tier": "ultrafast"}),
                None,
            ),
            (
                AiProtocol::GeminiNative,
                json!({"service_tier": "ultrafast"}),
                None,
            ),
        ] {
            let mut response = response_with_upstream_body(body.clone());
            response.target_protocol = Some(protocol);
            assert_eq!(final_upstream_service_tier(&response), expected, "{body}");
        }

        let mut response = response_with_upstream_body(json!({"service_tier": "priority"}));
        response.target_protocol = Some(AiProtocol::OpenAiResponses);
        response.error_category = Some("request_schema".to_string());
        assert_eq!(final_upstream_service_tier(&response), None);
        response.upstream_url = Some("https://upstream.test/v1/responses".to_string());
        assert_eq!(final_upstream_service_tier(&response), Some("fast"));
        response.error_category = None;
        response.upstream_request_body = Some(b"not json".to_vec());
        assert_eq!(final_upstream_service_tier(&response), None);
        response.upstream_request_body = None;
        assert_eq!(final_upstream_service_tier(&response), None);
        response.upstream_request_body = Some(br#"{"service_tier":"fast"}"#.to_vec());
        response.target_protocol = None;
        assert_eq!(final_upstream_service_tier(&response), None);
    }

    #[test]
    fn websocket_auxiliary_turns_are_visible_but_marked_not_applied() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            store_request_body: true,
            store_response_body: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths));
        let started_at = Utc::now();

        let mut request = request_with_id(77);
        request.method = "WS".to_string();
        request.path = "/openai/v1/responses".to_string();
        request.body = serde_json::to_vec(&json!({
            "type": "response.create",
            "client_metadata": {
                "x-codex-turn-metadata": json!({"thread_source": "thread_title"}).to_string()
            }
        }))
        .unwrap();
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.cli_key = Some(GatewayCliKey::Codex);
        response.provider_id = Some("provider-ws".to_string());
        response.target_protocol = Some(AiProtocol::OpenAiResponses);

        record_gateway_observability_with_transport(
            &request,
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(50),
            GatewayRequestTransport::Websocket,
            crate::coding::proxy_gateway::types::GatewayRequestKind::Request,
            None,
        );

        let logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        let item = logs
            .data
            .iter()
            .find(|item| item.provider_id == "provider-ws")
            .expect("websocket turn was recorded");
        assert_eq!(
            item.aux_task,
            Some(crate::coding::proxy_gateway::types::CodexAuxTaskKind::Title)
        );
        assert_eq!(item.aux_route_source.as_deref(), Some("none"));

        // The DB-only fallback (used when the JSONL detail is missing) reads the
        // same two columns through a different SELECT; make sure its indices
        // stay aligned with the list query above.
        let fallback = usage_stats::request_log_detail_from_summary(&db, &item.trace_id)
            .unwrap()
            .expect("summary fallback");
        assert_eq!(
            fallback.summary.aux_task,
            Some(crate::coding::proxy_gateway::types::CodexAuxTaskKind::Title)
        );
        assert_eq!(fallback.summary.aux_route_source.as_deref(), Some("none"));

        let detail =
            request_log::get_request_log_detail(context.paths.as_ref().unwrap(), &item.trace_id)
                .unwrap()
                .expect("JSONL detail");
        let auxiliary = detail.auxiliary.expect("auxiliary detail");
        assert_eq!(auxiliary.raw_kind.as_deref(), Some("thread_title"));
        assert!(!auxiliary.route_applied);
        assert_eq!(auxiliary.configured_mode, None);
    }

    #[test]
    fn observability_fails_closed_when_a_privacy_turn_forgot_its_request_mapping() {
        use crate::coding::proxy_gateway::privacy::{CompiledPolicy, PrivacySettings};

        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            store_request_body: true,
            store_response_body: true,
            store_headers: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths));
        let mut privacy_settings = PrivacySettings {
            enabled: true,
            ..Default::default()
        };
        privacy_settings.rules.builtins.push("email".into());
        context
            .privacy
            .publish(CompiledPolicy::compile(&privacy_settings).unwrap());
        let started_at = Utc::now();

        let mut request = request_with_id(91);
        request.headers = vec![("x-client".into(), "user@example.com".into())];
        request.body = br#"{"input":"user@example.com"}"#.to_vec();
        let mut response = response_with_upstream_body(json!({"echo": "user@example.com"}));
        response.provider_id = Some("provider-private".to_string());
        response.status_code = 502;
        response.note = "upstream refused user@example.com".to_string();
        response.error_category = Some("upstream_failed".to_string());
        response.body = br#"{"error":"user@example.com"}"#.to_vec();
        response.response_body_bytes = response.body.len() as u64;
        response.upstream_request_body = Some(br#"{"input":"user@example.com"}"#.to_vec());
        response.upstream_request_headers = Some(vec![(
            "authorization".into(),
            "Bearer user@example.com".into(),
        )]);
        response.upstream_response_body = Some(br#"{"error":"user@example.com"}"#.to_vec());
        response.upstream_response_body_bytes =
            response.upstream_response_body.as_ref().unwrap().len() as u64;
        assert!(response.privacy.is_none());

        record_gateway_observability(
            &request,
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(50),
        );

        let logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        let item = logs
            .data
            .iter()
            .find(|item| item.provider_id == "provider-private")
            .expect("failed privacy turn was recorded");
        let detail =
            request_log::get_request_log_detail(context.paths.as_ref().unwrap(), &item.trace_id)
                .unwrap()
                .expect("JSONL detail");

        // The missing request mapping is reported as a failed privacy detail,
        // and every raw body/header is replaced instead of being written.
        let privacy = detail.privacy.as_ref().expect("fail-closed privacy detail");
        assert!(privacy.failed);
        for body in [
            &detail.request_body,
            &detail.upstream_request_body,
            &detail.response_body,
            &detail.upstream_response_body,
        ] {
            assert_eq!(
                body.as_deref(),
                Some("[privacy: blocked request body omitted]")
            );
        }
        assert!(detail.request_headers.is_none());
        assert!(detail.upstream_request_headers.is_none());
        assert!(detail.response_headers.is_none());
        assert!(!serde_json::to_string(&detail)
            .unwrap()
            .contains("user@example.com"));
        assert!(!item
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("user@example.com"));
    }

    #[test]
    fn recorded_privacy_hits_keep_aligned_in_memory_originals_for_reveal() {
        use crate::coding::proxy_gateway::privacy::reveal;
        use crate::coding::proxy_gateway::privacy::{CompiledPolicy, PrivacySettings};

        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            store_request_body: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let mut privacy_settings = PrivacySettings {
            enabled: true,
            ..Default::default()
        };
        privacy_settings.rules.builtins.push("email".into());
        context
            .privacy
            .publish(CompiledPolicy::compile(&privacy_settings).unwrap());
        let started_at = Utc::now();

        let api_key = "sk-proj-A1b2C3d4E5f6G7h8";
        let email = "user@example.com";
        let body = format!(r#"{{"input":"{api_key} {email}"}}"#).into_bytes();
        // A unique request id keeps this trace separate from every other test's
        // entry in the process-wide reveal store.
        let mut request = request_with_id(9942);
        request.body = body.clone();
        let privacy_request = context
            .privacy
            .begin("codex", &[], &body, None)
            .unwrap()
            .expect("privacy request");
        privacy_request.prepare(&body, "openai").unwrap();

        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.provider_id = Some("provider-reveal".to_string());
        response.privacy = Some(privacy_request);

        record_gateway_observability(
            &request,
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(50),
        );

        let logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        let item = logs
            .data
            .iter()
            .find(|item| item.provider_id == "provider-reveal")
            .expect("privacy request was recorded");
        let detail = request_log::get_request_log_detail(&paths, &item.trace_id)
            .unwrap()
            .expect("JSONL detail");
        let hits = &detail.privacy.as_ref().expect("privacy detail").hits;

        let revealed = reveal::values(&item.trace_id).expect("in-memory originals");
        assert_eq!(revealed.len(), hits.len());
        assert_eq!(hits.len(), 2);
        assert_eq!(revealed[0].as_deref(), Some(api_key));
        assert_eq!(revealed[1].as_deref(), Some(email));
        for (hit, original) in hits.iter().zip(&revealed) {
            assert_eq!(
                hit.original_len,
                original.as_deref().unwrap().chars().count()
            );
        }

        // The recorded detail still never contains an original value.
        let serialized = serde_json::to_string(&detail).unwrap();
        assert!(!serialized.contains(api_key));
        assert!(!serialized.contains(email));
    }

    /// The upstream's own confirmation wins, and an echo that carries no premium
    /// tier falls back to the requested one instead of billing full price.
    #[test]
    fn service_tier_prefers_the_served_echo_and_falls_back_to_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths));
        let started_at = Utc::now();

        // Upstream confirmed Ultrafast while the request asked for Fast.
        let mut served = response_with_upstream_body(json!({"ok": true}));
        served.provider_id = Some("provider-served".to_string());
        served.served_service_tier = Some("ultrafast".to_string());
        served.upstream_request_body = Some(br#"{"service_tier":"priority"}"#.to_vec());
        served.fast_cost_multiplier = Some(" 2.5 ".to_string());
        served.ultrafast_cost_multiplier = Some("6".to_string());
        record_gateway_observability(
            &request_with_id(1),
            &served,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(50),
        );

        // Upstream returned an unusable echo (`default`): the requested Fast tier bills.
        let mut requested = response_with_upstream_body(json!({"ok": true}));
        requested.provider_id = Some("provider-requested".to_string());
        requested.upstream_request_body = Some(br#"{"service_tier":"ultrafast"}"#.to_vec());
        requested.fast_cost_multiplier = Some("2.5".to_string());
        record_gateway_observability(
            &request_with_id(2),
            &requested,
            &context,
            started_at + chrono::Duration::milliseconds(60),
            started_at + chrono::Duration::milliseconds(110),
        );

        // Standard processing on both sides records no tier at all.
        let mut standard = response_with_upstream_body(json!({"ok": true}));
        standard.provider_id = Some("provider-standard".to_string());
        standard.upstream_request_body = Some(br#"{"service_tier":"default"}"#.to_vec());
        record_gateway_observability(
            &request_with_id(3),
            &standard,
            &context,
            started_at + chrono::Duration::milliseconds(120),
            started_at + chrono::Duration::milliseconds(170),
        );

        let tier_columns_for = |provider_id: &str| {
            db.with_conn(|conn| {
                conn.query_row(
                    "SELECT service_tier, service_tier_multiplier FROM proxy_request_logs WHERE provider_id = ?1",
                    [provider_id],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                        ))
                    },
                )
                .map_err(|error| error.to_string())
            })
            .expect("service tier row")
        };
        // The served Ultrafast tier wins over the requested Fast tier, and the
        // provider's Ultrafast multiplier (trimmed) is what gets recorded.
        let (served_tier, served_multiplier) = tier_columns_for("provider-served");
        assert_eq!(served_tier.as_deref(), Some("ultrafast"));
        assert_eq!(served_multiplier.as_deref(), Some("6"));
        // The requested tier falls back when the upstream confirms nothing, and a
        // provider with no Fast multiplier records the neutral 1.0.
        let (requested_tier, requested_multiplier) = tier_columns_for("provider-requested");
        assert_eq!(requested_tier.as_deref(), Some("ultrafast"));
        assert_eq!(requested_multiplier.as_deref(), Some("1.0"));
        assert_eq!(tier_columns_for("provider-standard"), (None, None));

        // The list DTO and the SQLite summary fallback both carry the tier.
        let logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        let served_item = logs
            .data
            .iter()
            .find(|item| item.provider_id == "provider-served")
            .expect("served request in list");
        assert_eq!(served_item.service_tier.as_deref(), Some("ultrafast"));
        let fallback = usage_stats::request_log_detail_from_summary(&db, &served_item.trace_id)
            .unwrap()
            .unwrap();
        assert_eq!(fallback.summary.service_tier.as_deref(), Some("ultrafast"));
        assert_eq!(
            fallback.summary.service_tier_multiplier.as_deref(),
            Some("6")
        );
    }

    #[test]
    fn jsonl_detail_carries_the_same_pricing_metadata_as_the_sqlite_summary() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let started_at = Utc::now();
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.provider_id = Some("provider-tier-detail".to_string());
        response.requested_model = Some("gpt-6.3-astra".to_string());
        response.upstream_model_id = Some("gpt-6.3-astra".to_string());
        response.token_usage.input_tokens = Some(272_001);
        response.token_usage.output_tokens = Some(10);
        record_gateway_observability(
            &request_with_id(491),
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(50),
        );

        let logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        let item = logs
            .data
            .iter()
            .find(|item| item.provider_id == "provider-tier-detail")
            .expect("tiered request row");
        assert_eq!(item.pricing_tier.as_deref(), Some("272000"));

        let fallback = usage_stats::request_log_detail_from_summary(&db, &item.trace_id)
            .unwrap()
            .expect("summary fallback detail");
        assert_eq!(
            fallback.summary.pricing_model.as_deref(),
            Some("gpt-6.3-astra")
        );
        assert_eq!(fallback.summary.pricing_tier.as_deref(), Some("272000"));

        let jsonl_detail = request_log::get_request_log_detail(&paths, &item.trace_id)
            .unwrap()
            .expect("JSONL detail");
        assert_eq!(
            jsonl_detail.summary.pricing_model,
            fallback.summary.pricing_model
        );
        assert_eq!(
            jsonl_detail.summary.pricing_tier,
            fallback.summary.pricing_tier
        );
    }

    #[test]
    fn final_effort_round_trips_with_body_storage_disabled_and_metrics_only() {
        for request_log_enabled in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let paths = ProxyGatewayPaths::new(dir.path());
            let db = SqliteDbState::in_memory_for_test().unwrap();
            let settings = ProxyGatewaySettings {
                request_log_enabled,
                metrics_enabled: true,
                store_request_body: false,
                ..Default::default()
            };
            let context =
                GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
            let mut request = request_with_id(1);
            request.body = br#"{"model":"client-model","reasoning_effort":"low"}"#.to_vec();
            let response = response_with_upstream_body(
                json!({"model": "upstream-model", "reasoning": {"effort": "high"}}),
            );
            let started_at = Utc::now();
            record_gateway_observability(
                &request,
                &response,
                &context,
                started_at,
                started_at + chrono::Duration::milliseconds(1200),
            );

            let logs =
                usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                    .unwrap();
            assert_eq!(logs.total, 1);
            assert_eq!(logs.data[0].reasoning_effort.as_deref(), Some("high"));
            let trace_id = &logs.data[0].trace_id;
            let fallback = usage_stats::request_log_detail_from_summary(&db, trace_id)
                .unwrap()
                .unwrap();
            assert_eq!(fallback.summary.reasoning_effort.as_deref(), Some("high"));
            assert!(fallback.request_body.is_none());
            assert!(fallback.upstream_request_body.is_none());
            if request_log_enabled {
                let detail = request_log::get_request_log_detail(&paths, trace_id)
                    .unwrap()
                    .unwrap();
                assert_eq!(detail.summary.reasoning_effort.as_deref(), Some("high"));
                assert!(detail.request_body.is_none());
                assert!(detail.upstream_request_body.is_none());
            } else {
                assert!(usage_stats::request_log_location(&db, trace_id)
                    .unwrap()
                    .is_none());
                assert!(!paths.request_log_root().exists());
            }
        }
    }

    #[test]
    fn process_local_trace_id_contains_process_run_prefix() {
        let trace = process_local_trace_id(&request_with_id(1));

        assert!(trace.starts_with("gw-"));
        assert!(trace.ends_with("-1"));
        assert_ne!(trace, "gw-1");
    }

    #[test]
    fn skips_cli_root_probe_observability() {
        assert!(should_skip_observability("HEAD", "/anthropic"));
        assert!(should_skip_observability("GET", "/openai/v1"));
        assert!(should_skip_observability("GET", "/grok/v1"));
        assert!(should_skip_observability("HEAD", "/grok/v1"));
        assert!(should_skip_observability("HEAD", "/gemini/v1beta"));
        assert!(!should_skip_observability("POST", "/anthropic"));
        assert!(!should_skip_observability("POST", "/anthropic/v1/messages"));
    }

    #[test]
    fn skips_magpie_read_only_root_observability() {
        for method in ["GET", "HEAD"] {
            for path in ["/v1/models", "/v1/magpie/quotas", "/v1/magpie/route"] {
                assert!(
                    should_skip_observability(method, path),
                    "{method} {path} must not create a request row"
                );
            }
        }
        assert!(!should_skip_observability("POST", "/v1/models"));
        assert!(!should_skip_observability("POST", "/v1/chat/completions"));
        assert!(!should_skip_observability("GET", "/v1/chat/completions"));
        for method in ["POST", "GET", "HEAD"] {
            assert!(
                should_skip_observability(method, "/v1/magpie/notify"),
                "{method} /v1/magpie/notify must not create a request row"
            );
        }
    }

    #[test]
    fn skips_billing_route_observability() {
        for method in ["GET", "HEAD", "POST"] {
            for path in [
                "/v1/dashboard/billing/subscription",
                "/v1/dashboard/billing/usage",
                "/dashboard/billing/subscription",
                "/dashboard/billing/usage",
                "/plugin/model-router/v1/dashboard/billing/subscription",
                "/plugin/model-router/v1/dashboard/billing/usage",
            ] {
                assert!(
                    should_skip_observability(method, path),
                    "{method} {path} must not create a request row"
                );
            }
        }
    }

    fn request_with_path(id: u64, path: &str) -> DebugHttpRequest {
        DebugHttpRequest {
            id,
            method: "POST".to_string(),
            path: path.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    #[test]
    fn plugin_and_magpie_routes_are_attributed_to_the_plugin_usage_tool() {
        for path in [
            "/plugin/demo-plugin/v1/responses",
            "/plugin/model-router/v1/chat/completions",
            "/plugin/demo/v1/messages",
            "/plugin/demo/v1/embeddings",
            "/plugin/demo/v1/models",
            "/plugin/demo/v1beta/models",
            "/plugin/demo/v1",
            "/plugin/demo/v1beta",
            "/v1/responses",
            "/v1/chat/completions",
            "/v1/messages",
            "/v1/embeddings",
            "/v1/models",
            "/v1/magpie/quotas",
            "/v1/magpie/route",
        ] {
            let request = request_with_path(1, path);
            let app_type = app_type_for_request(&request, None, None);
            assert_eq!(app_type.as_deref(), Some("plugin"), "{path}");
            assert_eq!(
                app_type
                    .as_deref()
                    .and_then(usage_stats::cli_key_from_app_type),
                Some(GatewayUsageTool::Plugin),
                "{path}"
            );
        }
        // Native CLI routes keep their existing route-key attribution.
        for path in [
            "/anthropic/v1/messages",
            "/openai/v1/responses",
            "/kimi/v1/chat/completions",
        ] {
            assert_eq!(
                app_type_for_request(&request_with_path(1, path), None, None),
                None,
                "{path}"
            );
        }
    }

    #[test]
    fn caller_agent_header_overrides_plugin_attribution() {
        for (header, expected) in [
            ("codex", "codex"),
            ("  codex  ", "codex"),
            ("Codex", "codex"),
            ("agent:my-cli", "agent:my-cli"),
            ("agent%3Amy-cli", "agent:my-cli"),
            ("agent:../bad", "plugin"),
            ("agent%3A..%2Fbad", "plugin"),
            ("agent:", "plugin"),
            ("agent", "plugin"),
            ("AGENT:my-cli", "plugin"),
            ("unknown-tool", "plugin"),
            ("", "plugin"),
        ] {
            let mut request = request_with_path(1, "/plugin/demo/v1/messages");
            request.headers = vec![("X-Magpie-Caller-Agent".to_string(), header.to_string())];
            assert_eq!(
                app_type_for_request(&request, None, None).as_deref(),
                Some(expected),
                "header {header:?}"
            );
        }
        let request = request_with_path(1, "/v1/responses");
        assert_eq!(
            app_type_for_request(&request, None, None).as_deref(),
            Some("plugin")
        );
    }

    #[test]
    fn plugin_requests_record_the_plugin_app_type_and_namespaced_trace_id() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let started_at = Utc::now();

        let request = request_with_path(1, "/plugin/demo/v1/messages");
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.provider_id = Some("provider-plugin-messages".to_string());
        response.token_usage.envelope_id = Some("msg_1".to_string());
        record_gateway_observability(
            &request,
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );

        let logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        assert_eq!(logs.total, 1);
        assert_eq!(logs.data[0].app_type.as_deref(), Some("plugin"));
        assert_eq!(logs.data[0].cli_key, GatewayUsageTool::Plugin);
        assert_eq!(
            logs.data[0].trace_id,
            "SESSION:plugin:provider-plugin-messages:msg_1"
        );
        let detail = detail_for_provider(&db, &paths, "provider-plugin-messages");
        assert_eq!(detail.summary.app_type_override.as_deref(), Some("plugin"));
        assert_eq!(detail.summary.cli_key, Some(GatewayUsageTool::Plugin));
        assert_eq!(detail.summary.trace_id, logs.data[0].trace_id);

        // Native Claude keeps the bare envelope id so session rows converge.
        let native_request = request_with_path(2, "/anthropic/v1/messages");
        let mut native_response = response_with_upstream_body(json!({"ok": true}));
        native_response.provider_id = Some("provider-native-claude".to_string());
        native_response.token_usage.envelope_id = Some("msg_native".to_string());
        record_gateway_observability(
            &native_request,
            &native_response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );
        let native_logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        let native = native_logs
            .data
            .iter()
            .find(|item| item.provider_id == "provider-native-claude")
            .expect("native request row");
        assert_eq!(native.trace_id, "SESSION:msg_native");
        assert_eq!(native.cli_key, GatewayUsageTool::Claude);

        // A valid caller hint overrides both the attribution and trace namespace.
        let mut caller_request = request_with_path(3, "/plugin/demo/v1/messages");
        caller_request.headers = vec![("x-magpie-caller-agent".to_string(), "codex".to_string())];
        let mut caller_response = response_with_upstream_body(json!({"ok": true}));
        caller_response.provider_id = Some("provider-caller".to_string());
        caller_response.token_usage.envelope_id = Some("resp_caller".to_string());
        record_gateway_observability(
            &caller_request,
            &caller_response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );
        let caller_logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        let caller = caller_logs
            .data
            .iter()
            .find(|item| item.provider_id == "provider-caller")
            .expect("caller request row");
        assert_eq!(caller.app_type.as_deref(), Some("codex"));
        assert_eq!(caller.cli_key, GatewayUsageTool::Codex);
        assert_eq!(caller.trace_id, "SESSION:codex:provider-caller:resp_caller");
    }

    #[test]
    fn plugin_model_catalog_requests_record_plugin_instead_of_opencode() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let started_at = Utc::now();

        for (id, path) in [
            (1_u64, "/plugin/demo-plugin/v1/models"),
            (2_u64, "/plugin/demo-plugin/v1beta/models"),
        ] {
            let mut request = request_with_path(id, path);
            request.method = "GET".to_string();
            let mut response = response_with_upstream_body(json!({"ok": false}));
            // The plugin pipeline borrows OpenCode for probes and catalogs;
            // the persisted attribution must never inherit that key.
            response.cli_key = Some(GatewayCliKey::OpenCode);
            response.provider_id = Some("provider-catalog".to_string());
            record_gateway_observability(
                &request,
                &response,
                &context,
                started_at,
                started_at + chrono::Duration::milliseconds(10),
            );
        }

        let logs =
            usage_stats::request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
                .unwrap();
        assert_eq!(logs.total, 2);
        for entry in &logs.data {
            let path = entry.path.as_deref().unwrap_or("");
            assert_eq!(entry.app_type.as_deref(), Some("plugin"), "{path}");
            assert_eq!(entry.cli_key, GatewayUsageTool::Plugin, "{path}");
        }
        for entry in &logs.data {
            let detail = request_log::get_request_log_detail(&paths, &entry.trace_id)
                .unwrap()
                .expect("JSONL detail");
            assert_eq!(detail.summary.app_type_override.as_deref(), Some("plugin"));
            assert_eq!(detail.summary.cli_key, Some(GatewayUsageTool::Plugin));
        }
    }

    fn detail_for_provider(
        db: &SqliteDbState,
        paths: &ProxyGatewayPaths,
        provider_id: &str,
    ) -> crate::coding::proxy_gateway::types::GatewayRequestLogDetail {
        let logs = usage_stats::request_logs(db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .unwrap();
        let item = logs
            .data
            .iter()
            .find(|item| item.provider_id == provider_id)
            .unwrap_or_else(|| panic!("request for {provider_id}"));
        request_log::get_request_log_detail(paths, &item.trace_id)
            .unwrap()
            .expect("JSONL detail")
    }

    #[test]
    fn upstream_request_headers_are_redacted_and_gated_by_store_headers() {
        let headers = || {
            Some(vec![
                ("Authorization".to_string(), "Bearer secret".to_string()),
                ("X-Api-Key".to_string(), "secret".to_string()),
                ("X-Goog-Api-Key".to_string(), "secret".to_string()),
                ("Cookie".to_string(), "session=secret".to_string()),
                ("X-Custom-Token".to_string(), "secret".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
            ])
        };

        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            store_headers: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let started_at = Utc::now();
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.provider_id = Some("provider-headers".to_string());
        response.upstream_request_headers = headers();
        record_gateway_observability(
            &request_with_id(1),
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(50),
        );

        let detail = detail_for_provider(&db, &paths, "provider-headers");
        let stored = detail.upstream_request_headers.expect("upstream headers");
        assert_eq!(
            stored.get("Authorization").map(String::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(
            stored.get("X-Api-Key").map(String::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(
            stored.get("X-Goog-Api-Key").map(String::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(stored.get("Cookie").map(String::as_str), Some("[REDACTED]"));
        assert_eq!(
            stored.get("X-Custom-Token").map(String::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(
            stored.get("Content-Type").map(String::as_str),
            Some("application/json")
        );

        // `store_headers=false` must not write them even when the response
        // still carries a capture (defensive: capture is expected off too).
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            store_headers: false,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.provider_id = Some("provider-no-headers".to_string());
        response.upstream_request_headers = headers();
        record_gateway_observability(
            &request_with_id(2),
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(50),
        );
        let detail = detail_for_provider(&db, &paths, "provider-no-headers");
        assert!(detail.upstream_request_headers.is_none());
    }

    #[test]
    fn plugin_request_body_honors_storage_limits_and_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            store_request_body: true,
            log_max_body_size_kb: 1,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let started_at = Utc::now();

        // Identical bodies: the plugin copy is dropped.
        let mut same = response_with_upstream_body(json!({"ok": true}));
        same.provider_id = Some("provider-plugin-same".to_string());
        same.upstream_request_body = Some(br#"{"model":"same"}"#.to_vec());
        same.plugin_request_body = Some(br#"{"model":"same"}"#.to_vec());
        same.plugin_request_body_bytes = br#"{"model":"same"}"#.len() as u64;
        record_gateway_observability(
            &request_with_id(1),
            &same,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );
        assert!(detail_for_provider(&db, &paths, "provider-plugin-same")
            .plugin_request_body
            .is_none());

        // Different body: stored and truncated at the configured limit.
        let large_plugin_body = vec![b'x'; 3000];
        let mut different = response_with_upstream_body(json!({"ok": true}));
        different.provider_id = Some("provider-plugin-different".to_string());
        different.upstream_request_body = Some(br#"{"model":"gateway"}"#.to_vec());
        different.plugin_request_body = Some(large_plugin_body.clone());
        different.plugin_request_body_bytes = large_plugin_body.len() as u64;
        record_gateway_observability(
            &request_with_id(2),
            &different,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );
        let detail = detail_for_provider(&db, &paths, "provider-plugin-different");
        let stored = detail.plugin_request_body.expect("plugin body");
        assert!(stored.contains("[truncated: stored 1024 of 3000 bytes]"));
        assert_eq!(
            stored.len(),
            1024 + "\n[truncated: stored 1024 of 3000 bytes]".len()
        );

        // Body storage off: nothing is written.
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            store_request_body: false,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.provider_id = Some("provider-plugin-off".to_string());
        response.plugin_request_body = Some(large_plugin_body.clone());
        response.plugin_request_body_bytes = large_plugin_body.len() as u64;
        record_gateway_observability(
            &request_with_id(3),
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );
        assert!(detail_for_provider(&db, &paths, "provider-plugin-off")
            .plugin_request_body
            .is_none());
    }

    #[test]
    fn plugin_capture_truncation_is_marked_even_below_the_log_limit() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        // The log limit is 512 KiB, larger than the host's 256 KiB capture cap.
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            store_request_body: true,
            log_max_body_size_kb: 512,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let started_at = Utc::now();

        let captured = vec![b'x'; 256 * 1024];
        let original_len = 300 * 1024;
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.provider_id = Some("provider-plugin-capture-truncated".to_string());
        response.plugin_request_body = Some(captured);
        response.plugin_request_body_bytes = original_len;
        response.plugin_request_body_truncated = true;
        record_gateway_observability(
            &request_with_id(1),
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );

        let stored = detail_for_provider(&db, &paths, "provider-plugin-capture-truncated")
            .plugin_request_body
            .expect("plugin body");
        assert!(stored.contains("[truncated: stored 262144 of 307200 bytes]"));
    }

    #[test]
    fn middleware_rewrites_reach_the_detail() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let started_at = Utc::now();

        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.provider_id = Some("provider-middleware".to_string());
        response.observations.merge_middleware_rewrites(
            &["request-rewrite".to_string()],
            &["provider-rewrite".to_string()],
            &["event-rewrite".to_string()],
        );
        record_gateway_observability(
            &request_with_id(1),
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );

        let detail = detail_for_provider(&db, &paths, "provider-middleware");
        let kinds: Vec<&str> = detail
            .rewrites
            .iter()
            .map(|rewrite| rewrite.kind.as_str())
            .collect();
        assert!(kinds.contains(&"plugin_middleware_request"));
        assert!(kinds.contains(&"plugin_middleware_provider"));
        assert!(kinds.contains(&"plugin_middleware_response"));
        assert_eq!(detail.rewrites.len(), 3);
    }

    #[test]
    fn middleware_usage_row_marks_rejections_and_names_the_plugin_account() {
        let mut response = json_response(
            403,
            "Forbidden",
            json!({"error": "blocked"}),
            "anthropic",
            None,
            "rejected",
        );
        response.cli_key = Some(GatewayCliKey::Claude);
        response.provider_id = Some("plugin-provider".to_string());
        response.plugin_account = Some("demo#2".to_string());
        response.error_category = Some("middleware_rejected".to_string());
        let usage = TokenUsage {
            input_tokens: Some(12),
            output_tokens: Some(3),
            ..TokenUsage::default()
        };
        let row = middleware_usage_row(
            &response,
            &usage,
            42,
            "/v1/messages",
            false,
            Some(0.25),
            None,
        );
        assert_eq!(row["rejected"], true);
        assert_eq!(row["providerAccount"], "demo#2");
        assert_eq!(row["input"], 12);
        assert_eq!(row["output"], 3);
        // `TokenUsage` has no reasoning counter, so the row reports a real 0.
        assert_eq!(row["reasoning"], 0);
        assert_eq!(row["cost"], 0.25);

        // A successful request is not rejected and keeps the empty account.
        let mut ok = response;
        ok.error_category = None;
        ok.plugin_account = None;
        let row = middleware_usage_row(&ok, &usage, 10, "/v1/messages", true, None, None);
        assert_eq!(row["rejected"], false);
        assert_eq!(row["providerAccount"], "");
        assert!(row["cost"].is_null());
    }

    #[test]
    fn middleware_usage_row_uses_effective_app_type_for_plugin_magpie_and_native_routes() {
        let usage = TokenUsage {
            input_tokens: Some(10),
            output_tokens: Some(2),
            ..TokenUsage::default()
        };

        // `/plugin/*` and Magpie root traffic borrow a native pipeline CLI key;
        // `onUsage` must see the resolved attribution instead.
        for (path, header, borrowed, expected) in [
            (
                "/plugin/demo/v1/responses",
                None,
                GatewayCliKey::Claude,
                "plugin",
            ),
            ("/v1/chat/completions", None, GatewayCliKey::Grok, "plugin"),
            (
                "/v1/chat/completions",
                Some("codex"),
                GatewayCliKey::Grok,
                "codex",
            ),
            (
                "/plugin/demo/v1/responses",
                Some("agent:my-cli"),
                GatewayCliKey::Kimi,
                "agent:my-cli",
            ),
        ] {
            let mut request = request_with_path(1, path);
            if let Some(header) = header {
                request.headers = vec![("x-magpie-caller-agent".to_string(), header.to_string())];
            }
            let mut response = response_with_upstream_body(json!({"ok": true}));
            response.cli_key = Some(borrowed);
            let app_type = app_type_for_request(&request, None, None);
            assert!(app_type.is_some(), "{path}");
            let effective = app_type
                .as_deref()
                .or_else(|| response.cli_key.map(|key| key.as_str()));
            let row = middleware_usage_row(&response, &usage, 12, path, true, None, effective);
            assert_eq!(row["agent"], expected, "{path} {header:?}");
            assert_eq!(row["cliKey"], expected, "{path} {header:?}");
        }

        // Native CLI routes have no override and keep the route's own CLI key.
        let request = request_with_path(2, "/anthropic/v1/messages");
        let mut response = response_with_upstream_body(json!({"ok": true}));
        response.cli_key = Some(GatewayCliKey::Claude);
        let app_type = app_type_for_request(&request, None, None);
        assert!(app_type.is_none());
        let effective = app_type
            .as_deref()
            .or_else(|| response.cli_key.map(|key| key.as_str()));
        let row = middleware_usage_row(
            &response,
            &usage,
            12,
            "/anthropic/v1/messages",
            true,
            None,
            effective,
        );
        assert_eq!(row["agent"], "claude");
        assert_eq!(row["cliKey"], "claude");

        // When neither an override nor a borrowed key exists the fields stay empty.
        response.cli_key = None;
        let row = middleware_usage_row(
            &response,
            &usage,
            12,
            "/anthropic/v1/messages",
            true,
            None,
            None,
        );
        assert_eq!(row["agent"], "");
        assert!(row["cliKey"].is_null());
    }

    #[test]
    fn empty_get_model_list_does_not_mark_privacy_failed() {
        use crate::coding::proxy_gateway::privacy::{CompiledPolicy, PrivacySettings};

        let dir = tempfile::tempdir().unwrap();
        let paths = ProxyGatewayPaths::new(dir.path());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            store_request_body: true,
            store_response_body: true,
            store_headers: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths.clone()));
        let mut privacy_settings = PrivacySettings {
            enabled: true,
            ..Default::default()
        };
        privacy_settings.rules.builtins.push("email".into());
        context
            .privacy
            .publish(CompiledPolicy::compile(&privacy_settings).unwrap());
        let started_at = Utc::now();

        // Model discovery is a GET with no body: privacy is enabled globally,
        // but there is nothing to map and no request mapping is expected.
        let mut request = request_with_id(92);
        request.method = "GET".to_string();
        request.path = "/openai/v1/models".to_string();
        request.headers = vec![("authorization".into(), "Bearer test".into())];
        assert!(request.body.is_empty());
        assert!(request_skips_privacy(&request));

        let mut response = response_with_upstream_body(json!({"data": [{"id": "gpt-test"}]}));
        response.provider_id = Some("provider-models".to_string());
        response.body = br#"{"data":[{"id":"gpt-test"}]}"#.to_vec();
        response.response_body_bytes = response.body.len() as u64;
        assert!(response.privacy.is_none());

        record_gateway_observability(
            &request,
            &response,
            &context,
            started_at,
            started_at + chrono::Duration::milliseconds(20),
        );

        let detail = detail_for_provider(&db, &paths, "provider-models");
        assert!(
            detail.privacy.is_none(),
            "a body-less GET must not be reported as a failed privacy turn"
        );
        assert_eq!(detail.request_body.as_deref(), Some(""));
        assert!(detail.request_headers.is_some());
        assert_eq!(
            detail.response_body.as_deref(),
            Some(r#"{"data":[{"id":"gpt-test"}]}"#)
        );
    }

    #[test]
    fn shared_takeover_scope_attributes_both_siblings_to_the_usage_group() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("app-data");
        let paths = ProxyGatewayPaths::new(app_data.clone());
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, app_data);

        // The built-ins materialise on the first discovery; the shared-scope
        // manifest is what observability reads for `usageGroup`.
        let discovery = crate::plugins::agent_rt::discovery_for_manager(&manager).unwrap();
        assert!(discovery
            .agents
            .iter()
            .any(|agent| agent.id == "antigravity_app"));
        assert!(discovery
            .agents
            .iter()
            .any(|agent| agent.id == "antigravity_cli"));

        let manifest = crate::coding::proxy_gateway::cli_proxy::agent::AgentProxyManifest {
            schema_version: 1,
            managed_by: "ai-toolbox-agent-cli".to_string(),
            agent_id: "antigravity_cli".to_string(),
            agent_name: "Antigravity CLI".to_string(),
            enabled: true,
            base_origin: "http://127.0.0.1:3425".to_string(),
            model: "m".to_string(),
            usage_group: Some("antigravity".to_string()),
            supports_failover: false,
            takeover_scope: Some("antigravity".to_string()),
            provider_scope: Some("agent:antigravity".to_string()),
            direct: false,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            files: Vec::new(),
        };
        let scope_dir = paths.agent_cli_dir("antigravity");
        std::fs::create_dir_all(&scope_dir).unwrap();
        std::fs::write(
            scope_dir.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        for target in [
            "/agent/antigravity_app/v1/chat/completions",
            "/agent/antigravity_cli/v1/chat/completions",
        ] {
            assert_eq!(
                agent_app_type_from_path(target, Some(&paths), Some(&manager)),
                Some("antigravity".to_string()),
                "{target} must use the shared usage group"
            );
        }
    }

    #[test]
    fn final_effort_prefers_latest_configuration_update_effort() {
        let mut response = response_with_upstream_body(json!({
            "reasoning": {"effort": "medium"},
            "input": [
                {"type": "configuration_update", "reasoning": {"effort": "high"}},
                {"type": "configuration_update", "reasoning": {"effort": " Low "}},
                {"type": "configuration_update", "reasoning": {"effort": "  "}}
            ]
        }));
        response.source_protocol = Some(AiProtocol::OpenAiResponses);
        response.target_protocol = Some(AiProtocol::OpenAiResponses);
        assert_eq!(
            final_upstream_reasoning_effort(&response).as_deref(),
            Some("low")
        );

        // Codex's wire spelling `disabled` is displayed as `persistent`.
        response.upstream_request_body = Some(
            serde_json::to_vec(&json!({
                "reasoning": {"effort": "medium"},
                "input": [
                    {"type": "configuration_update", "reasoning": {"effort": "disabled"}}
                ]
            }))
            .unwrap(),
        );
        assert_eq!(
            final_upstream_reasoning_effort(&response).as_deref(),
            Some("persistent")
        );

        // Empty updates fall back to the top-level effort; no update keeps the
        // existing top-level behavior.
        response.upstream_request_body = Some(
            serde_json::to_vec(&json!({
                "reasoning": {"effort": "medium"},
                "input": [
                    {"type": "configuration_update", "reasoning": {"effort": " "}}
                ]
            }))
            .unwrap(),
        );
        assert_eq!(
            final_upstream_reasoning_effort(&response).as_deref(),
            Some("medium")
        );

        // The configuration_update path applies only to the Responses wire.
        response.upstream_request_body = Some(
            serde_json::to_vec(&json!({
                "reasoning_effort": "low",
                "input": [
                    {"type": "configuration_update", "reasoning": {"effort": "high"}}
                ]
            }))
            .unwrap(),
        );
        response.target_protocol = Some(AiProtocol::OpenAiChat);
        assert_eq!(
            final_upstream_reasoning_effort(&response).as_deref(),
            Some("low")
        );
    }
}
