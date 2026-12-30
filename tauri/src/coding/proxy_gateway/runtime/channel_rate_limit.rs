//! Gateway integration helpers for the channel rate limit runtime.
//!
//! Admission always takes the concurrency slot first and the request/token
//! windows second. A local rejection is rendered as a synthetic HTTP 429 with
//! `Retry-After` and a stable `error_code`; callers must treat it as a local
//! routing event (fail over / skip) rather than an upstream failure.
//!
//! Each request may carry up to two layered buckets: the channel default layer
//! and the matched per-model rule. Channel-scoped layers are admitted once per
//! request, while per-credential layers are re-admitted when a plugin account
//! or custom-channel API key rotates.

use std::collections::HashSet;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};

use futures_util::Stream;
use serde_json::{json, Value};

use super::compat::claude_safeguards;
use super::http_io::{json_response, DebugBodyStream, DebugHttpRequest, DebugHttpResponse};
use super::routes::GatewayRoute;
use super::upstream::GatewayRequestOptions;
use super::GatewayRuntimeContext;
use crate::db::SqliteDbState;
use crate::plugins::api_keys::runtime::{ApiKeyQuotaRejection, AuthenticatedApiKey};
use crate::plugins::channel_rate_limit::{
    account_subject_key, credential_subject_key, ChannelConcurrencyPermits,
    ChannelRateLimitConfig, ChannelRateLimitEvaluation, ChannelRateLimitRuntime,
    RateLimitDimension, RateLimitRejection, RateLimitRuleLimits, RateLimitScope,
    ResolvedRateLimitLayer, SubjectRateLimitEvaluation, CHANNEL_SUBJECT_KEY,
};
use crate::plugins::custom_channels;
use crate::plugins::gateway_bridge::{self, PluginAccountStrategy};

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---- request exemptions -----------------------------------------------------

/// Whether a gateway request participates in channel rate limiting.
///
/// Connectivity tests (`provider_override_id` / `disable_health_mutation`),
/// internal Claude safeguard calls, read-only methods, `/models` listing and
/// Anthropic `/count_tokens` probes are exempt.
pub(super) fn gateway_request_rate_limit_enabled(
    request: &DebugHttpRequest,
    provider_override_present: bool,
    disable_health_mutation: bool,
) -> bool {
    if provider_override_present
        || disable_health_mutation
        || claude_safeguards::is_internal_safeguard_request(request)
    {
        return false;
    }
    if matches!(
        request.method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS"
    ) {
        return false;
    }
    let path = request.path.split('?').next().unwrap_or_default();
    if path.ends_with("/count_tokens") || path.ends_with("/models") {
        return false;
    }
    true
}

pub(super) fn request_is_rate_limit_exempt(
    request: &DebugHttpRequest,
    options: &GatewayRequestOptions,
) -> bool {
    !gateway_request_rate_limit_enabled(
        request,
        options.provider_override_id.is_some(),
        options.disable_health_mutation,
    )
}

// ---- configuration lookups --------------------------------------------------

pub(super) fn provider_rate_limit_config(
    limiter: &ChannelRateLimitRuntime,
    db: &SqliteDbState,
    provider_id: &str,
) -> Option<ChannelRateLimitConfig> {
    limiter
        .get_cached_channel_config(db, provider_id)
        .filter(ChannelRateLimitConfig::is_active)
}

/// Collect the model aliases a request touches (upstream id, target id,
/// requested id) into a deduplicated, order-preserving list.
pub(super) fn rate_limit_candidate_models(models: &[&str]) -> Vec<String> {
    let mut candidates = Vec::new();
    for model in models {
        push_rate_limit_candidate_model(&mut candidates, model);
    }
    candidates
}

/// Add one alias to a candidate list when it is non-empty and not present yet
/// (case-insensitive).
pub(super) fn push_rate_limit_candidate_model(candidates: &mut Vec<String>, model: &str) {
    let trimmed = model.trim();
    if trimmed.is_empty()
        || candidates
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        return;
    }
    candidates.push(trimmed.to_string());
}

fn candidate_model_refs(candidates: &[String]) -> Vec<&str> {
    candidates.iter().map(String::as_str).collect()
}

fn layer_refs(layers: &[ResolvedRateLimitLayer]) -> Vec<(&str, &RateLimitRuleLimits)> {
    layers
        .iter()
        .map(|layer| (layer.subject_key.as_str(), &layer.limits))
        .collect()
}

/// Evaluate a plugin provider or custom channel for model-router ordering.
/// `candidate_models` carries every model alias involved in the request so the
/// matched per-model rule (if any) is layered on top of the channel default.
/// Returns `None` when the channel has no active rate limit configuration.
pub(super) fn evaluate_channel_rate_limit(
    context: &GatewayRuntimeContext,
    db: &SqliteDbState,
    provider_id: &str,
    candidate_models: &[&str],
) -> Option<ChannelRateLimitEvaluation> {
    let manager = context.plugin_manager.as_ref()?;
    let limiter = manager.rate_limiter();
    if !limiter.has_any_active_config(db) {
        return None;
    }
    let config = limiter.get_cached_channel_config(db, provider_id)?;
    if custom_channels::is_custom_provider(provider_id, None) {
        let mut candidates = rate_limit_candidate_models(candidate_models);
        let needs_record = config.needs_credential_subjects() || !config.model_rules.is_empty();
        let record = if needs_record {
            match custom_channels::get_custom_channel_record(db, provider_id) {
                Ok(Some(record)) => Some(record),
                _ => return None,
            }
        } else {
            None
        };
        let subjects: Vec<String> = match record.as_ref() {
            Some(record) if config.needs_credential_subjects() => {
                let keys = record.active_api_keys();
                if keys.is_empty() {
                    vec![credential_subject_key(&record.api_key)]
                } else {
                    keys.iter()
                        .map(|key| credential_subject_key(key))
                        .collect()
                }
            }
            _ => Vec::new(),
        };
        // A custom channel maps public model ids to vendor `api_id`s. Include
        // both sides of the matching mapping so a rule configured on either
        // alias applies during route pre-evaluation too.
        if let Some(record) = record.as_ref().filter(|_| !config.model_rules.is_empty()) {
            for model in &record.models {
                let id = model.id.trim();
                let api_id = model.api_id.trim();
                let matched = candidates.iter().any(|candidate| {
                    (!id.is_empty() && candidate.eq_ignore_ascii_case(id))
                        || (!api_id.is_empty() && candidate.eq_ignore_ascii_case(api_id))
                });
                if matched {
                    push_rate_limit_candidate_model(&mut candidates, id);
                    push_rate_limit_candidate_model(&mut candidates, api_id);
                }
            }
        }
        let candidate_refs = candidate_model_refs(&candidates);
        return Some(limiter.evaluate_channel_for_models(
            provider_id,
            &config,
            &subjects,
            &candidate_refs,
        ));
    }
    let mut candidates = rate_limit_candidate_models(candidate_models);
    if !config.model_rules.is_empty() {
        // Map a plugin model's public id to the vendor `apiId` declared on the
        // cached provider listing (pure memory; never starts the Bun host) so a
        // model rule configured on either spelling applies during pre-eval.
        for row in manager.gateway().cached_provider_rows() {
            if row.id.trim() != provider_id.trim() {
                continue;
            }
            for model in &row.models {
                let id = model.id.trim();
                let api_id = model.api_id.trim();
                let matched = candidates.iter().any(|candidate| {
                    (!id.is_empty() && candidate.eq_ignore_ascii_case(id))
                        || (!api_id.is_empty() && candidate.eq_ignore_ascii_case(api_id))
                });
                if matched {
                    push_rate_limit_candidate_model(&mut candidates, id);
                    push_rate_limit_candidate_model(&mut candidates, api_id);
                }
            }
        }
    }
    let subjects: Vec<String> = if config.needs_credential_subjects() {
        let accounts = gateway_bridge::enabled_accounts(manager, provider_id).unwrap_or_default();
        if accounts.is_empty() {
            vec![account_subject_key(provider_id)]
        } else {
            accounts
                .iter()
                .map(|account| account_subject_key(account))
                .collect()
        }
    } else {
        Vec::new()
    };
    let candidate_refs = candidate_model_refs(&candidates);
    Some(limiter.evaluate_channel_for_models(
        provider_id,
        &config,
        &subjects,
        &candidate_refs,
    ))
}

// ---- rejection helpers ------------------------------------------------------

fn fallback_rate_limit_rejection() -> RateLimitRejection {
    RateLimitRejection {
        dimension: RateLimitDimension::Rpm,
        limit: 0,
        current: 0,
        retry_after_secs: 1,
        message: "Channel rate limit exhausted".to_string(),
    }
}

pub(super) fn update_best_rejection(
    best: &mut Option<RateLimitRejection>,
    candidate: &RateLimitRejection,
) {
    if best
        .as_ref()
        .is_none_or(|current| candidate.retry_after_secs < current.retry_after_secs)
    {
        *best = Some(candidate.clone());
    }
}

fn local_rate_limit_body(rejection: &RateLimitRejection) -> Value {
    json!({
        "error": {
            "message": rejection.message,
            "type": "rate_limit_error",
            "code": rejection.error_code(),
        }
    })
}

/// Build the synthetic local 429 response for a channel rate limit rejection.
pub(super) fn local_rate_limit_response(
    route: &GatewayRoute,
    rejection: &RateLimitRejection,
    provider_id: Option<&str>,
    provider_name: Option<&str>,
) -> DebugHttpResponse {
    let mut response = json_response(
        429,
        "Too Many Requests",
        local_rate_limit_body(rejection),
        route.route_name,
        None,
        &rejection.message,
    );
    response.headers.push((
        "Retry-After".to_string(),
        rejection.retry_after_secs.to_string(),
    ));
    response.cli_key = Some(route.cli_key);
    response.provider_id = provider_id.map(str::to_string);
    response.provider_name = provider_name.map(str::to_string);
    response.error_category = Some(rejection.error_code().to_string());
    response.rate_limit_rejection = Some(rejection.clone());
    response
}

/// Rewrite an existing local rate-limit response so its `Retry-After` and
/// error code reflect the shortest rejection across every skipped target.
pub(super) fn apply_local_rate_limit_rejection(
    response: &mut DebugHttpResponse,
    rejection: &RateLimitRejection,
) {
    let body = serde_json::to_vec(&local_rate_limit_body(rejection)).unwrap_or_default();
    response.status_code = 429;
    response.status_text = "Too Many Requests".to_string();
    response.headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("retry-after")
            && !name.eq_ignore_ascii_case("content-length")
            && !name.eq_ignore_ascii_case("content-type")
    });
    response
        .headers
        .push(("Content-Type".to_string(), "application/json".to_string()));
    response.headers.push((
        "Retry-After".to_string(),
        rejection.retry_after_secs.to_string(),
    ));
    response.body = body;
    response.response_body_bytes = response.body.len() as u64;
    response.error_category = Some(rejection.error_code().to_string());
    response.note = rejection.message.clone();
    response.rate_limit_rejection = Some(rejection.clone());
}

/// Stable error code for an API key rate-limit rejection, keyed by dimension.
fn api_key_rate_limit_error_code(dimension: RateLimitDimension) -> &'static str {
    match dimension {
        RateLimitDimension::Rpm => "api_key_rpm_exhausted",
        RateLimitDimension::Rph => "api_key_rph_exhausted",
        RateLimitDimension::Rpd => "api_key_rpd_exhausted",
        RateLimitDimension::Tpm => "api_key_tpm_exhausted",
        RateLimitDimension::ConcurrencyQueueFull => "api_key_concurrency_queue_full",
        RateLimitDimension::ConcurrencyQueueTimeout => "api_key_concurrency_queue_timeout",
    }
}

fn api_key_rate_limit_message(rejection: &RateLimitRejection) -> String {
    rejection
        .message
        .strip_prefix("Channel ")
        .map(|rest| format!("API key {rest}"))
        .unwrap_or_else(|| rejection.message.clone())
}

/// Build the synthetic local 429 response for an API key all-time quota
/// rejection. Total quota exhaustion does not recover on its own, so no
/// `Retry-After` header is attached.
pub(super) fn api_key_quota_rejection_response(
    route: &GatewayRoute,
    rejection: &ApiKeyQuotaRejection,
) -> DebugHttpResponse {
    let message = rejection.message();
    let mut response = json_response(
        429,
        "Too Many Requests",
        json!({
            "error": {
                "message": message.clone(),
                "type": "insufficient_quota",
                "code": rejection.error_code(),
            }
        }),
        route.route_name,
        None,
        &message,
    );
    response.cli_key = Some(route.cli_key);
    response.error_category = Some(rejection.error_code().to_string());
    response.auth_outcome = Some("rejected_quota".to_string());
    response
}

/// Build the synthetic local 429 response for an API key rate-limit rejection.
pub(super) fn api_key_rate_limit_response(
    route: &GatewayRoute,
    rejection: &RateLimitRejection,
) -> DebugHttpResponse {
    let code = api_key_rate_limit_error_code(rejection.dimension);
    let message = api_key_rate_limit_message(rejection);
    let mut response = json_response(
        429,
        "Too Many Requests",
        json!({
            "error": {
                "message": message.clone(),
                "type": "rate_limit_error",
                "code": code,
            }
        }),
        route.route_name,
        None,
        &message,
    );
    response.headers.push((
        "Retry-After".to_string(),
        rejection.retry_after_secs.to_string(),
    ));
    response.cli_key = Some(route.cli_key);
    response.error_category = Some(code.to_string());
    response.rate_limit_rejection = Some(rejection.clone());
    response.auth_outcome = Some("rejected_quota".to_string());
    response
}

// ---- lease / TPM recorder ---------------------------------------------------

#[derive(Clone)]
pub(super) struct RateLimitTokenRecorder {
    limiter: Arc<ChannelRateLimitRuntime>,
    channel_id: String,
    /// Only layers whose matched limits configure a non-zero TPM write back
    /// token usage. When empty, a completed request does zero work and never
    /// creates `tpm_events` entries.
    subject_keys: Vec<String>,
}

impl RateLimitTokenRecorder {
    pub(super) fn record_tokens(&self, total_tokens: u64) {
        if self.subject_keys.is_empty() {
            return;
        }
        for subject_key in &self.subject_keys {
            self.limiter
                .record_tokens(&self.channel_id, subject_key, total_tokens);
        }
    }
}

/// Concurrency permits plus the subject identities used for TPM write-back.
/// Permits are split by layer kind so a credential rotation can release only
/// the per-credential slots while keeping channel-scoped ones held.
pub(super) struct ChannelRateLimitLease {
    recorder: RateLimitTokenRecorder,
    channel_subject_keys: Vec<String>,
    channel_tpm_subject_keys: Vec<String>,
    channel_permits: ChannelConcurrencyPermits,
    _credential_permits: ChannelConcurrencyPermits,
}

impl ChannelRateLimitLease {
    fn new(
        limiter: Arc<ChannelRateLimitRuntime>,
        channel_id: String,
        channel_subject_keys: Vec<String>,
        channel_tpm_subject_keys: Vec<String>,
        credential_tpm_subject_keys: Vec<String>,
        channel_permits: ChannelConcurrencyPermits,
        credential_permits: ChannelConcurrencyPermits,
    ) -> Self {
        let mut subject_keys = Vec::with_capacity(
            channel_tpm_subject_keys.len() + credential_tpm_subject_keys.len(),
        );
        for subject_key in channel_tpm_subject_keys
            .iter()
            .chain(credential_tpm_subject_keys.iter())
        {
            if !subject_keys.contains(subject_key) {
                subject_keys.push(subject_key.clone());
            }
        }
        Self {
            recorder: RateLimitTokenRecorder {
                limiter,
                channel_id,
                subject_keys,
            },
            channel_subject_keys,
            channel_tpm_subject_keys,
            channel_permits,
            _credential_permits: credential_permits,
        }
    }

    fn recorder(&self) -> RateLimitTokenRecorder {
        self.recorder.clone()
    }

    /// Take the channel-scoped part out of a lease while the credential-scoped
    /// part is dropped (releasing its permits).
    fn into_channel_scoped(self) -> (Vec<String>, Vec<String>, ChannelConcurrencyPermits) {
        (
            self.channel_subject_keys,
            self.channel_tpm_subject_keys,
            self.channel_permits,
        )
    }
}

struct LeaseBoundStream {
    inner: DebugBodyStream,
    lease: Option<ChannelRateLimitLease>,
}

impl Stream for LeaseBoundStream {
    type Item = Result<Vec<u8>, String>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let poll = this.inner.as_mut().poll_next(cx);
        if matches!(poll, Poll::Ready(None) | Poll::Ready(Some(Err(_)))) {
            this.lease.take();
        }
        poll
    }
}

/// Bind the lease to the response: streaming bodies keep the permit inside
/// the stream wrapper until the stream ends or is dropped, while buffered
/// responses hold it on the response until the request completes.
pub(super) fn attach_rate_limit_lease(
    response: &mut DebugHttpResponse,
    lease: Option<ChannelRateLimitLease>,
) {
    let Some(lease) = lease else {
        return;
    };
    response.rate_limit_recorder = Some(lease.recorder());
    if let Some(body_stream) = response.body_stream.take() {
        response.body_stream = Some(Box::pin(LeaseBoundStream {
            inner: body_stream,
            lease: Some(lease),
        }));
    } else {
        response.rate_limit_lease = Some(lease);
        record_response_rate_limit_tokens(response);
    }
}

/// Total tokens carried by a response, merging privacy usage when present.
fn response_total_tokens(response: &DebugHttpResponse) -> Option<u64> {
    let mut usage = response.token_usage.clone();
    if let Some(privacy) = response.privacy.as_ref() {
        usage.merge_max(privacy.usage());
    }
    usage.total_tokens()
}

/// Write back API key TPM usage once the response usage is known.
pub(super) fn record_api_key_rate_limit_tokens(response: &DebugHttpResponse) {
    let Some(recorder) = response.api_key_rate_limit_recorder.as_deref() else {
        return;
    };
    if let Some(total_tokens) = response_total_tokens(response) {
        recorder.record_tokens(total_tokens);
    }
}

/// Write back TPM usage once the response usage is known. The downstream
/// channel recorder and the API key recorder each receive the same total so a
/// streamed response feeds both limiters when it ends.
pub(super) fn record_response_rate_limit_tokens(response: &DebugHttpResponse) {
    if response.rate_limit_recorder.is_none() && response.api_key_rate_limit_recorder.is_none() {
        return;
    }
    let Some(total_tokens) = response_total_tokens(response) else {
        return;
    };
    if let Some(recorder) = response.rate_limit_recorder.as_ref() {
        recorder.record_tokens(total_tokens);
    }
    if let Some(recorder) = response.api_key_rate_limit_recorder.as_deref() {
        recorder.record_tokens(total_tokens);
    }
}

/// Admit one API-key-authenticated request against the key's own rate limit
/// bucket. Returns `Ok(None)` when the key has no active rate limit so the hot
/// path pays zero limiter work.
pub(super) async fn admit_api_key_rate_limit(
    limiter: &Arc<ChannelRateLimitRuntime>,
    key: &AuthenticatedApiKey,
) -> Result<Option<ChannelRateLimitLease>, RateLimitRejection> {
    let Some(config) = key
        .rate_limit
        .as_ref()
        .filter(|config| config.is_active())
    else {
        return Ok(None);
    };
    let limits = config.to_channel_rate_limit_config().limits();
    let permits = limiter
        .acquire_concurrency_layers(&key.id, &[(CHANNEL_SUBJECT_KEY, &limits)])
        .await?;
    if let Err(rejection) =
        limiter.try_acquire_rate_layers(&key.id, &[(CHANNEL_SUBJECT_KEY, &limits)])
    {
        drop(permits);
        return Err(rejection);
    }
    let tpm_subject_keys = if limits.tpm.is_some_and(|limit| limit > 0) {
        vec![CHANNEL_SUBJECT_KEY.to_string()]
    } else {
        Vec::new()
    };
    Ok(Some(ChannelRateLimitLease::new(
        Arc::clone(limiter),
        key.id.clone(),
        vec![CHANNEL_SUBJECT_KEY.to_string()],
        tpm_subject_keys,
        Vec::new(),
        permits,
        ChannelConcurrencyPermits::default(),
    )))
}

/// Bind an API key rate-limit lease to the response without disturbing a
/// downstream channel lease: streaming bodies get an outer wrapper so both
/// leases release layer by layer, buffered responses hold the lease on the
/// response and write back API key TPM immediately.
pub(super) fn attach_api_key_rate_limit_lease(
    response: &mut DebugHttpResponse,
    lease: Option<ChannelRateLimitLease>,
) {
    let Some(lease) = lease else {
        return;
    };
    response.api_key_rate_limit_recorder = Some(Box::new(lease.recorder()));
    if let Some(body_stream) = response.body_stream.take() {
        response.body_stream = Some(Box::pin(LeaseBoundStream {
            inner: body_stream,
            lease: Some(lease),
        }));
    } else {
        response.api_key_rate_limit_lease = Some(Box::new(lease));
        record_api_key_rate_limit_tokens(response);
    }
}

// ---- shared layered admission ----------------------------------------------

#[derive(Default)]
struct AdmissionState {
    channel_scoped_admitted: bool,
    admitted_credential: Option<String>,
}

/// Shared layered admission logic for plugin accounts and custom-channel keys.
///
/// Each request resolves up to two layers (channel default + matched model
/// rule). Channel-scoped layers are admitted once and stay held across
/// credential rotations; per-credential layers are re-admitted whenever the
/// credential changes, releasing the previous credential's permits first.
struct RateLimitAdmissionCore {
    limiter: Arc<ChannelRateLimitRuntime>,
    channel_id: String,
    config: ChannelRateLimitConfig,
    candidate_models: Vec<String>,
    lease_slot: Arc<Mutex<Option<ChannelRateLimitLease>>>,
    state: Mutex<AdmissionState>,
}

impl RateLimitAdmissionCore {
    fn new(
        limiter: Arc<ChannelRateLimitRuntime>,
        channel_id: String,
        config: ChannelRateLimitConfig,
        candidate_models: Vec<String>,
        lease_slot: Arc<Mutex<Option<ChannelRateLimitLease>>>,
    ) -> Self {
        Self {
            limiter,
            channel_id,
            config,
            candidate_models,
            lease_slot,
            state: Mutex::new(AdmissionState::default()),
        }
    }

    fn effective_has_per_credential(&self) -> bool {
        let candidates = candidate_model_refs(&self.candidate_models);
        self.config.has_per_credential_limits(&candidates)
    }

    fn resolved_layers(&self, credential_subject_key: &str) -> Vec<ResolvedRateLimitLayer> {
        let candidates = candidate_model_refs(&self.candidate_models);
        self.config
            .resolve_layers(&candidates, credential_subject_key)
    }

    fn evaluate_credential(&self, credential_subject_key: &str) -> SubjectRateLimitEvaluation {
        let resolved = self.resolved_layers(credential_subject_key);
        if resolved.is_empty() {
            return SubjectRateLimitEvaluation::default();
        }
        let refs = layer_refs(&resolved);
        self.limiter
            .evaluate_credential_layers(&self.channel_id, &refs)
    }

    /// Release the current credential's lease while keeping channel-scoped
    /// permits and counters held.
    fn release_credential_lease(&self) {
        let mut slot = lock_mutex(&self.lease_slot);
        if let Some(lease) = slot.take() {
            let (subject_keys, tpm_subject_keys, channel_permits) = lease.into_channel_scoped();
            if !subject_keys.is_empty()
                || !tpm_subject_keys.is_empty()
                || !channel_permits.is_empty()
            {
                *slot = Some(ChannelRateLimitLease::new(
                    Arc::clone(&self.limiter),
                    self.channel_id.clone(),
                    subject_keys,
                    tpm_subject_keys,
                    Vec::new(),
                    channel_permits,
                    ChannelConcurrencyPermits::default(),
                ));
            }
        }
        lock_mutex(&self.state).admitted_credential = None;
    }

    fn restore_channel_lease(
        &self,
        subject_keys: Vec<String>,
        tpm_subject_keys: Vec<String>,
        channel_permits: ChannelConcurrencyPermits,
    ) {
        if subject_keys.is_empty() && tpm_subject_keys.is_empty() && channel_permits.is_empty() {
            return;
        }
        *lock_mutex(&self.lease_slot) = Some(ChannelRateLimitLease::new(
            Arc::clone(&self.limiter),
            self.channel_id.clone(),
            subject_keys,
            tpm_subject_keys,
            Vec::new(),
            channel_permits,
            ChannelConcurrencyPermits::default(),
        ));
    }

    #[allow(clippy::too_many_arguments)]
    fn install_lease(
        &self,
        to_acquire: &[&ResolvedRateLimitLayer],
        new_permits: ChannelConcurrencyPermits,
        preserved_subject_keys: Vec<String>,
        preserved_tpm_subject_keys: Vec<String>,
        preserved_permits: ChannelConcurrencyPermits,
        has_channel_layers: bool,
        credential_subject_key: &str,
    ) {
        let mut new_channel_subject_keys = Vec::new();
        let mut new_channel_tpm_subject_keys = Vec::new();
        let mut new_credential_tpm_subject_keys = Vec::new();
        let mut new_channel_permits = ChannelConcurrencyPermits::default();
        let mut new_credential_permits = ChannelConcurrencyPermits::default();
        for (layer, permit) in to_acquire.iter().zip(new_permits.into_vec()) {
            let writes_tpm = layer.limits.tpm.is_some_and(|limit| limit > 0);
            match layer.limits.scope {
                RateLimitScope::Channel => {
                    if writes_tpm {
                        new_channel_tpm_subject_keys.push(layer.subject_key.clone());
                    }
                    new_channel_subject_keys.push(layer.subject_key.clone());
                    new_channel_permits.push(permit);
                }
                RateLimitScope::PerCredential => {
                    if writes_tpm {
                        new_credential_tpm_subject_keys.push(layer.subject_key.clone());
                    }
                    new_credential_permits.push(permit);
                }
            }
        }
        let mut channel_subject_keys = preserved_subject_keys;
        channel_subject_keys.extend(new_channel_subject_keys);
        let mut channel_tpm_subject_keys = preserved_tpm_subject_keys;
        channel_tpm_subject_keys.extend(new_channel_tpm_subject_keys);
        let mut channel_permits = preserved_permits;
        channel_permits.extend(new_channel_permits);
        let lease = ChannelRateLimitLease::new(
            Arc::clone(&self.limiter),
            self.channel_id.clone(),
            channel_subject_keys,
            channel_tpm_subject_keys,
            new_credential_tpm_subject_keys,
            channel_permits,
            new_credential_permits,
        );
        *lock_mutex(&self.lease_slot) = Some(lease);
        let mut state = lock_mutex(&self.state);
        state.channel_scoped_admitted = state.channel_scoped_admitted || has_channel_layers;
        state.admitted_credential = Some(credential_subject_key.to_string());
    }

    /// Admit one credential across every resolved layer. Concurrency is taken
    /// for all newly admitted layers first, then the rate windows are checked
    /// and recorded atomically; any failure releases every newly acquired
    /// permit and leaves all rate windows untouched.
    async fn admit(&self, credential_subject_key: &str) -> Result<(), RateLimitRejection> {
        let resolved = self.resolved_layers(credential_subject_key);
        if resolved.is_empty() {
            return Ok(());
        }
        let (channel_admitted, same_credential) = {
            let state = lock_mutex(&self.state);
            (
                state.channel_scoped_admitted,
                state.admitted_credential.as_deref() == Some(credential_subject_key),
            )
        };
        if same_credential {
            return Ok(());
        }
        let has_channel_layers = resolved
            .iter()
            .any(|layer| layer.limits.scope == RateLimitScope::Channel);
        let has_credential_layers = resolved
            .iter()
            .any(|layer| layer.limits.scope == RateLimitScope::PerCredential);
        let needs_channel_acquisition = !channel_admitted && has_channel_layers;
        let needs_credential_acquisition = has_credential_layers;
        if !needs_channel_acquisition && !needs_credential_acquisition {
            // Only channel-scoped layers, already admitted: remember the
            // account without consuming anything a second time.
            lock_mutex(&self.state).admitted_credential = Some(credential_subject_key.to_string());
            return Ok(());
        }
        // Switching credentials: release the previous credential's lease parts
        // before waiting on the new credential's slots; channel-scoped parts
        // stay held.
        let (preserved_subject_keys, preserved_tpm_subject_keys, preserved_permits) = {
            let mut slot = lock_mutex(&self.lease_slot);
            match slot.take() {
                Some(lease) => lease.into_channel_scoped(),
                None => (Vec::new(), Vec::new(), ChannelConcurrencyPermits::default()),
            }
        };
        let to_acquire: Vec<&ResolvedRateLimitLayer> = resolved
            .iter()
            .filter(|layer| match layer.limits.scope {
                RateLimitScope::Channel => !channel_admitted,
                RateLimitScope::PerCredential => true,
            })
            .collect();
        let refs: Vec<(&str, &RateLimitRuleLimits)> = to_acquire
            .iter()
            .map(|layer| (layer.subject_key.as_str(), &layer.limits))
            .collect();
        let new_permits = match self
            .limiter
            .acquire_concurrency_layers(&self.channel_id, &refs)
            .await
        {
            Ok(permits) => permits,
            Err(rejection) => {
                self.restore_channel_lease(
                    preserved_subject_keys,
                    preserved_tpm_subject_keys,
                    preserved_permits,
                );
                lock_mutex(&self.state).admitted_credential = None;
                return Err(rejection);
            }
        };
        if let Err(rejection) = self
            .limiter
            .try_acquire_rate_layers(&self.channel_id, &refs)
        {
            drop(new_permits);
            self.restore_channel_lease(
                preserved_subject_keys,
                preserved_tpm_subject_keys,
                preserved_permits,
            );
            lock_mutex(&self.state).admitted_credential = None;
            return Err(rejection);
        }
        self.install_lease(
            &to_acquire,
            new_permits,
            preserved_subject_keys,
            preserved_tpm_subject_keys,
            preserved_permits,
            has_channel_layers,
            credential_subject_key,
        );
        Ok(())
    }

    /// Non-blocking counterpart of [`Self::admit`]: try every needed
    /// concurrency layer immediately and only then record the rate windows.
    /// A saturated concurrency layer restores any preserved channel lease and
    /// returns `ConcurrencyBusy` without consuming rate quota; a rate
    /// rejection releases the just-acquired concurrency permits.
    fn try_admit_immediate(&self, credential_subject_key: &str) -> ImmediateAdmitResult {
        let resolved = self.resolved_layers(credential_subject_key);
        if resolved.is_empty() {
            return ImmediateAdmitResult::Admitted;
        }
        let (channel_admitted, same_credential) = {
            let state = lock_mutex(&self.state);
            (
                state.channel_scoped_admitted,
                state.admitted_credential.as_deref() == Some(credential_subject_key),
            )
        };
        if same_credential {
            return ImmediateAdmitResult::Admitted;
        }
        let has_channel_layers = resolved
            .iter()
            .any(|layer| layer.limits.scope == RateLimitScope::Channel);
        let has_credential_layers = resolved
            .iter()
            .any(|layer| layer.limits.scope == RateLimitScope::PerCredential);
        let needs_channel_acquisition = !channel_admitted && has_channel_layers;
        let needs_credential_acquisition = has_credential_layers;
        if !needs_channel_acquisition && !needs_credential_acquisition {
            lock_mutex(&self.state).admitted_credential = Some(credential_subject_key.to_string());
            return ImmediateAdmitResult::Admitted;
        }
        let (preserved_subject_keys, preserved_tpm_subject_keys, preserved_permits) = {
            let mut slot = lock_mutex(&self.lease_slot);
            match slot.take() {
                Some(lease) => lease.into_channel_scoped(),
                None => (Vec::new(), Vec::new(), ChannelConcurrencyPermits::default()),
            }
        };
        let to_acquire: Vec<&ResolvedRateLimitLayer> = resolved
            .iter()
            .filter(|layer| match layer.limits.scope {
                RateLimitScope::Channel => !channel_admitted,
                RateLimitScope::PerCredential => true,
            })
            .collect();
        let refs: Vec<(&str, &RateLimitRuleLimits)> = to_acquire
            .iter()
            .map(|layer| (layer.subject_key.as_str(), &layer.limits))
            .collect();
        let Some(new_permits) = self
            .limiter
            .try_acquire_concurrency_layers_immediate(&self.channel_id, &refs)
        else {
            self.restore_channel_lease(
                preserved_subject_keys,
                preserved_tpm_subject_keys,
                preserved_permits,
            );
            lock_mutex(&self.state).admitted_credential = None;
            return ImmediateAdmitResult::ConcurrencyBusy;
        };
        if let Err(rejection) = self
            .limiter
            .try_acquire_rate_layers(&self.channel_id, &refs)
        {
            drop(new_permits);
            self.restore_channel_lease(
                preserved_subject_keys,
                preserved_tpm_subject_keys,
                preserved_permits,
            );
            lock_mutex(&self.state).admitted_credential = None;
            return ImmediateAdmitResult::Rejected(rejection);
        }
        self.install_lease(
            &to_acquire,
            new_permits,
            preserved_subject_keys,
            preserved_tpm_subject_keys,
            preserved_permits,
            has_channel_layers,
            credential_subject_key,
        );
        ImmediateAdmitResult::Admitted
    }
}

/// Outcome of a non-blocking admission attempt for one credential.
#[derive(Debug)]
pub(super) enum ImmediateAdmitResult {
    /// The credential was admitted and its lease is installed.
    Admitted,
    /// A concurrency layer is saturated right now; nothing was consumed and
    /// the caller may immediately try another credential.
    ConcurrencyBusy,
    /// A rate window rejected the credential.
    Rejected(RateLimitRejection),
}

// ---- plugin provider admission ---------------------------------------------

pub(super) struct PluginRateLimitSession {
    core: RateLimitAdmissionCore,
}

impl PluginRateLimitSession {
    pub(super) fn new(
        limiter: Arc<ChannelRateLimitRuntime>,
        channel_id: String,
        config: ChannelRateLimitConfig,
        candidate_models: Vec<String>,
        lease_slot: Arc<Mutex<Option<ChannelRateLimitLease>>>,
    ) -> Self {
        Self {
            core: RateLimitAdmissionCore::new(
                limiter,
                channel_id,
                config,
                candidate_models,
                lease_slot,
            ),
        }
    }

    pub(super) fn effective_has_per_credential(&self) -> bool {
        self.core.effective_has_per_credential()
    }

    /// Admit one account across every layer. Channel-scoped layers are admitted
    /// only once; per-credential layers are re-admitted when a rotation moves
    /// to a different account.
    pub(super) async fn admit_account(&self, account_key: &str) -> Result<(), RateLimitRejection> {
        self.core.admit(&account_subject_key(account_key)).await
    }

    pub(super) fn try_admit_account(&self, account_key: &str) -> ImmediateAdmitResult {
        self.core
            .try_admit_immediate(&account_subject_key(account_key))
    }

    pub(super) fn evaluate_account(&self, account_key: &str) -> SubjectRateLimitEvaluation {
        self.core
            .evaluate_credential(&account_subject_key(account_key))
    }
}

fn ordered_account_candidates(preferred_account: &str, candidate_accounts: &[String]) -> Vec<String> {
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    let preferred = preferred_account.trim();
    if !preferred.is_empty() && seen.insert(preferred.to_string()) {
        ordered.push(preferred.to_string());
    }
    for account in candidate_accounts {
        let account = account.trim();
        if !account.is_empty() && seen.insert(account.to_string()) {
            ordered.push(account.to_string());
        }
    }
    if ordered.is_empty() {
        ordered.push(preferred.to_string());
    }
    ordered
}

/// Read-only account preference for endpoint resolution: never admits,
/// deducts or mutates any lease. When a per-credential limit applies and the
/// strategy can rotate, the first non-exhausted account with the lowest
/// utilization (preferring an idle concurrency slot) wins; otherwise the
/// preferred account is returned unchanged.
pub(super) fn prefer_plugin_account_readonly(
    session: &PluginRateLimitSession,
    strategy: PluginAccountStrategy,
    preferred_account: &str,
    candidate_accounts: &[String],
) -> String {
    if strategy != PluginAccountStrategy::AutoRotate || !session.effective_has_per_credential() {
        return preferred_account.to_string();
    }
    let mut best: Option<(String, f64)> = None;
    for account in ordered_account_candidates(preferred_account, candidate_accounts) {
        let evaluation = session.evaluate_account(&account);
        if evaluation.exhausted {
            continue;
        }
        let better = match best.as_ref() {
            Some((_, best_ratio)) => evaluation.max_ratio < *best_ratio,
            None => true,
        };
        if better {
            best = Some((account, evaluation.max_ratio));
        }
    }
    best.map(|(account, _)| account)
        .unwrap_or_else(|| preferred_account.to_string())
}

/// Pick and admit the first non-exhausted account with a two-round strategy:
/// the first round takes an idle concurrency slot immediately and rotates past
/// busy accounts without blocking; only when every candidate is concurrency
/// busy does the second round fall back to queued admission.
pub(super) async fn select_and_admit_plugin_account_with_filter<F, Fut>(
    session: &PluginRateLimitSession,
    strategy: PluginAccountStrategy,
    preferred_account: &str,
    candidate_accounts: &[String],
    allow_candidate: &mut F,
) -> Result<String, RateLimitRejection>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    if !session.effective_has_per_credential() {
        session.admit_account(preferred_account).await?;
        return Ok(preferred_account.to_string());
    }
    if strategy == PluginAccountStrategy::Single {
        session.admit_account(preferred_account).await?;
        return Ok(preferred_account.to_string());
    }
    let mut best_rejection: Option<RateLimitRejection> = None;
    let mut busy_candidates: Vec<String> = Vec::new();
    for account in ordered_account_candidates(preferred_account, candidate_accounts) {
        if account != preferred_account && !allow_candidate(account.clone()).await {
            continue;
        }
        let evaluation = session.evaluate_account(&account);
        if evaluation.exhausted {
            if let Some(rejection) = evaluation.rejection {
                update_best_rejection(&mut best_rejection, &rejection);
            }
            continue;
        }
        match session.try_admit_account(&account) {
            ImmediateAdmitResult::Admitted => return Ok(account),
            ImmediateAdmitResult::ConcurrencyBusy => busy_candidates.push(account),
            ImmediateAdmitResult::Rejected(rejection) => {
                update_best_rejection(&mut best_rejection, &rejection)
            }
        }
    }
    for account in &busy_candidates {
        match session.admit_account(account).await {
            Ok(()) => return Ok(account.clone()),
            Err(rejection) => update_best_rejection(&mut best_rejection, &rejection),
        }
    }
    Err(best_rejection.unwrap_or_else(fallback_rate_limit_rejection))
}

/// Pick and admit the first non-exhausted account. For `AutoRotate` accounts
/// that lose a concurrency/rate race are skipped in favor of the next account
/// without marking them as upstream failures.
pub(super) async fn select_and_admit_plugin_account(
    session: &PluginRateLimitSession,
    strategy: PluginAccountStrategy,
    preferred_account: &str,
    candidate_accounts: &[String],
) -> Result<String, RateLimitRejection> {
    let mut allow_all = |_account: String| std::future::ready(true);
    select_and_admit_plugin_account_with_filter(
        session,
        strategy,
        preferred_account,
        candidate_accounts,
        &mut allow_all,
    )
    .await
}

// ---- custom channel admission ----------------------------------------------

pub(super) struct CustomRateLimitSession {
    core: RateLimitAdmissionCore,
}

impl CustomRateLimitSession {
    pub(super) fn new(
        limiter: Arc<ChannelRateLimitRuntime>,
        channel_id: String,
        config: ChannelRateLimitConfig,
        candidate_models: Vec<String>,
        lease_slot: Arc<Mutex<Option<ChannelRateLimitLease>>>,
    ) -> Self {
        Self {
            core: RateLimitAdmissionCore::new(
                limiter,
                channel_id,
                config,
                candidate_models,
                lease_slot,
            ),
        }
    }

    pub(super) fn effective_has_per_credential(&self) -> bool {
        self.core.effective_has_per_credential()
    }

    /// Release the current credential lease before switching to another key.
    /// Channel-scoped layers stay admitted.
    pub(super) fn clear_lease(&self) {
        self.core.release_credential_lease();
    }

    pub(super) async fn admit_key(&self, api_key: &str) -> Result<(), RateLimitRejection> {
        self.core.admit(&credential_subject_key(api_key)).await
    }

    pub(super) fn try_admit_key(&self, api_key: &str) -> ImmediateAdmitResult {
        self.core
            .try_admit_immediate(&credential_subject_key(api_key))
    }

    pub(super) fn evaluate_key(&self, api_key: &str) -> SubjectRateLimitEvaluation {
        self.core
            .evaluate_credential(&credential_subject_key(api_key))
    }
}

/// Order custom-channel API keys for admission: keys not currently cooling
/// down come first (keeping the preferred key first among them), followed by
/// cooling keys as a last-resort fallback.
pub(super) fn ordered_custom_key_candidates(
    provider_id: &str,
    preferred_key: &str,
    api_keys: &[String],
    excluded_keys: &HashSet<String>,
) -> Vec<String> {
    let mut ready = Vec::new();
    let mut cooling = Vec::new();
    let mut seen = HashSet::new();
    for key in std::iter::once(preferred_key).chain(api_keys.iter().map(String::as_str)) {
        let key = key.trim();
        if key.is_empty() || excluded_keys.contains(key) || !seen.insert(key.to_string()) {
            continue;
        }
        if custom_channels::is_custom_channel_key_cooling(provider_id, key) {
            cooling.push(key.to_string());
        } else {
            ready.push(key.to_string());
        }
    }
    ready.extend(cooling);
    ready
}

/// Pick and admit the first available API key with the same two-round strategy
/// as plugin accounts: idle concurrency slots are taken immediately and busy
/// credentials are queued only when no candidate is immediately available.
pub(super) async fn admit_custom_key(
    session: &CustomRateLimitSession,
    ordered_candidates: &[String],
) -> Result<String, RateLimitRejection> {
    if !session.effective_has_per_credential() {
        let preferred = ordered_candidates.first().cloned().unwrap_or_default();
        session.admit_key(&preferred).await?;
        return Ok(preferred);
    }
    let mut best_rejection: Option<RateLimitRejection> = None;
    let mut busy_candidates: Vec<String> = Vec::new();
    for key in ordered_candidates {
        let evaluation = session.evaluate_key(key);
        if evaluation.exhausted {
            if let Some(rejection) = evaluation.rejection {
                update_best_rejection(&mut best_rejection, &rejection);
            }
            continue;
        }
        match session.try_admit_key(key) {
            ImmediateAdmitResult::Admitted => return Ok(key.clone()),
            ImmediateAdmitResult::ConcurrencyBusy => busy_candidates.push(key.clone()),
            ImmediateAdmitResult::Rejected(rejection) => {
                update_best_rejection(&mut best_rejection, &rejection)
            }
        }
    }
    for key in &busy_candidates {
        match session.admit_key(key).await {
            Ok(()) => return Ok(key.clone()),
            Err(rejection) => update_best_rejection(&mut best_rejection, &rejection),
        }
    }
    Err(best_rejection.unwrap_or_else(fallback_rate_limit_rejection))
}
