use super::request_log;
use super::types::{
    normalize_pricing_model_source, CodexAuxTaskKind, GatewayDynamicUsageTool, GatewayModelStats,
    GatewayModelStatsGroupBy, GatewayModelUpstreamBreakdown, GatewayNativeToolRecord,
    GatewayPaginatedRequestLogs, GatewayProviderStats, GatewayRequestLogDetail,
    GatewayRequestLogFilters, GatewayRequestLogItem, GatewayRequestLogSummary,
    GatewayStreamOutcome, GatewayUsageSummary, GatewayUsageSummaryByCli, GatewayUsageTool,
    GatewayUsageToolFilter, GatewayUsageTrendPoint, ModelPricingContextTier, ProxyGatewaySettings,
};
use crate::db::SqliteDbState;
use crate::plugins::gateway_bridge::PluginProviderRow;
use chrono::{Duration, Local, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, ToSql};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration as StdDuration, Instant};

type ProviderNameMap = HashMap<(String, String), String>;

/// Fallback `app_type` key for agent providers.
///
/// Agent providers live in the dynamic `agent:<id>` scope, but their request
/// rows may be filed under a manifest `usageGroup` (for example
/// `antigravity`). The fallback row lets the same provider name resolve for
/// both spellings; an exact `(app_type, provider_id)` hit always wins.
const AGENT_ANY_APP_TYPE: &str = "__agent_any__";

const MAX_PAGE_SIZE: u32 = 100;
const ROLLUP_THROTTLE_SECONDS: u64 = 300;
const ONE_M_CONTEXT_MARKER: &str = "[1m]";
const COMPACT_ROLLUP_MODEL: &str = "__context_compact__";

static LAST_ROLLUP_PRUNE_AT: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

#[derive(Default)]
struct TrendAccumulator {
    extra_tokens: u64,
    request_count: u64,
    total_cost_usd: Decimal,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
}

impl TrendAccumulator {
    fn add(
        &mut self,
        request_count: u64,
        total_cost_usd: Decimal,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_creation_tokens: u64,
        extra_tokens: u64,
    ) {
        self.extra_tokens = self.extra_tokens.saturating_add(extra_tokens);
        self.request_count = self.request_count.saturating_add(request_count);
        self.total_cost_usd += total_cost_usd;
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(cache_creation_tokens);
    }

    fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_creation_tokens)
            .saturating_add(self.extra_tokens)
    }
}

#[derive(Default)]
struct StatsAccumulator {
    request_count: u64,
    success_count: u64,
    total_tokens: u64,
    total_cost_usd: Decimal,
    latency_weighted_sum: f64,
    latency_sample_count: u64,
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    // Success samples from rows with real HTTP semantics only; imported
    // session rows store placeholder status codes and must not count.
    proxy_success_count: u64,
    proxy_request_count: u64,
}

#[derive(Default)]
struct SummaryAccumulator {
    extra_tokens: u64,
    total_requests: u64,
    success_count: u64,
    total_cost_usd: Decimal,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
}

impl SummaryAccumulator {
    fn add(&mut self, other: SummaryAccumulator) {
        self.extra_tokens = self.extra_tokens.saturating_add(other.extra_tokens);
        self.total_requests = self.total_requests.saturating_add(other.total_requests);
        self.success_count = self.success_count.saturating_add(other.success_count);
        self.total_cost_usd += other.total_cost_usd;
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(other.cache_creation_tokens);
    }

    fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_creation_tokens)
            .saturating_add(self.extra_tokens)
    }

    fn into_summary(self) -> GatewayUsageSummary {
        let success_rate = percent(self.success_count, self.total_requests);
        GatewayUsageSummary {
            total_requests: self.total_requests,
            total_cost_usd: format_decimal_cost(self.total_cost_usd),
            total_input_tokens: self.input_tokens,
            total_output_tokens: self.output_tokens,
            total_cache_read_tokens: self.cache_read_tokens,
            total_cache_creation_tokens: self.cache_creation_tokens,
            success_rate,
            total_tokens: self.total_tokens(),
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedContextTier {
    over_tokens: u64,
    input_cost_per_million: Option<Decimal>,
    output_cost_per_million: Option<Decimal>,
    cache_read_cost_per_million: Option<Decimal>,
    cache_creation_cost_per_million: Option<Decimal>,
}

impl ResolvedContextTier {
    fn to_dto(&self) -> ModelPricingContextTier {
        ModelPricingContextTier {
            over_tokens: self.over_tokens,
            input_cost_per_million: self
                .input_cost_per_million
                .map(|value| value.normalize().to_string()),
            output_cost_per_million: self
                .output_cost_per_million
                .map(|value| value.normalize().to_string()),
            cache_read_cost_per_million: self
                .cache_read_cost_per_million
                .map(|value| value.normalize().to_string()),
            cache_creation_cost_per_million: self
                .cache_creation_cost_per_million
                .map(|value| value.normalize().to_string()),
        }
    }
}

#[derive(Debug, Clone)]
struct ModelPricing {
    input_cost_per_million: Decimal,
    output_cost_per_million: Decimal,
    cache_read_cost_per_million: Decimal,
    cache_creation_cost_per_million: Decimal,
    context_tiers: Vec<ResolvedContextTier>,
}

/// Effective per-million rates after selecting a context tier.
#[derive(Debug, Clone, Copy)]
struct EffectivePricingRates {
    input_cost_per_million: Decimal,
    output_cost_per_million: Decimal,
    cache_read_cost_per_million: Decimal,
    cache_creation_cost_per_million: Decimal,
}

impl ModelPricing {
    fn base_pricing_rates(&self) -> EffectivePricingRates {
        EffectivePricingRates {
            input_cost_per_million: self.input_cost_per_million,
            output_cost_per_million: self.output_cost_per_million,
            cache_read_cost_per_million: self.cache_read_cost_per_million,
            cache_creation_cost_per_million: self.cache_creation_cost_per_million,
        }
    }

    /// Pick the effective rates and matched tier threshold for one request's
    /// prompt length. `over_tokens` uses strict greater-than semantics; missing
    /// tier fields inherit the base prices.
    fn effective_rates_for_prompt_tokens(
        &self,
        prompt_tokens: Option<u64>,
    ) -> (EffectivePricingRates, Option<String>) {
        let base = self.base_pricing_rates();
        let Some(prompt_tokens) = prompt_tokens else {
            return (base, None);
        };
        let Some(tier) = self
            .context_tiers
            .iter()
            .filter(|tier| prompt_tokens > tier.over_tokens)
            .max_by_key(|tier| tier.over_tokens)
        else {
            return (base, None);
        };
        (
            EffectivePricingRates {
                input_cost_per_million: tier
                    .input_cost_per_million
                    .unwrap_or(base.input_cost_per_million),
                output_cost_per_million: tier
                    .output_cost_per_million
                    .unwrap_or(base.output_cost_per_million),
                cache_read_cost_per_million: tier
                    .cache_read_cost_per_million
                    .unwrap_or(base.cache_read_cost_per_million),
                cache_creation_cost_per_million: tier
                    .cache_creation_cost_per_million
                    .unwrap_or(base.cache_creation_cost_per_million),
            },
            Some(tier.over_tokens.to_string()),
        )
    }

    fn context_tier_dtos(&self) -> Vec<ModelPricingContextTier> {
        self.context_tiers
            .iter()
            .map(ResolvedContextTier::to_dto)
            .collect()
    }
}

fn prompt_token_count(
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
) -> u64 {
    input_tokens
        .saturating_add(cache_read_tokens)
        .saturating_add(cache_creation_tokens)
}

fn parse_resolved_context_tiers(raw: &str) -> Vec<ResolvedContextTier> {
    let tiers = match super::pricing::parse_context_tiers_json(raw) {
        Ok(tiers) => tiers,
        Err(error) => {
            log::warn!(
                "[UsageStats] Ignoring invalid model_pricing.context_tiers: {}",
                error
            );
            return Vec::new();
        }
    };
    tiers
        .into_iter()
        .map(|tier| {
            let parse_price = |value: Option<String>| -> Option<Decimal> {
                value.and_then(|text| Decimal::from_str(text.trim()).ok())
            };
            ResolvedContextTier {
                over_tokens: tier.over_tokens,
                input_cost_per_million: parse_price(tier.input_cost_per_million),
                output_cost_per_million: parse_price(tier.output_cost_per_million),
                cache_read_cost_per_million: parse_price(tier.cache_read_cost_per_million),
                cache_creation_cost_per_million: parse_price(tier.cache_creation_cost_per_million),
            }
        })
        .collect()
}

#[derive(Debug, Clone, Default)]
pub(super) struct CostBreakdown {
    pub(super) input_cost_usd: Decimal,
    pub(super) output_cost_usd: Decimal,
    pub(super) cache_read_cost_usd: Decimal,
    pub(super) cache_creation_cost_usd: Decimal,
}

impl CostBreakdown {
    pub(super) fn total(&self) -> Decimal {
        self.input_cost_usd
            + self.output_cost_usd
            + self.cache_read_cost_usd
            + self.cache_creation_cost_usd
    }

    fn apply_multiplier(mut self, multiplier: Decimal) -> Self {
        self.input_cost_usd *= multiplier;
        self.output_cost_usd *= multiplier;
        self.cache_read_cost_usd *= multiplier;
        self.cache_creation_cost_usd *= multiplier;
        self
    }
}

impl StatsAccumulator {
    fn add_input_usage(
        &mut self,
        input_tokens: u64,
        cache_read_tokens: u64,
        cache_creation_tokens: u64,
    ) {
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(cache_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(cache_creation_tokens);
    }

    fn cache_hit_rate(&self) -> Option<f64> {
        // Stored input_tokens are already fresh, cache-exclusive input.
        let total_input = self
            .input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_creation_tokens);
        (total_input > 0).then(|| self.cache_read_tokens as f64 / total_input as f64)
    }

    fn add_proxy_success(&mut self, proxy_success_count: u64, proxy_request_count: u64) {
        self.proxy_success_count = self.proxy_success_count.saturating_add(proxy_success_count);
        self.proxy_request_count = self.proxy_request_count.saturating_add(proxy_request_count);
    }

    fn proxy_success_rate(&self) -> Option<f32> {
        (self.proxy_request_count > 0)
            .then(|| percent(self.proxy_success_count, self.proxy_request_count))
    }

    fn add(
        &mut self,
        request_count: u64,
        success_count: u64,
        total_tokens: u64,
        total_cost_usd: Decimal,
        latency_weighted_sum: f64,
        latency_sample_count: u64,
    ) {
        self.request_count = self.request_count.saturating_add(request_count);
        self.success_count = self.success_count.saturating_add(success_count);
        self.total_tokens = self.total_tokens.saturating_add(total_tokens);
        self.total_cost_usd += total_cost_usd;
        self.latency_weighted_sum += latency_weighted_sum;
        self.latency_sample_count = self
            .latency_sample_count
            .saturating_add(latency_sample_count);
    }

    fn avg_latency_ms(&self) -> Option<u64> {
        (self.latency_sample_count > 0).then(|| {
            (self.latency_weighted_sum / self.latency_sample_count as f64)
                .max(0.0)
                .round() as u64
        })
    }
}

/// Result of attempting to persist a compact proxy usage summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordRequestSummaryOutcome {
    /// Identical proxy semantic already exists; do not write JSONL or recount.
    Skipped,
    /// Row inserted/upgraded. `request_id` is the final SQLite primary key and must
    /// also be used as the JSONL `trace_id` so list/detail lookup stays consistent
    /// even when a collision fallback key is chosen.
    Written { request_id: String, collision: bool },
    /// Summary already exists with identical semantics but still lacks a JSONL
    /// detail locator. Observability may retry detail attachment without recounting.
    NeedsDetail { request_id: String },
}

/// Record a compact proxy request summary for request list / usage stats.
pub fn record_request_summary(
    db: &SqliteDbState,
    settings: &ProxyGatewaySettings,
    detail: &GatewayRequestLogDetail,
) -> Result<RecordRequestSummaryOutcome, String> {
    let summary = &detail.summary;
    let app_type = summary
        .app_type_override
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            summary
                .cli_key
                .and_then(GatewayUsageTool::gateway_cli)
                .map(|cli_key| cli_key.as_str().to_string())
        });
    let Some(app_type) = app_type else {
        return Ok(RecordRequestSummaryOutcome::Skipped);
    };

    db.with_conn(|conn| {
        if let Err(error) = maybe_rollup_and_prune(conn, i64::from(settings.log_retention_days)) {
            // Retention is maintenance, not a prerequisite for recording usage.
            log::warn!("Gateway history maintenance failed; recording current usage: {error}");
        }
        let provider_id = summary
            .provider_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("unknown");
        let upstream_model = summary
            .upstream_model_id
            .as_deref()
            .or(summary.requested_model.as_deref())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("unknown");
        let created_at = summary.ended_at.timestamp();
        let status_code = i64::from(summary.status_code.unwrap_or(0));
        let input_tokens = summary.input_tokens.unwrap_or(0) as i64;
        let output_tokens = summary.output_tokens.unwrap_or(0) as i64;
        let cache_read_tokens = summary.cache_read_tokens.unwrap_or(0) as i64;
        let cache_creation_tokens = summary.cache_creation_tokens.unwrap_or(0) as i64;
        let cache_creation_1h_tokens = summary.cache_creation_1h_tokens.unwrap_or(0);
        let first_token_ms = summary.first_token_ms.map(|value| value as i64);
        let latency_ms = first_token_ms.unwrap_or(summary.duration_ms as i64);
        let pricing_match = find_summary_model_pricing(conn, summary, upstream_model);
        let cost_multiplier = parse_decimal_or_default(
            summary.cost_multiplier.as_deref().unwrap_or("1.0"),
            Decimal::new(1, 0),
        );
        let pricing_model_source = normalize_pricing_model_source(
            summary
                .pricing_model_source
                .as_deref()
                .unwrap_or("upstream"),
        );
        // Fast/Ultrafast premium the provider charges, resolved at request time.
        // Unset multipliers default to 1.0, so a tier is recorded (and shown)
        // without changing the cost unless the channel configured a surcharge.
        let service_tier_multiplier = parse_decimal_or_default(
            summary.service_tier_multiplier.as_deref().unwrap_or("1.0"),
            Decimal::new(1, 0),
        );
        let upstream_model_name = summary
            .upstream_model_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != upstream_model)
            .map(str::to_string);
        let provider_name = summary
            .provider_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != provider_id)
            .map(str::to_string);
        let route_name = optional_compact_string(&summary.route_name);
        let method = optional_compact_string(&summary.method);
        let path = optional_compact_string(&request_log::redact_request_path(&summary.path));
        // Only the tools the upstream actually invoked. `declared` / `forwarded`
        // stay in the JSONL detail; the list renders this and nothing filters on
        // it. `NULL` (not `[]`) when nothing was observed keeps "not inspected"
        // distinguishable from a future explicit empty result.
        let native_tools_used = serialize_native_tools_used(&detail.native_tools);
        let prompt_tokens = prompt_token_count(
            input_tokens as u64,
            cache_read_tokens as u64,
            cache_creation_tokens as u64,
        );
        let (costs, pricing_model, pricing_tier) = match pricing_match.as_ref() {
            Some(matched) => {
                let (rates, pricing_tier) = matched
                    .pricing
                    .effective_rates_for_prompt_tokens(Some(prompt_tokens));
                let costs = calculate_cost_with_1h(
                    input_tokens as u64,
                    output_tokens as u64,
                    cache_read_tokens as u64,
                    cache_creation_tokens as u64,
                    cache_creation_1h_tokens,
                    &rates,
                )
                .apply_multiplier(cost_multiplier * service_tier_multiplier);
                (costs, Some(matched.model_id.clone()), pricing_tier)
            }
            None => (CostBreakdown::default(), None, None),
        };

        let semantic = UsageSemantic {
            app_type: app_type.clone(),
            provider_id: provider_id.to_string(),
            model: upstream_model.to_string(),
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            status_code,
            stream_outcome: summary
                .stream_outcome
                .filter(|outcome| *outcome != GatewayStreamOutcome::NotStreaming)
                .map(|outcome| outcome.as_str().to_string()),
            error_category: summary.error_category.clone(),
        };
        let plan = resolve_usage_request_id(conn, &summary.trace_id, &semantic)?;
        let (request_id, replace_session_log, collision, preserve_existing_detail) = match plan {
            UsageWritePlan::Skip => return Ok(RecordRequestSummaryOutcome::Skipped),
            UsageWritePlan::NeedsDetail { request_id } => {
                // Summary already exists with identical semantics; only detail is missing.
                return Ok(RecordRequestSummaryOutcome::NeedsDetail { request_id });
            }
            UsageWritePlan::Write {
                request_id,
                replace_session_log,
                collision,
                preserve_existing_detail,
            } => (
                request_id,
                replace_session_log,
                collision,
                preserve_existing_detail,
            ),
        };

        let existing_detail = if preserve_existing_detail {
            load_existing_detail_locator(conn, &request_id)?
        } else {
            None
        };
        let (detail_file, detail_offset) = if preserve_existing_detail {
            // Keep a previously linked JSONL locator when upgrading a session row
            // that already points at detail, unless this write supplies a new one.
            (
                summary
                    .detail_file
                    .clone()
                    .or(existing_detail.as_ref().and_then(|(file, _)| file.clone())),
                summary
                    .detail_offset
                    .or(existing_detail.and_then(|(_, offset)| offset)),
            )
        } else {
            (summary.detail_file.clone(), summary.detail_offset)
        };
        // Preserve imported session linkage when proxy upgrades a session row.
        // INSERT OR REPLACE would otherwise wipe session_id if we hardcode NULL.
        let session_id = if replace_session_log {
            load_existing_session_id(conn, &request_id)?
        } else {
            None
        };

        let insert_verb = if replace_session_log {
            // Proxy may upgrade a prior session-import row with richer cost/detail fields.
            "INSERT OR REPLACE"
        } else {
            // Process-local gw-* keys and first-time envelope keys insert only once.
            // Identical proxy semantic replays are skipped above; different semantics
            // land on a collision fallback key instead of overwriting.
            "INSERT OR IGNORE"
        };
        let stream_outcome_value = summary
            .stream_outcome
            .filter(|outcome| *outcome != GatewayStreamOutcome::NotStreaming)
            .map(|outcome| outcome.as_str());
        let sql = format!(
            "{insert_verb} INTO proxy_request_logs (
                request_id, provider_id, app_type, model, request_model,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                input_cost_usd, output_cost_usd, cache_read_cost_usd, cache_creation_cost_usd,
                total_cost_usd, latency_ms, first_token_ms, duration_ms,
                status_code, error_message, session_id, provider_type, is_streaming,
                cost_multiplier, pricing_model_source, created_at, data_source, detail_file,
                detail_offset, route_name, method, path, upstream_status_code,
                stream_outcome, error_category, attempt_count, total_attempt_count, reasoning_effort, transport, request_kind, usage_request_count,
                service_tier, service_tier_multiplier, compaction_mode, native_tools_used,
                aux_task, aux_route_source, api_key_id, pricing_model, pricing_tier,
                upstream_model_name, provider_name
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17,
                ?18, ?19, ?20, ?21, ?22,
                ?23, ?24, ?25, 'proxy', ?26, ?27, ?28, ?29, ?30, ?31,
                ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40, ?41, ?42,
                ?43, ?44, ?45, ?46, ?47, ?48, ?49, ?50
            )"
        );
        let affected_rows = conn
            .execute(
                &sql,
                rusqlite::params![
                    request_id,
                    provider_id,
                    app_type,
                    upstream_model,
                    summary.requested_model,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    format_decimal_cost(costs.input_cost_usd),
                    format_decimal_cost(costs.output_cost_usd),
                    format_decimal_cost(costs.cache_read_cost_usd),
                    format_decimal_cost(costs.cache_creation_cost_usd),
                    format_decimal_cost(costs.total()),
                    latency_ms,
                    first_token_ms,
                    summary.duration_ms as i64,
                    status_code,
                    summary
                        .error_message
                        .as_deref()
                        .map(truncate_error_message_for_db),
                    session_id,
                    summary.provider_type,
                    i64::from(summary.is_streaming),
                    cost_multiplier.to_string(),
                    pricing_model_source,
                    created_at,
                    detail_file,
                    detail_offset.map(|value| value as i64),
                    route_name,
                    method,
                    path,
                    summary.upstream_status_code.map(|value| i64::from(value)),
                    stream_outcome_value,
                    summary.error_category,
                    i64::from(summary.attempt_count.max(1)),
                    i64::from(summary.total_attempt_count.max(1)),
                    summary.reasoning_effort,
                    summary.transport.as_str(),
                    summary.request_kind.as_str(),
                    i64::from(summary.request_kind == super::types::GatewayRequestKind::Request),
                    summary.service_tier,
                    summary.service_tier_multiplier,
                    summary.compaction_mode,
                    native_tools_used,
                    summary.aux_task.map(|task| task.as_str()),
                    summary.aux_route_source,
                    summary.api_key_id,
                    pricing_model,
                    pricing_tier,
                    upstream_model_name,
                    provider_name,
                ],
            )
            .map_err(|error| format!("Failed to record proxy gateway request summary: {error}"))?;
        if affected_rows == 0 {
            // INSERT OR IGNORE lost a race with an identical primary key write.
            return Ok(RecordRequestSummaryOutcome::Skipped);
        }
        if collision {
            log::warn!(
                "usage request_id collision: primary={}, fallback={request_id}",
                summary.trace_id
            );
        }
        Ok(RecordRequestSummaryOutcome::Written {
            request_id,
            collision,
        })
    })
}

/// Attach JSONL detail locator fields to an already-written summary row.
pub fn update_request_detail_locator(
    db: &SqliteDbState,
    request_id: &str,
    detail_file: Option<&str>,
    detail_offset: Option<u64>,
) -> Result<(), String> {
    let request_id = request_id.trim();
    if request_id.is_empty() {
        return Ok(());
    }
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE proxy_request_logs
             SET detail_file = COALESCE(?2, detail_file),
                 detail_offset = COALESCE(?3, detail_offset)
             WHERE request_id = ?1",
            rusqlite::params![
                request_id,
                detail_file,
                detail_offset.map(|value| value as i64),
            ],
        )
        .map_err(|error| format!("Failed to update usage detail locator: {error}"))?;
        Ok(())
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UsageSemantic {
    app_type: String,
    provider_id: String,
    model: String,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_creation_tokens: i64,
    status_code: i64,
    /// `GatewayStreamOutcome::as_str()` for streaming rows; `None` for
    /// non-streaming / `NotStreaming` / session-imported rows. Included so two
    /// rows with the same envelope id and tokens but different stream outcomes
    /// (one `completed`, one `failed`) are not treated as a same-semantic replay
    /// and deduplicated away.
    stream_outcome: Option<String>,
    /// Persisted error category; included for the same reason as
    /// `stream_outcome`.
    error_category: Option<String>,
}

impl UsageSemantic {
    fn sha256_hex(&self) -> String {
        let encoded = format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.app_type,
            self.provider_id,
            self.model,
            self.input_tokens,
            self.output_tokens,
            self.cache_read_tokens,
            self.cache_creation_tokens,
            self.status_code,
            self.stream_outcome.as_deref().unwrap_or(""),
            self.error_category.as_deref().unwrap_or("")
        );
        Sha256::digest(encoded.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

enum UsageWritePlan {
    Skip,
    /// Proxy semantic already recorded, but the row still has no detail locator.
    NeedsDetail {
        request_id: String,
    },
    Write {
        request_id: String,
        replace_session_log: bool,
        collision: bool,
        /// When replacing a session row, keep any existing detail locator unless
        /// the new write supplies one.
        preserve_existing_detail: bool,
    },
}

fn resolve_usage_request_id(
    conn: &Connection,
    primary_request_id: &str,
    semantic: &UsageSemantic,
) -> Result<UsageWritePlan, String> {
    let existing = load_existing_usage_semantic(conn, primary_request_id)?;
    match existing {
        None => Ok(UsageWritePlan::Write {
            request_id: primary_request_id.to_string(),
            replace_session_log: false,
            collision: false,
            preserve_existing_detail: false,
        }),
        Some((data_source, _)) if data_source.as_deref() == Some("session") => {
            // Proxy may upgrade a session-import placeholder with richer fields.
            Ok(UsageWritePlan::Write {
                request_id: primary_request_id.to_string(),
                replace_session_log: true,
                collision: false,
                preserve_existing_detail: true,
            })
        }
        Some((data_source, existing_semantic))
            if data_source.as_deref().unwrap_or("proxy") == "proxy"
                && existing_semantic == *semantic =>
        {
            // Allow a later identical replay to attach JSONL detail if the first
            // write only managed the SQLite summary (detail half-write failure).
            if !has_detail_locator(conn, primary_request_id)? {
                return Ok(UsageWritePlan::NeedsDetail {
                    request_id: primary_request_id.to_string(),
                });
            }
            Ok(UsageWritePlan::Skip)
        }
        Some(_) => {
            let fallback = format!("{}:collision:{}", primary_request_id, semantic.sha256_hex());
            if let Some((data_source, existing_semantic)) =
                load_existing_usage_semantic(conn, &fallback)?
            {
                if data_source.as_deref().unwrap_or("proxy") == "proxy"
                    && existing_semantic == *semantic
                {
                    if !has_detail_locator(conn, &fallback)? {
                        return Ok(UsageWritePlan::NeedsDetail {
                            request_id: fallback,
                        });
                    }
                    return Ok(UsageWritePlan::Skip);
                }
                return Err(format!(
                    "usage collision fallback key already occupied with different semantics: {fallback}"
                ));
            }
            Ok(UsageWritePlan::Write {
                request_id: fallback,
                replace_session_log: false,
                collision: true,
                preserve_existing_detail: false,
            })
        }
    }
}

fn load_existing_usage_semantic(
    conn: &Connection,
    request_id: &str,
) -> Result<Option<(Option<String>, UsageSemantic)>, String> {
    conn.query_row(
        "SELECT data_source, app_type, provider_id, model,
                input_tokens, output_tokens, cache_read_tokens,
                cache_creation_tokens, status_code,
                stream_outcome, error_category
         FROM proxy_request_logs WHERE request_id = ?1",
        [request_id],
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                UsageSemantic {
                    app_type: row.get(1)?,
                    provider_id: row.get(2)?,
                    model: row.get(3)?,
                    input_tokens: row.get(4)?,
                    output_tokens: row.get(5)?,
                    cache_read_tokens: row.get(6)?,
                    cache_creation_tokens: row.get(7)?,
                    status_code: row.get(8)?,
                    stream_outcome: row.get(9)?,
                    error_category: row.get(10)?,
                },
            ))
        },
    )
    .optional()
    .map_err(|error| format!("Failed to query usage request_id: {error}"))
}

fn load_existing_detail_locator(
    conn: &Connection,
    request_id: &str,
) -> Result<Option<(Option<String>, Option<u64>)>, String> {
    conn.query_row(
        "SELECT detail_file, detail_offset FROM proxy_request_logs WHERE request_id = ?1",
        [request_id],
        |row| {
            let file: Option<String> = row.get(0)?;
            let offset: Option<i64> = row.get(1)?;
            Ok((file, offset.map(|value| value.max(0) as u64)))
        },
    )
    .optional()
    .map_err(|error| format!("Failed to query usage detail locator: {error}"))
}

fn has_detail_locator(conn: &Connection, request_id: &str) -> Result<bool, String> {
    let Some((file, offset)) = load_existing_detail_locator(conn, request_id)? else {
        return Ok(false);
    };
    let has_file = file
        .as_deref()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);
    Ok(has_file && offset.is_some())
}

fn load_existing_session_id(conn: &Connection, request_id: &str) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT session_id FROM proxy_request_logs WHERE request_id = ?1",
        [request_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map(|value| value.flatten())
    .map_err(|error| format!("Failed to query usage session_id: {error}"))
}

/// Read-only display-name catalog built from the live directory (provider rows,
/// custom channels, model routes) and SQLite. Never starts the Bun host.
#[derive(Default)]
struct UsageDisplayCatalog {
    provider_names: ProviderNameMap,
    channel_model_names: HashMap<(String, String), String>,
    route_display_names: HashMap<String, String>,
}

impl UsageDisplayCatalog {
    fn load(conn: &Connection, plugin_rows: &[PluginProviderRow]) -> Result<Self, String> {
        let mut provider_names = load_provider_names(conn)?;
        for row in plugin_rows {
            let name = row.name.trim();
            if !name.is_empty() {
                provider_names
                    .entry((AGENT_ANY_APP_TYPE.to_string(), row.id.clone()))
                    .or_insert_with(|| name.to_string());
            }
        }
        let mut channel_model_names = HashMap::new();
        load_custom_channel_model_names(conn, &mut channel_model_names)?;
        for row in plugin_rows {
            for model in &row.models {
                insert_channel_model_name(
                    &mut channel_model_names,
                    &row.id,
                    &model.id,
                    &model.api_id,
                    &model.name,
                );
            }
        }
        let route_display_names = load_route_display_names(conn)?;
        Ok(Self {
            provider_names,
            channel_model_names,
            route_display_names,
        })
    }

    fn channel_model_name(&self, provider_id: &str, model_key: &str) -> Option<&str> {
        self.channel_model_names
            .get(&(provider_id.to_string(), model_key.to_string()))
            .map(String::as_str)
    }

    /// Live directory first, then a non-empty stored snapshot that differs from
    /// the raw id, otherwise `None`.
    fn resolve_provider_name(
        &self,
        app_type: &str,
        provider_id: &str,
        stored_provider_name: Option<&str>,
    ) -> Option<String> {
        if let Some(name) = lookup_provider_name(&self.provider_names, app_type, provider_id) {
            return Some(name.to_string());
        }
        normalized_display_name(stored_provider_name, provider_id)
    }

    fn resolve_upstream_model_name(
        &self,
        provider_id: &str,
        upstream_model_id: &str,
        stored_upstream_model_name: Option<&str>,
    ) -> Option<String> {
        if let Some(name) = self.channel_model_name(provider_id, upstream_model_id) {
            return Some(name.to_string());
        }
        normalized_display_name(stored_upstream_model_name, upstream_model_id)
    }

    fn resolve_requested_model_name(&self, requested_model: &str) -> Option<String> {
        self.route_display_names.get(requested_model).cloned()
    }
}

fn normalized_display_name(value: Option<&str>, fallback_id: &str) -> Option<String> {
    value
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != fallback_id)
        .map(str::to_string)
}

fn insert_channel_model_name(
    target: &mut HashMap<(String, String), String>,
    provider_id: &str,
    model_id: &str,
    api_id: &str,
    model_name: &str,
) {
    let provider_id = provider_id.trim();
    let name = model_name.trim();
    if provider_id.is_empty() || name.is_empty() {
        return;
    }
    for key in [model_id.trim(), api_id.trim()] {
        if key.is_empty() || key == name {
            continue;
        }
        target
            .entry((provider_id.to_string(), key.to_string()))
            .or_insert_with(|| name.to_string());
    }
}

fn load_custom_channel_model_names(
    conn: &Connection,
    target: &mut HashMap<(String, String), String>,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, json(json_extract(data, '$.models'))
             FROM plugin_entity WHERE kind = ?1",
        )
        .map_err(|error| format!("Failed to prepare custom channel model query: {error}"))?;
    let rows = stmt
        .query_map(
            [crate::db::schema::PluginEntityKind::CustomChannel.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .map_err(|error| format!("Failed to query custom channel models: {error}"))?;
    for row in rows {
        let (channel_id, data) =
            row.map_err(|error| format!("Failed to read custom channel model row: {error}"))?;
        let Some(data) = data else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        let Some(models) = value.as_array() else {
            continue;
        };
        for model in models {
            let model_id = model.get("id").and_then(serde_json::Value::as_str).unwrap_or("");
            let name = model.get("name").and_then(serde_json::Value::as_str).unwrap_or("");
            let api_id = model.get("apiId").and_then(serde_json::Value::as_str).unwrap_or("");
            insert_channel_model_name(target, &channel_id, model_id, api_id, name);
        }
    }
    Ok(())
}

fn load_route_display_names(conn: &Connection) -> Result<HashMap<String, String>, String> {
    let mut display_names = HashMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT json_extract(data, '$.modelId'), json_extract(data, '$.displayName')
             FROM plugin_entity WHERE kind = ?1",
        )
        .map_err(|error| format!("Failed to prepare model route name query: {error}"))?;
    let rows = stmt
        .query_map(
            [crate::db::schema::PluginEntityKind::ModelRoute.as_str()],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .map_err(|error| format!("Failed to query model route names: {error}"))?;
    for row in rows {
        let (model_id, display_name) =
            row.map_err(|error| format!("Failed to read model route row: {error}"))?;
        let model_id = model_id.unwrap_or_default();
        let display_name = display_name.unwrap_or_default();
        let model_id = model_id.trim();
        let display_name = display_name.trim();
        if !model_id.is_empty() && !display_name.is_empty() && display_name != model_id {
            display_names.insert(model_id.to_string(), display_name.to_string());
        }
    }
    Ok(display_names)
}

pub fn request_logs(
    db: &SqliteDbState,
    filters: &GatewayRequestLogFilters,
    page: u32,
    page_size: u32,
    include_session: bool,
) -> Result<GatewayPaginatedRequestLogs, String> {
    request_logs_with_plugin_rows(db, filters, page, page_size, include_session, &[])
}

pub fn request_logs_with_plugin_rows(
    db: &SqliteDbState,
    filters: &GatewayRequestLogFilters,
    page: u32,
    page_size: u32,
    include_session: bool,
    plugin_rows: &[PluginProviderRow],
) -> Result<GatewayPaginatedRequestLogs, String> {
    db.with_conn(|conn| {
        let catalog = UsageDisplayCatalog::load(conn, plugin_rows)?;
        let page_size = page_size.clamp(1, MAX_PAGE_SIZE);
        let mut params: Vec<Box<dyn ToSql>> = Vec::new();
        let where_clause = build_detail_where(filters, &catalog, include_session, &mut params)?;

        let count_sql = format!("SELECT COUNT(*) FROM proxy_request_logs l {where_clause}");
        let count_refs = to_param_refs(&params);
        let total = conn
            .query_row(&count_sql, count_refs.as_slice(), |row| {
                row.get::<_, i64>(0)
            })
            .map_err(|error| format!("Failed to count proxy gateway request logs: {error}"))?
            .max(0) as u32;

        let offset = i64::from(page.saturating_mul(page_size));
        params.push(Box::new(i64::from(page_size)));
        params.push(Box::new(offset));
        let rows_refs = to_param_refs(&params);
        let sql = format!(
            "SELECT request_id, provider_id, app_type, model, request_model,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, latency_ms, first_token_ms, COALESCE(duration_ms, latency_ms, 0),
                    status_code, error_message, created_at, is_streaming,
                    route_name, method, path, stream_outcome, reasoning_effort,
                    COALESCE(data_source, 'proxy'), json(usage_metadata), extra_tokens, transport, request_kind,
                    service_tier, compaction_mode, native_tools_used, aux_task, aux_route_source,
                    pricing_tier, upstream_model_name, provider_name, error_category
             FROM proxy_request_logs l
             {where_clause}
             ORDER BY created_at DESC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&sql).map_err(|error| {
            format!("Failed to prepare proxy gateway request log query: {error}")
        })?;
        let rows = stmt
            .query_map(rows_refs.as_slice(), |row| {
                let app_type: String = row.get(2)?;
                let provider_id: String = row.get(1)?;
                let Some(cli_key) = cli_key_from_app_type(&app_type) else {
                    return Ok(None);
                };
                let input_tokens = row.get::<_, i64>(5)?.max(0) as u64;
                let output_tokens = row.get::<_, i64>(6)?.max(0) as u64;
                let cache_read_tokens = row.get::<_, i64>(7)?.max(0) as u64;
                let cache_creation_tokens = row.get::<_, i64>(8)?.max(0) as u64;
                Ok(Some(GatewayRequestLogItem {
                    transport: super::types::GatewayRequestTransport::from_str(&row.get::<_, String>(25)?),
                    request_kind: super::types::GatewayRequestKind::from_str(&row.get::<_, String>(26)?),
                    aux_task: row
                        .get::<_, Option<String>>(30)?
                        .map(|value| CodexAuxTaskKind::from_str(&value)),
                    aux_route_source: row.get(31)?,
                    native_tools_used: parse_native_tools_used(row.get(29)?),
                    stream_outcome: row.get::<_, Option<String>>(20)?.as_deref().and_then(GatewayStreamOutcome::from_str),
                    usage_metadata: row.get::<_, Option<String>>(23)?.and_then(|value| serde_json::from_str(&value).ok()),
                    extra_tokens: row.get::<_, i64>(24)?.max(0) as u64,
                    data_source: row.get(22)?,
                    trace_id: row.get(0)?,
                    cli_key,
                    app_type: Some(app_type.clone()),
                    route_name: row.get(17)?,
                    method: row.get(18)?,
                    path: row.get(19)?,
                    provider_id: provider_id.clone(),
                    provider_name: catalog.resolve_provider_name(
                        &app_type,
                        &provider_id,
                        row.get::<_, Option<String>>(34)?.as_deref(),
                    ),
                    upstream_model_id: row.get(3)?,
                    upstream_model_name: catalog.resolve_upstream_model_name(
                        &provider_id,
                        &row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(33)?.as_deref(),
                    ),
                    reasoning_effort: row.get(21)?,
                    service_tier: row.get(27)?,
                    pricing_tier: row
                        .get::<_, Option<String>>(32)?
                        .filter(|value| !value.trim().is_empty()),
                    compaction_mode: row.get(28)?,
                    requested_model: row.get(4)?,
                    status_code: row.get::<_, i64>(13)?.max(0) as u16,
                    success: {
                        let stream_outcome = row
                            .get::<_, Option<String>>(20)?
                            .filter(|value| !value.trim().is_empty());
                        match stream_outcome
                            .as_deref()
                            .and_then(GatewayStreamOutcome::from_str)
                        {
                            Some(outcome) => outcome.is_success(),
                            None => is_success_status(row.get::<_, i64>(13)?.max(0) as u16),
                        }
                    },
                    error_message: row.get(14)?,
                    error_category: row.get(35)?,
                    created_at: timestamp_to_utc(row.get(15)?),
                    duration_ms: row.get::<_, i64>(12)?.max(0) as u64,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    total_tokens: input_tokens
                        .saturating_add(output_tokens)
                        .saturating_add(cache_read_tokens)
                        .saturating_add(cache_creation_tokens)
                        .saturating_add(row.get::<_, i64>(24)?.max(0) as u64),
                    total_cost_usd: row.get(9)?,
                    is_streaming: row.get::<_, i64>(16)? != 0,
                    first_token_ms: row
                        .get::<_, Option<i64>>(11)?
                        .map(|value| value.max(0) as u64),
                }))
            })
            .map_err(|error| format!("Failed to query proxy gateway request logs: {error}"))?;

        let mut data = Vec::new();
        for row in rows {
            if let Some(item) =
                row.map_err(|error| format!("Failed to read request log row: {error}"))?
            {
                data.push(item);
            }
        }

        Ok(GatewayPaginatedRequestLogs {
            data,
            total,
            page,
            page_size,
        })
    })
}

fn optional_compact_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Compact form of the request's native-tool markers: the canonical kinds the
/// upstream actually invoked, deduped and sorted.
///
/// `None` when nothing was observed, so the column stays `NULL`. Writing `[]`
/// would claim "inspected, nothing ran", which the Gateway cannot know for
/// legacy rows, imported session usage, or a request it rejected locally. Tool
/// kinds are bounded by the collector's own record cap, so no extra limit here.
fn serialize_native_tools_used(tools: &[GatewayNativeToolRecord]) -> Option<String> {
    let mut kinds: Vec<&str> = tools
        .iter()
        .filter(|tool| tool.used)
        .map(|tool| tool.kind.as_str())
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    if kinds.is_empty() {
        return None;
    }
    // A serialization failure would otherwise store an empty string, which the
    // read side cannot distinguish from a real value it failed to parse.
    serde_json::to_string(&kinds).ok()
}

/// Inverse of [`serialize_native_tools_used`]. A malformed or absent value reads
/// as "nothing observed"; this is a display column and must never fail a query.
fn parse_native_tools_used(raw: Option<String>) -> Vec<String> {
    raw.and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
        .unwrap_or_default()
}

pub fn usage_summary(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
) -> Result<GatewayUsageSummary, String> {
    db.with_conn(|conn| {
        let mut params = Vec::<Box<dyn ToSql>>::new();
        let detail_where =
            build_usage_stats_where(start_date, end_date, cli_key, "l", true, include_session, &mut params);
        let refs = to_param_refs(&params);
        let mut summary = conn
            .query_row(
                &format!(
                    "SELECT COALESCE(SUM(usage_request_count), 0),
                            COALESCE(SUM(CAST(total_cost_usd AS REAL)), 0),
                            COALESCE(SUM(input_tokens), 0),
                            COALESCE(SUM(output_tokens), 0),
                            COALESCE(SUM(cache_read_tokens), 0),
                            COALESCE(SUM(cache_creation_tokens), 0),
                            COALESCE(SUM(CASE WHEN (l.stream_outcome = 'completed' OR (l.stream_outcome IS NULL AND l.status_code >= 200 AND l.status_code < 400)) THEN l.usage_request_count ELSE 0 END), 0),
                            COALESCE(SUM(extra_tokens), 0)
                     FROM proxy_request_logs l {detail_where}"
                ),
                refs.as_slice(),
                row_to_summary_accumulator,
            )
            .map_err(|error| format!("Failed to summarize proxy gateway usage: {error}"))?;
        summary.add(rollup_summary(conn, start_date, end_date, cli_key, include_session)?);
        Ok(summary.into_summary())
    })
}

pub fn usage_summary_by_cli(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    include_session: bool,
) -> Result<Vec<GatewayUsageSummaryByCli>, String> {
    let mut items = Vec::new();
    for cli_key in GatewayUsageTool::all() {
        // The agent group is expanded into one row per plugin below; folding
        // every agent into a single `agent:` row would hide their names.
        if cli_key == GatewayUsageTool::Agent {
            continue;
        }
        let summary = usage_summary(
            db,
            start_date,
            end_date,
            Some(&GatewayUsageToolFilter::BuiltIn(cli_key)),
            include_session,
        )?;
        if summary_has_usage(&summary) {
            items.push(GatewayUsageSummaryByCli {
                cli_key,
                app_type: Some(cli_key.as_str().to_string()),
                summary,
            });
        }
    }
    for agent_id in collect_agent_usage_ids(db, start_date, end_date, include_session)? {
        let filter = GatewayUsageToolFilter::Agent(agent_id);
        let summary = usage_summary(db, start_date, end_date, Some(&filter), include_session)?;
        if summary_has_usage(&summary) {
            items.push(GatewayUsageSummaryByCli {
                cli_key: GatewayUsageTool::Agent,
                app_type: Some(filter.as_app_type()),
                summary,
            });
        }
    }
    Ok(items)
}

fn summary_has_usage(summary: &GatewayUsageSummary) -> bool {
    summary.total_requests > 0
        || summary.total_tokens > 0
        || parse_decimal_or_default(&summary.total_cost_usd, Decimal::ZERO) != Decimal::ZERO
}

/// Plugin agent ids that have usage in the request detail or daily rollups.
///
/// The caller turns each id into its own summary row; collapsing them into the
/// wildcard `agent:%` filter would merge unrelated plugins.
fn collect_agent_usage_ids(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    include_session: bool,
) -> Result<BTreeSet<String>, String> {
    let keys =
        db.with_conn(|conn| collect_agent_usage_keys(conn, start_date, end_date, include_session))?;
    Ok(keys
        .into_iter()
        .filter_map(|key| key.strip_prefix("agent:").map(str::to_string))
        .collect())
}

/// `agent:<id>` keys present in either usage table, validated and sorted.
fn collect_agent_usage_keys(
    conn: &Connection,
    start_date: Option<i64>,
    end_date: Option<i64>,
    include_session: bool,
) -> Result<BTreeSet<String>, String> {
    let mut keys = BTreeSet::new();

    let mut params = Vec::<Box<dyn ToSql>>::new();
    let mut conditions = vec!["app_type LIKE 'agent:%'".to_string()];
    if let Some(start) = start_date {
        conditions.push(format!("created_at >= ?{}", params.len() + 1));
        params.push(Box::new(start));
    }
    if let Some(end) = end_date {
        conditions.push(format!("created_at <= ?{}", params.len() + 1));
        params.push(Box::new(end));
    }
    if !include_session {
        conditions.push("COALESCE(data_source, 'proxy') <> 'session'".to_string());
    }
    let detail_sql = format!(
        "SELECT DISTINCT app_type FROM proxy_request_logs WHERE {}",
        conditions.join(" AND ")
    );
    {
        let refs = to_param_refs(&params);
        let mut stmt = conn
            .prepare(&detail_sql)
            .map_err(|error| format!("Failed to prepare agent usage key query: {error}"))?;
        let rows = stmt
            .query_map(refs.as_slice(), |row| row.get::<_, String>(0))
            .map_err(|error| format!("Failed to query agent usage keys: {error}"))?;
        for row in rows {
            let app_type =
                row.map_err(|error| format!("Failed to read agent usage key: {error}"))?;
            if let Some(key) = normalized_agent_usage_key(&app_type) {
                keys.insert(key);
            }
        }
    }

    let mut params = Vec::<Box<dyn ToSql>>::new();
    let mut conditions = vec!["app_type LIKE 'agent:%'".to_string()];
    if let Some(start) = start_date {
        conditions.push(format!(
            "date >= date(?{}, 'unixepoch', 'localtime')",
            params.len() + 1
        ));
        params.push(Box::new(start));
    }
    if let Some(end) = end_date {
        conditions.push(format!(
            "date <= date(?{}, 'unixepoch', 'localtime')",
            params.len() + 1
        ));
        params.push(Box::new(end));
    }
    if !include_session {
        conditions.push(session_usage_rollup_condition(None));
    }
    let rollup_sql = format!(
        "SELECT DISTINCT app_type FROM usage_daily_rollups WHERE {}",
        conditions.join(" AND ")
    );
    {
        let refs = to_param_refs(&params);
        let mut stmt = conn
            .prepare(&rollup_sql)
            .map_err(|error| format!("Failed to prepare agent rollup key query: {error}"))?;
        let rows = stmt
            .query_map(refs.as_slice(), |row| row.get::<_, String>(0))
            .map_err(|error| format!("Failed to query agent rollup keys: {error}"))?;
        for row in rows {
            let app_type =
                row.map_err(|error| format!("Failed to read agent rollup key: {error}"))?;
            if let Some(key) = normalized_agent_usage_key(&app_type) {
                keys.insert(key);
            }
        }
    }
    Ok(keys)
}

/// A valid `agent:<id>` app_type, kept verbatim; anything else is ignored.
fn normalized_agent_usage_key(app_type: &str) -> Option<String> {
    app_type
        .strip_prefix("agent:")
        .filter(|id| crate::plugins::agent_rt::is_valid_agent_id(id))
        .map(|_| app_type.to_string())
}

/// Plugin CLI agents the usage UI can offer as filters.
///
/// Installed agents come first in registration order, named from their
/// manifest. Ids that only exist in historical usage follow: the plugin may be
/// uninstalled, but its statistics must stay visible and selectable under the
/// raw id (`installed = false`, name falls back to the id). An agent whose
/// `gateway.usageGroup` routes its rows into a built-in tool (Antigravity, …)
/// is skipped when it has no `agent:<id>` rows of its own, so it is not also
/// listed as a separate dynamic tool.
pub fn list_dynamic_usage_tools(
    db: &SqliteDbState,
    agents: &[crate::plugins::agent_rt::AgentManifest],
    include_session: bool,
) -> Result<Vec<GatewayDynamicUsageTool>, String> {
    let usage_keys =
        db.with_conn(|conn| collect_agent_usage_keys(conn, None, None, include_session))?;
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for agent in agents {
        if !seen.insert(agent.id.clone()) {
            continue;
        }
        let key = agent.cli_key();
        if let Some(group) = agent.gateway.usage_group.as_deref() {
            if let Some(tool) = builtin_usage_tool_from_app_type(group) {
                if tool != GatewayUsageTool::Agent && !usage_keys.contains(&key) {
                    continue;
                }
            }
        }
        let (zh_name, en_name) = localized_agent_names(agent.name_i18n.as_ref());
        items.push(GatewayDynamicUsageTool {
            has_usage: usage_keys.contains(&key),
            key,
            agent_id: agent.id.clone(),
            name: agent.name.clone(),
            zh_name,
            en_name,
            installed: true,
        });
    }
    for key in &usage_keys {
        let Some(agent_id) = key.strip_prefix("agent:") else {
            continue;
        };
        if !seen.insert(agent_id.to_string()) {
            continue;
        }
        items.push(GatewayDynamicUsageTool {
            key: key.clone(),
            agent_id: agent_id.to_string(),
            name: agent_id.to_string(),
            zh_name: None,
            en_name: None,
            installed: false,
            has_usage: true,
        });
    }
    Ok(items)
}

fn builtin_usage_tool_from_app_type(app_type: &str) -> Option<GatewayUsageTool> {
    GatewayUsageTool::all()
        .into_iter()
        .find(|tool| tool.as_str() == app_type)
}

fn localized_agent_names(
    value: Option<&crate::plugins::agent_rt::AgentLocalizedText>,
) -> (Option<String>, Option<String>) {
    match value {
        Some(crate::plugins::agent_rt::AgentLocalizedText::Localized { zh, en }) => {
            (non_empty_trimmed(zh), non_empty_trimmed(en))
        }
        _ => (None, None),
    }
}

fn non_empty_trimmed(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub fn usage_trends(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
) -> Result<Vec<GatewayUsageTrendPoint>, String> {
    db.with_conn(|conn| {
        let end = end_date.unwrap_or_else(|| Utc::now().timestamp());
        let start = start_date.unwrap_or(end - 24 * 60 * 60);
        let bucket_expr = if end.saturating_sub(start) <= 24 * 60 * 60 {
            "strftime('%Y-%m-%dT%H:00:00', created_at, 'unixepoch', 'localtime')"
        } else {
            "date(created_at, 'unixepoch', 'localtime')"
        };
        let mut trend_map = std::collections::BTreeMap::<String, TrendAccumulator>::new();
        let mut params = Vec::<Box<dyn ToSql>>::new();
        let where_clause = build_usage_stats_where(
            Some(start),
            Some(end),
            cli_key,
            "l",
            true,
            include_session,
            &mut params,
        );
        let refs = to_param_refs(&params);
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {bucket_expr} AS bucket,
                        COALESCE(SUM(usage_request_count), 0),
                        COALESCE(SUM(CAST(total_cost_usd AS REAL)), 0),
                        COALESCE(SUM(input_tokens), 0),
                        COALESCE(SUM(output_tokens), 0),
                        COALESCE(SUM(cache_read_tokens), 0),
                        COALESCE(SUM(cache_creation_tokens), 0),
                        COALESCE(SUM(extra_tokens), 0)
                 FROM proxy_request_logs l
                 {where_clause}
                 GROUP BY bucket
                 ORDER BY bucket ASC"
            ))
            .map_err(|error| format!("Failed to prepare proxy gateway trend query: {error}"))?;
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as u64,
                    row_decimal(row, 2)?,
                    row.get::<_, i64>(3)?.max(0) as u64,
                    row.get::<_, i64>(4)?.max(0) as u64,
                    row.get::<_, i64>(5)?.max(0) as u64,
                    row.get::<_, i64>(6)?.max(0) as u64,
                    row.get::<_, i64>(7)?.max(0) as u64,
                ))
            })
            .map_err(|error| format!("Failed to query proxy gateway trends: {error}"))?;
        for row in rows {
            let (
                bucket,
                request_count,
                total_cost_usd,
                input,
                output,
                cache_read,
                cache_creation,
                extra_tokens,
            ) = row.map_err(|error| format!("Failed to read trend row: {error}"))?;
            trend_map.entry(bucket).or_default().add(
                request_count,
                total_cost_usd,
                input,
                output,
                cache_read,
                cache_creation,
                extra_tokens,
            );
        }
        merge_rollup_trends(conn, &mut trend_map, start, end, cli_key, include_session)?;
        Ok(trend_map
            .into_iter()
            .map(|(date, item)| GatewayUsageTrendPoint {
                date,
                request_count: item.request_count,
                total_cost_usd: format_decimal_cost(item.total_cost_usd),
                total_tokens: item.total_tokens(),
                input_tokens: item.input_tokens,
                output_tokens: item.output_tokens,
                cache_read_tokens: item.cache_read_tokens,
                cache_creation_tokens: item.cache_creation_tokens,
            })
            .collect())
    })
}

pub fn provider_stats(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
) -> Result<Vec<GatewayProviderStats>, String> {
    provider_stats_with_plugin_rows(
        db,
        start_date,
        end_date,
        cli_key,
        include_session,
        &[],
    )
}

pub fn provider_stats_with_plugin_rows(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
    plugin_rows: &[PluginProviderRow],
) -> Result<Vec<GatewayProviderStats>, String> {
    db.with_conn(|conn| {
        let catalog = UsageDisplayCatalog::load(conn, plugin_rows)?;
        let mut stats_map = HashMap::<(String, String), StatsAccumulator>::new();
        let mut stored_provider_names = HashMap::<(String, String), String>::new();
        let mut params = Vec::<Box<dyn ToSql>>::new();
        let where_clause =
            build_usage_stats_where(start_date, end_date, cli_key, "l", true, include_session, &mut params);
        let refs = to_param_refs(&params);
        let mut stmt = conn
            .prepare(&format!(
                "SELECT app_type, provider_id,
                        COALESCE(SUM(usage_request_count), 0),
                        COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens + extra_tokens), 0),
                        COALESCE(SUM(CAST(total_cost_usd AS REAL)), 0),
                        COALESCE(SUM(CASE WHEN (l.stream_outcome = 'completed' OR (l.stream_outcome IS NULL AND l.status_code >= 200 AND l.status_code < 400)) THEN l.usage_request_count ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN COALESCE(l.data_source, 'proxy') = 'proxy' AND l.request_kind = 'request' THEN l.latency_ms ELSE 0 END), 0),
                        COALESCE(SUM(input_tokens), 0),
                        COALESCE(SUM(cache_read_tokens), 0),
                        COALESCE(SUM(cache_creation_tokens), 0),
                        COALESCE(SUM(CASE WHEN COALESCE(l.data_source, 'proxy') = 'proxy' AND l.request_kind = 'request' THEN 1 ELSE 0 END), 0),
                        COALESCE(MAX(NULLIF(TRIM(COALESCE(l.provider_name, '')), '')), '')
                 FROM proxy_request_logs l
                 {where_clause}
                 GROUP BY app_type, provider_id
                 ORDER BY 3 DESC"
            ))
            .map_err(|error| format!("Failed to prepare provider stats query: {error}"))?;
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                let app_type: String = row.get(0)?;
                let provider_id: String = row.get(1)?;
                let request_count = row.get::<_, i64>(2)?.max(0) as u64;
                let success_count = row.get::<_, i64>(5)?.max(0) as u64;
                let latency_weighted_sum = row.get::<_, f64>(6)?.max(0.0);
                Ok((
                    app_type,
                    provider_id,
                    request_count,
                    row.get::<_, i64>(3)?.max(0) as u64,
                    row_decimal(row, 4)?,
                    success_count,
                    latency_weighted_sum,
                    row.get::<_, i64>(7)?.max(0) as u64,
                    row.get::<_, i64>(8)?.max(0) as u64,
                    row.get::<_, i64>(9)?.max(0) as u64,
                    row.get::<_, i64>(10)?.max(0) as u64,
                    row.get::<_, String>(11)?,
                ))
            })
            .map_err(|error| format!("Failed to query provider stats: {error}"))?;
        for row in rows {
            let (
                app_type,
                provider_id,
                request_count,
                total_tokens,
                total_cost,
                success_count,
                latency_weighted_sum,
                input_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                latency_sample_count,
                stored_provider_name,
            ) = row.map_err(|error| format!("Failed to read gateway stats row: {error}"))?;
            let stored_provider_name = stored_provider_name.trim().to_string();
            if !stored_provider_name.is_empty() {
                stored_provider_names
                    .entry((app_type.clone(), provider_id.clone()))
                    .or_insert(stored_provider_name);
            }
            let item = stats_map.entry((app_type, provider_id)).or_default();
            item.add(
                    request_count,
                    success_count,
                    total_tokens,
                    total_cost,
                    latency_weighted_sum,
                    latency_sample_count,
                );
            item.add_input_usage(input_tokens, cache_read_tokens, cache_creation_tokens);
        }
        merge_rollup_provider_stats(conn, &mut stats_map, start_date, end_date, cli_key, include_session)?;
        let mut items = stats_map
            .into_iter()
            .filter_map(|((app_type, provider_id), item)| {
                let cli_key = cli_key_from_app_type(&app_type)?;
                let stored_provider_name = stored_provider_names
                    .get(&(app_type.clone(), provider_id.clone()))
                    .map(String::as_str);
                Some(GatewayProviderStats {
                    cli_key,
                    app_type: Some(app_type.clone()),
                    provider_name: catalog.resolve_provider_name(
                        &app_type,
                        &provider_id,
                        stored_provider_name,
                    ),
                    provider_id,
                    request_count: item.request_count,
                    total_tokens: item.total_tokens,
                    total_cost_usd: format_decimal_cost(item.total_cost_usd),
                    success_rate: percent(item.success_count, item.request_count),
                    avg_latency_ms: item.avg_latency_ms(),
                    cache_hit_rate: item.cache_hit_rate(),
                })
            })
            .collect::<Vec<_>>();
        items.sort_by(|left, right| right.request_count.cmp(&left.request_count));
        Ok(items)
    })
}

/// Aggregate columns shared by every model-stats detail query. Read back via
/// [`ModelStatsRowAggregate::read`] starting right after the grouping columns.
const MODEL_STATS_DETAIL_AGGREGATE_COLUMNS: &str = "\
COALESCE(SUM(usage_request_count), 0),
                        COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens + extra_tokens), 0),
                        COALESCE(SUM(CAST(total_cost_usd AS REAL)), 0),
                        COALESCE(SUM(CASE WHEN COALESCE(l.data_source, 'proxy') = 'proxy' AND l.request_kind = 'request' THEN l.latency_ms ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN COALESCE(l.data_source, 'proxy') = 'proxy' AND l.request_kind = 'request' THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN COALESCE(l.data_source, 'proxy') = 'proxy'
                            AND (l.stream_outcome = 'completed' OR (l.stream_outcome IS NULL AND l.status_code >= 200 AND l.status_code < 400))
                            THEN l.usage_request_count ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN COALESCE(l.data_source, 'proxy') = 'proxy' THEN l.usage_request_count ELSE 0 END), 0),
                        COALESCE(SUM(input_tokens), 0),
                        COALESCE(SUM(cache_read_tokens), 0),
                        COALESCE(SUM(cache_creation_tokens), 0)";

/// Aggregate columns shared by every model-stats rollup query.
const MODEL_STATS_ROLLUP_AGGREGATE_COLUMNS: &str = "\
COALESCE(SUM(r.request_count), 0),
                        COALESCE(SUM(r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_creation_tokens + r.extra_tokens), 0),
                        COALESCE(SUM(CAST(r.total_cost_usd AS REAL)), 0),
                        COALESCE(SUM(r.avg_latency_ms * COALESCE(r.latency_sample_count, r.request_count)), 0),
                        COALESCE(SUM(COALESCE(r.latency_sample_count, r.request_count)), 0),
                        COALESCE(SUM(CASE WHEN r.provider_id != 'session' THEN r.success_count ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN r.provider_id != 'session' THEN r.request_count ELSE 0 END), 0),
                        COALESCE(SUM(r.input_tokens), 0),
                        COALESCE(SUM(r.cache_read_tokens), 0),
                        COALESCE(SUM(r.cache_creation_tokens), 0)";

#[derive(Default)]
struct ModelStatsRowAggregate {
    request_count: u64,
    total_tokens: u64,
    total_cost: Decimal,
    latency_weighted_sum: f64,
    latency_sample_count: u64,
    proxy_success_count: u64,
    proxy_request_count: u64,
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
}

impl ModelStatsRowAggregate {
    fn read(row: &rusqlite::Row<'_>, start: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            request_count: row.get::<_, i64>(start)?.max(0) as u64,
            total_tokens: row.get::<_, i64>(start + 1)?.max(0) as u64,
            total_cost: row_decimal(row, start + 2)?,
            latency_weighted_sum: row.get::<_, f64>(start + 3)?.max(0.0),
            latency_sample_count: row.get::<_, i64>(start + 4)?.max(0) as u64,
            proxy_success_count: row.get::<_, i64>(start + 5)?.max(0) as u64,
            proxy_request_count: row.get::<_, i64>(start + 6)?.max(0) as u64,
            input_tokens: row.get::<_, i64>(start + 7)?.max(0) as u64,
            cache_read_tokens: row.get::<_, i64>(start + 8)?.max(0) as u64,
            cache_creation_tokens: row.get::<_, i64>(start + 9)?.max(0) as u64,
        })
    }

    fn add_to(&self, item: &mut StatsAccumulator) {
        item.add(
            self.request_count,
            0,
            self.total_tokens,
            self.total_cost,
            self.latency_weighted_sum,
            self.latency_sample_count,
        );
        item.add_proxy_success(self.proxy_success_count, self.proxy_request_count);
        item.add_input_usage(
            self.input_tokens,
            self.cache_read_tokens,
            self.cache_creation_tokens,
        );
    }
}

#[derive(Default)]
struct UpstreamBreakdownAccumulator {
    request_count: u64,
    total_tokens: u64,
    total_cost_usd: Decimal,
    stored_upstream_model_name: Option<String>,
    stored_provider_name: Option<String>,
}

impl UpstreamBreakdownAccumulator {
    fn add(&mut self, aggregate: &ModelStatsRowAggregate) {
        self.request_count = self.request_count.saturating_add(aggregate.request_count);
        self.total_tokens = self.total_tokens.saturating_add(aggregate.total_tokens);
        self.total_cost_usd += aggregate.total_cost;
    }
}

#[derive(Default)]
struct RequestedModelGroup {
    stats: StatsAccumulator,
    observed_pricing_model: Option<String>,
    breakdown: HashMap<(String, String), UpstreamBreakdownAccumulator>,
}

#[derive(Default)]
struct UpstreamModelGroupMeta {
    provider_ids: BTreeSet<String>,
    stored_upstream_model_names: BTreeMap<String, String>,
    observed_pricing_model: Option<String>,
}

fn requested_model_detail_expression(alias: &str) -> String {
    format!(
        "CASE WHEN {} THEN {alias}.request_model WHEN {} THEN {alias}.model ELSE 'unknown' END",
        valid_model_column_sql_condition(Some(alias), "request_model"),
        valid_model_column_sql_condition(Some(alias), "model"),
    )
}

fn requested_model_rollup_expression(alias: &str) -> String {
    format!(
        "CASE WHEN {} THEN {alias}.request_model ELSE {alias}.model END",
        valid_model_column_sql_condition(Some(alias), "request_model"),
    )
}

fn resolve_model_stats_pricing(
    conn: &Connection,
    model: &str,
    observed_pricing_model: Option<&str>,
    memo: &mut HashMap<(String, String), Option<ModelPricing>>,
) -> Option<ModelPricing> {
    let observed = observed_pricing_model
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != model)
        .unwrap_or("")
        .to_string();
    memo.entry((model.to_string(), observed.clone()))
        .or_insert_with(|| {
            find_model_pricing(conn, model).or_else(|| {
                (!observed.is_empty())
                    .then(|| find_model_pricing(conn, &observed))
                    .flatten()
            })
        })
        .clone()
}

fn model_stats_pricing_dto(
    model: &str,
    pricing: Option<ModelPricing>,
) -> Option<super::types::ModelPricing> {
    pricing.map(|pricing| super::types::ModelPricing {
        model_id: model.to_string(),
        display_name: model.to_string(),
        input_cost_per_million: pricing.input_cost_per_million.normalize().to_string(),
        output_cost_per_million: pricing.output_cost_per_million.normalize().to_string(),
        cache_read_cost_per_million: pricing.cache_read_cost_per_million.normalize().to_string(),
        cache_creation_cost_per_million: pricing
            .cache_creation_cost_per_million
            .normalize()
            .to_string(),
        context_tiers: pricing.context_tier_dtos(),
    })
}

fn requested_model_display_name(
    catalog: &UsageDisplayCatalog,
    requested_model: &str,
    breakdown: &HashMap<(String, String), UpstreamBreakdownAccumulator>,
) -> Option<String> {
    if let Some(name) = catalog.resolve_requested_model_name(requested_model) {
        return Some(name);
    }
    let mut distinct_upstream_model_ids = BTreeSet::new();
    for (_, upstream_model_id) in breakdown.keys() {
        if !upstream_model_id.is_empty() && upstream_model_id != "unknown" {
            distinct_upstream_model_ids.insert(upstream_model_id.as_str());
        }
    }
    if distinct_upstream_model_ids.len() != 1 {
        return None;
    }
    let upstream_model_id = *distinct_upstream_model_ids.iter().next()?;
    breakdown.keys().find_map(|(provider_id, key)| {
        (key == upstream_model_id)
            .then(|| catalog.channel_model_name(provider_id, upstream_model_id))
            .flatten()
            .map(str::to_string)
    })
}

fn requested_model_stats(
    conn: &Connection,
    catalog: &UsageDisplayCatalog,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
    pricing_memo: &mut HashMap<(String, String), Option<ModelPricing>>,
) -> Result<Vec<GatewayModelStats>, String> {
    let mut groups = HashMap::<(String, String), RequestedModelGroup>::new();

    let mut params = Vec::<Box<dyn ToSql>>::new();
    let where_clause = build_usage_stats_where(
        start_date,
        end_date,
        cli_key,
        "l",
        false,
        include_session,
        &mut params,
    );
    let requested_expr = requested_model_detail_expression("l");
    let refs = to_param_refs(&params);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT l.app_type, {requested_expr} AS requested_model,
                    COALESCE(l.provider_id, ''),
                    COALESCE(l.model, ''),
                    COALESCE(MAX(NULLIF(TRIM(COALESCE(l.upstream_model_name, '')), '')), ''),
                    COALESCE(MAX(NULLIF(TRIM(COALESCE(l.provider_name, '')), '')), ''),
                    MAX(NULLIF(TRIM(COALESCE(l.pricing_model, '')), '')),
                    {MODEL_STATS_DETAIL_AGGREGATE_COLUMNS}
             FROM proxy_request_logs l
             {where_clause}
             GROUP BY l.app_type, requested_model, COALESCE(l.provider_id, ''), COALESCE(l.model, '')"
        ))
        .map_err(|error| format!("Failed to prepare requested model stats query: {error}"))?;
    let rows = stmt
        .query_map(refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                row.get::<_, Option<String>>(6)?.unwrap_or_default(),
                ModelStatsRowAggregate::read(row, 7)?,
            ))
        })
        .map_err(|error| format!("Failed to query requested model stats: {error}"))?;
    for row in rows {
        let (
            app_type,
            requested_model,
            provider_id,
            upstream_model_id,
            stored_upstream_model_name,
            stored_provider_name,
            pricing_model,
            aggregate,
        ) = row.map_err(|error| format!("Failed to read requested model stats row: {error}"))?;
        let group = groups
            .entry((app_type, requested_model))
            .or_default();
        aggregate.add_to(&mut group.stats);
        let pricing_model = pricing_model.trim();
        if !pricing_model.is_empty() && group.observed_pricing_model.is_none() {
            group.observed_pricing_model = Some(pricing_model.to_string());
        }
        let bucket = group
            .breakdown
            .entry((provider_id, upstream_model_id))
            .or_default();
        bucket.add(&aggregate);
        let stored_upstream_model_name = stored_upstream_model_name.trim();
        if !stored_upstream_model_name.is_empty()
            && bucket.stored_upstream_model_name.is_none()
        {
            bucket.stored_upstream_model_name = Some(stored_upstream_model_name.to_string());
        }
        let stored_provider_name = stored_provider_name.trim();
        if !stored_provider_name.is_empty() && bucket.stored_provider_name.is_none() {
            bucket.stored_provider_name = Some(stored_provider_name.to_string());
        }
    }

    let mut rollup_params = Vec::<Box<dyn ToSql>>::new();
    let mut rollup_where = build_rollup_where(
        start_date,
        end_date,
        cli_key,
        Some("r"),
        include_session,
        &mut rollup_params,
    );
    append_static_where_condition(
        &mut rollup_where,
        &format!("r.model != '{COMPACT_ROLLUP_MODEL}'"),
    );
    let rollup_expr = requested_model_rollup_expression("r");
    let rollup_refs = to_param_refs(&rollup_params);
    let mut rollup_stmt = conn
        .prepare(&format!(
            "SELECT r.app_type, {rollup_expr} AS requested_model,
                    COALESCE(r.provider_id, ''),
                    COALESCE(NULLIF(TRIM(r.model), ''), 'unknown'),
                    MAX(NULLIF(TRIM(COALESCE(r.pricing_model, '')), '')),
                    {MODEL_STATS_ROLLUP_AGGREGATE_COLUMNS}
             FROM usage_daily_rollups r
             {rollup_where}
             GROUP BY r.app_type, requested_model, COALESCE(r.provider_id, ''), COALESCE(NULLIF(TRIM(r.model), ''), 'unknown')"
        ))
        .map_err(|error| format!("Failed to prepare requested model stats rollup query: {error}"))?;
    let rollup_rows = rollup_stmt
        .query_map(rollup_refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                ModelStatsRowAggregate::read(row, 5)?,
            ))
        })
        .map_err(|error| format!("Failed to query requested model stats rollups: {error}"))?;
    for row in rollup_rows {
        let (
            app_type,
            requested_model,
            provider_id,
            upstream_model_id,
            pricing_model,
            aggregate,
        ) = row
            .map_err(|error| format!("Failed to read requested model stats rollup row: {error}"))?;
        let group = groups
            .entry((app_type, requested_model))
            .or_default();
        aggregate.add_to(&mut group.stats);
        let pricing_model = pricing_model.trim();
        if !pricing_model.is_empty() && group.observed_pricing_model.is_none() {
            group.observed_pricing_model = Some(pricing_model.to_string());
        }
        group
            .breakdown
            .entry((provider_id, upstream_model_id))
            .or_default()
            .add(&aggregate);
    }

    let mut items = Vec::new();
    for ((app_type, requested_model), group) in groups {
        let Some(cli_key) = cli_key_from_app_type(&app_type) else {
            continue;
        };
        let pricing = resolve_model_stats_pricing(
            conn,
            &requested_model,
            group.observed_pricing_model.as_deref(),
            pricing_memo,
        );
        let display_name =
            requested_model_display_name(catalog, &requested_model, &group.breakdown);
        let mut breakdown = group
            .breakdown
            .into_iter()
            .map(
                |((provider_id, upstream_model_id), bucket)| GatewayModelUpstreamBreakdown {
                    provider_name: catalog.resolve_provider_name(
                        &app_type,
                        &provider_id,
                        bucket.stored_provider_name.as_deref(),
                    ),
                    upstream_model_name: catalog.resolve_upstream_model_name(
                        &provider_id,
                        &upstream_model_id,
                        bucket.stored_upstream_model_name.as_deref(),
                    ),
                    provider_id,
                    upstream_model_id,
                    request_count: bucket.request_count,
                    total_tokens: bucket.total_tokens,
                    total_cost_usd: format_decimal_cost(bucket.total_cost_usd),
                },
            )
            .collect::<Vec<_>>();
        breakdown.sort_by(|left, right| {
            right
                .request_count
                .cmp(&left.request_count)
                .then_with(|| right.total_tokens.cmp(&left.total_tokens))
                .then_with(|| left.provider_id.cmp(&right.provider_id))
                .then_with(|| left.upstream_model_id.cmp(&right.upstream_model_id))
        });
        let pricing_dto = model_stats_pricing_dto(&requested_model, pricing.clone());
        items.push(GatewayModelStats {
            cli_key,
            app_type: Some(app_type),
            model: requested_model,
            model_display_name: display_name,
            upstream_breakdown: breakdown,
            request_count: group.stats.request_count,
            total_tokens: group.stats.total_tokens,
            total_cost_usd: format_decimal_cost(group.stats.total_cost_usd),
            success_rate: group.stats.proxy_success_rate(),
            avg_latency_ms: group.stats.avg_latency_ms(),
            cache_hit_rate: group.stats.cache_hit_rate(),
            has_pricing: pricing.is_some(),
            pricing: pricing_dto,
        });
    }
    Ok(items)
}

fn upstream_model_stats(
    conn: &Connection,
    catalog: &UsageDisplayCatalog,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
    pricing_memo: &mut HashMap<(String, String), Option<ModelPricing>>,
) -> Result<Vec<GatewayModelStats>, String> {
    let mut stats_map = HashMap::<(String, String), StatsAccumulator>::new();
    let mut meta_map = HashMap::<(String, String), UpstreamModelGroupMeta>::new();

    let mut params = Vec::<Box<dyn ToSql>>::new();
    let where_clause = build_usage_stats_where(
        start_date,
        end_date,
        cli_key,
        "l",
        false,
        include_session,
        &mut params,
    );
    let model_expr = model_stats_detail_model_expression("l");
    let refs = to_param_refs(&params);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT l.app_type, {model_expr} AS stats_model,
                    COALESCE(l.provider_id, ''),
                    COALESCE(MAX(NULLIF(TRIM(COALESCE(l.upstream_model_name, '')), '')), ''),
                    MAX(NULLIF(TRIM(COALESCE(l.pricing_model, '')), '')),
                    {MODEL_STATS_DETAIL_AGGREGATE_COLUMNS}
             FROM proxy_request_logs l
             {where_clause}
             GROUP BY l.app_type, stats_model, COALESCE(l.provider_id, '')"
        ))
        .map_err(|error| format!("Failed to prepare model stats query: {error}"))?;
    let rows = stmt
        .query_map(refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                ModelStatsRowAggregate::read(row, 5)?,
            ))
        })
        .map_err(|error| format!("Failed to query model stats: {error}"))?;
    for row in rows {
        let (app_type, model, provider_id, stored_upstream_model_name, pricing_model, aggregate) =
            row.map_err(|error| format!("Failed to read gateway stats row: {error}"))?;
        let key = (app_type, model);
        aggregate.add_to(stats_map.entry(key.clone()).or_default());
        let meta = meta_map.entry(key).or_default();
        meta.provider_ids.insert(provider_id.clone());
        let stored_upstream_model_name = stored_upstream_model_name.trim();
        if !stored_upstream_model_name.is_empty() {
            meta.stored_upstream_model_names
                .entry(provider_id)
                .or_insert_with(|| stored_upstream_model_name.to_string());
        }
        let pricing_model = pricing_model.trim();
        if !pricing_model.is_empty() && meta.observed_pricing_model.is_none() {
            meta.observed_pricing_model = Some(pricing_model.to_string());
        }
    }

    let mut rollup_params = Vec::<Box<dyn ToSql>>::new();
    let mut rollup_where = build_rollup_where(
        start_date,
        end_date,
        cli_key,
        Some("r"),
        include_session,
        &mut rollup_params,
    );
    append_static_where_condition(
        &mut rollup_where,
        &format!("r.model != '{COMPACT_ROLLUP_MODEL}'"),
    );
    let rollup_refs = to_param_refs(&rollup_params);
    let mut rollup_stmt = conn
        .prepare(&format!(
            "SELECT r.app_type, r.model,
                    COALESCE(r.provider_id, ''),
                    MAX(NULLIF(TRIM(COALESCE(r.pricing_model, '')), '')),
                    {MODEL_STATS_ROLLUP_AGGREGATE_COLUMNS}
             FROM usage_daily_rollups r
             {rollup_where}
             GROUP BY r.app_type, r.model, COALESCE(r.provider_id, '')"
        ))
        .map_err(|error| format!("Failed to prepare gateway model rollup query: {error}"))?;
    let rollup_rows = rollup_stmt
        .query_map(rollup_refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                ModelStatsRowAggregate::read(row, 4)?,
            ))
        })
        .map_err(|error| format!("Failed to query gateway model rollups: {error}"))?;
    for row in rollup_rows {
        let (app_type, model, provider_id, pricing_model, aggregate) =
            row.map_err(|error| format!("Failed to read model rollup row: {error}"))?;
        let key = (app_type, model);
        aggregate.add_to(stats_map.entry(key.clone()).or_default());
        let meta = meta_map.entry(key).or_default();
        meta.provider_ids.insert(provider_id);
        let pricing_model = pricing_model.trim();
        if !pricing_model.is_empty() && meta.observed_pricing_model.is_none() {
            meta.observed_pricing_model = Some(pricing_model.to_string());
        }
    }

    let mut items = Vec::new();
    for ((app_type, model), item) in stats_map {
        let Some(cli_key) = cli_key_from_app_type(&app_type) else {
            continue;
        };
        let meta = meta_map
            .remove(&(app_type.clone(), model.clone()))
            .unwrap_or_default();
        let pricing = resolve_model_stats_pricing(
            conn,
            &model,
            meta.observed_pricing_model.as_deref(),
            pricing_memo,
        );
        let display_name = meta
            .provider_ids
            .iter()
            .find_map(|provider_id| {
                catalog
                    .channel_model_name(provider_id, &model)
                    .map(str::to_string)
            })
            .or_else(|| {
                meta.stored_upstream_model_names
                    .values()
                    .map(|name| name.trim())
                    .find(|name| !name.is_empty() && *name != model)
                    .map(str::to_string)
            });
        let pricing_dto = model_stats_pricing_dto(&model, pricing.clone());
        items.push(GatewayModelStats {
            cli_key,
            app_type: Some(app_type),
            model,
            model_display_name: display_name,
            upstream_breakdown: Vec::new(),
            request_count: item.request_count,
            total_tokens: item.total_tokens,
            total_cost_usd: format_decimal_cost(item.total_cost_usd),
            success_rate: item.proxy_success_rate(),
            avg_latency_ms: item.avg_latency_ms(),
            cache_hit_rate: item.cache_hit_rate(),
            has_pricing: pricing.is_some(),
            pricing: pricing_dto,
        });
    }
    Ok(items)
}

pub fn model_stats(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
) -> Result<Vec<GatewayModelStats>, String> {
    model_stats_with_options(
        db,
        start_date,
        end_date,
        cli_key,
        include_session,
        GatewayModelStatsGroupBy::Upstream,
        &[],
    )
}

pub fn model_stats_with_options(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
    group_by: GatewayModelStatsGroupBy,
    plugin_rows: &[PluginProviderRow],
) -> Result<Vec<GatewayModelStats>, String> {
    db.with_conn(|conn| {
        let catalog = UsageDisplayCatalog::load(conn, plugin_rows)?;
        let mut pricing_memo = HashMap::<(String, String), Option<ModelPricing>>::new();
        let mut items = match group_by {
            GatewayModelStatsGroupBy::Requested => requested_model_stats(
                conn,
                &catalog,
                start_date,
                end_date,
                cli_key,
                include_session,
                &mut pricing_memo,
            )?,
            GatewayModelStatsGroupBy::Upstream => upstream_model_stats(
                conn,
                &catalog,
                start_date,
                end_date,
                cli_key,
                include_session,
                &mut pricing_memo,
            )?,
        };
        items.sort_by(|left, right| right.request_count.cmp(&left.request_count));
        Ok(items)
    })
}

/// Project dimension: only imported session usage carries a working directory,
/// so proxy traffic is never counted here — a proxy-only range returns an empty
/// list rather than a single "unknown" row of traffic that has no project.
pub fn project_stats(
    db: &SqliteDbState,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
) -> Result<Vec<super::types::GatewayProjectStats>, String> {
    if !include_session {
        return Ok(Vec::new());
    }
    db.with_conn(|conn| {
        let mut accumulators = HashMap::<String, ProjectAccumulator>::new();

        // Live detail rows carry everything: the session set (for the tokei
        // "sessions" count), the models and the CLI keys.
        let mut params = Vec::<Box<dyn ToSql>>::new();
        let mut conditions = vec![
            "COALESCE(l.data_source, 'proxy') = 'session'".to_string(),
            usage_applicable_detail_condition("l", true),
        ];
        if let Some(start) = start_date {
            conditions.push(format!("l.created_at >= ?{}", params.len() + 1));
            params.push(Box::new(start));
        }
        if let Some(end) = end_date {
            conditions.push(format!("l.created_at <= ?{}", params.len() + 1));
            params.push(Box::new(end));
        }
        if let Some(cli_key) = cli_key {
            push_app_type_filter(&mut conditions, &mut params, "l.app_type", cli_key);
        }
        let where_clause = format!("WHERE {}", conditions.join(" AND "));
        let refs = to_param_refs(&params);
        let mut stmt = conn
            .prepare(&format!(
                "SELECT COALESCE(NULLIF(TRIM(l.project_path), ''), '') AS project_path,
                        COALESCE(l.session_id, ''),
                        l.app_type,
                        COALESCE(NULLIF(TRIM(l.model), ''), 'unknown'),
                        COALESCE(SUM(l.usage_request_count), 0),
                        COALESCE(SUM(l.input_tokens + l.output_tokens + l.cache_read_tokens + l.cache_creation_tokens + l.extra_tokens), 0),
                        COALESCE(SUM(CAST(l.total_cost_usd AS REAL)), 0),
                        MAX(date(l.created_at, 'unixepoch', 'localtime'))
                 FROM proxy_request_logs l
                 {where_clause}
                 GROUP BY project_path, COALESCE(l.session_id, ''), l.app_type,
                          COALESCE(NULLIF(TRIM(l.model), ''), 'unknown')"
            ))
            .map_err(|error| format!("Failed to prepare project stats query: {error}"))?;
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?.max(0) as u64,
                    row.get::<_, i64>(5)?.max(0) as u64,
                    row_decimal(row, 6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(|error| format!("Failed to query project stats: {error}"))?;
        for row in rows {
            let (project, session, app_type, model, requests, tokens, cost, last_active) =
                row.map_err(|error| format!("Failed to read project stats row: {error}"))?;
            let item = accumulators.entry(project).or_default();
            if !session.is_empty() {
                item.sessions.insert(session);
            }
            item.request_count = item.request_count.saturating_add(requests);
            item.total_tokens = item.total_tokens.saturating_add(tokens);
            item.total_cost += cost;
            item.models
                .entry(model)
                .and_modify(|value| *value = value.saturating_add(tokens))
                .or_insert(tokens);
            if let Some(cli_key) = cli_key_from_app_type(&app_type) {
                item.cli_keys.insert(cli_key);
            }
            if let Some(key) = normalized_usage_app_type(&app_type) {
                item.app_types.insert(key);
            }
            item.observe_last_active(last_active);
        }

        merge_project_rollups(conn, &mut accumulators, start_date, end_date, cli_key)?;

        let mut items = accumulators
            .into_iter()
            .map(|(project_path, item)| super::types::GatewayProjectStats {
                project_path,
                session_count: item.sessions.len() as u64,
                request_count: item.request_count,
                total_tokens: item.total_tokens,
                total_cost_usd: format_decimal_cost(item.total_cost),
                // Most tokens wins; among equal totals (every Qoder call
                // reports zero tokens) the alphabetically first name keeps the
                // row stable instead of following hash order.
                top_model: item
                    .models
                    .into_iter()
                    .max_by(|left, right| {
                        left.1
                            .cmp(&right.1)
                            .then_with(|| right.0.cmp(&left.0))
                    })
                    .map(|(model, _)| model)
                    .filter(|model| model != "unknown"),
                cli_keys: {
                    let mut keys = item.cli_keys.into_iter().collect::<Vec<_>>();
                    keys.sort_by_key(|key| key.as_str());
                    keys
                },
                app_types: {
                    let mut keys = item.app_types.into_iter().collect::<Vec<_>>();
                    keys.sort();
                    keys
                },
                last_active: item.last_active,
            })
            .collect::<Vec<_>>();
        items.sort_by(|left, right| {
            right
                .last_active
                .cmp(&left.last_active)
                .then(right.total_tokens.cmp(&left.total_tokens))
        });
        Ok(items)
    })
}

#[derive(Default)]
struct ProjectAccumulator {
    sessions: std::collections::HashSet<String>,
    request_count: u64,
    total_tokens: u64,
    total_cost: Decimal,
    models: HashMap<String, u64>,
    cli_keys: std::collections::HashSet<GatewayUsageTool>,
    app_types: std::collections::HashSet<String>,
    last_active: Option<String>,
}

impl ProjectAccumulator {
    fn observe_last_active(&mut self, candidate: Option<String>) {
        if candidate > self.last_active {
            self.last_active = candidate;
        }
    }
}

/// Archived usage lives only in `usage_daily_rollups`. It has the totals and the
/// model/CLI split but no session ids, so the archived bucket contributes
/// tokens/cost/last-active and can still win the top-model race.
fn merge_project_rollups(
    conn: &Connection,
    accumulators: &mut HashMap<String, ProjectAccumulator>,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
) -> Result<(), String> {
    let mut params = Vec::<Box<dyn ToSql>>::new();
    let mut conditions = vec!["r.provider_id = 'session'".to_string()];
    if let Some(start) = start_date {
        conditions.push(format!(
            "r.date >= date(?{}, 'unixepoch', 'localtime')",
            params.len() + 1
        ));
        params.push(Box::new(start));
    }
    if let Some(end) = end_date {
        conditions.push(format!(
            "r.date <= date(?{}, 'unixepoch', 'localtime')",
            params.len() + 1
        ));
        params.push(Box::new(end));
    }
    if let Some(cli_key) = cli_key {
        push_app_type_filter(&mut conditions, &mut params, "r.app_type", cli_key);
    }
    let where_clause = format!("WHERE {}", conditions.join(" AND "));
    let refs = to_param_refs(&params);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT COALESCE(NULLIF(TRIM(r.project_path), ''), '') AS project_path,
                    r.app_type,
                    COALESCE(NULLIF(TRIM(r.model), ''), 'unknown') AS rollup_model,
                    COALESCE(SUM(r.request_count), 0),
                    COALESCE(SUM(r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_creation_tokens + r.extra_tokens), 0),
                    COALESCE(SUM(CAST(r.total_cost_usd AS REAL)), 0),
                    MAX(r.date)
             FROM usage_daily_rollups r
             {where_clause}
             GROUP BY project_path, r.app_type, rollup_model"
        ))
        .map_err(|error| format!("Failed to prepare project rollup query: {error}"))?;
    let rows = stmt
        .query_map(refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?.max(0) as u64,
                row.get::<_, i64>(4)?.max(0) as u64,
                row_decimal(row, 5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(|error| format!("Failed to query project rollups: {error}"))?;
    for row in rows {
        let (project, app_type, model, requests, tokens, cost, last_active) =
            row.map_err(|error| format!("Failed to read project rollup row: {error}"))?;
        let item = accumulators.entry(project).or_default();
        item.request_count = item.request_count.saturating_add(requests);
        item.total_tokens = item.total_tokens.saturating_add(tokens);
        item.total_cost += cost;
        item.models
            .entry(model)
            .and_modify(|value| *value = value.saturating_add(tokens))
            .or_insert(tokens);
        if let Some(cli_key) = cli_key_from_app_type(&app_type) {
            item.cli_keys.insert(cli_key);
        }
        if let Some(key) = normalized_usage_app_type(&app_type) {
            item.app_types.insert(key);
        }
        item.observe_last_active(last_active);
    }
    Ok(())
}

pub fn data_source_breakdown(
    db: &SqliteDbState,
    input: super::types::DataSourceBreakdownInput,
    include_session: bool,
) -> Result<Vec<super::types::DataSourceBreakdownItem>, String> {
    db.with_conn(|conn| {
        let mut params = Vec::<Box<dyn ToSql>>::new();
        let where_clause = build_stats_where(
            input.start_unix_secs,
            input.end_unix_secs,
            input.cli_key.as_ref(),
            "l",
            include_session,
            &mut params,
        );
        let refs = to_param_refs(&params);
        let mut stmt = conn
            .prepare(&format!(
                "SELECT COALESCE(NULLIF(TRIM(l.data_source), ''), 'proxy') AS data_source,
                        COUNT(*) AS request_count
                 FROM proxy_request_logs l
                 {where_clause}
                 GROUP BY COALESCE(NULLIF(TRIM(l.data_source), ''), 'proxy')
                 ORDER BY request_count DESC"
            ))
            .map_err(|error| format!("Failed to prepare data source breakdown query: {error}"))?;
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as u64,
                ))
            })
            .map_err(|error| format!("Failed to query data source breakdown: {error}"))?;
        let mut items = Vec::new();
        for row in rows {
            let (data_source, request_count) =
                row.map_err(|error| format!("Failed to read data source breakdown row: {error}"))?;
            items.push(super::types::DataSourceBreakdownItem {
                data_source,
                request_count,
            });
        }
        Ok(items)
    })
}

fn merge_rollup_trends(
    conn: &Connection,
    trend_map: &mut std::collections::BTreeMap<String, TrendAccumulator>,
    start: i64,
    end: i64,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
) -> Result<(), String> {
    let mut params = Vec::<Box<dyn ToSql>>::new();
    let where_clause = build_rollup_where(
        Some(start),
        Some(end),
        cli_key,
        Some("r"),
        include_session,
        &mut params,
    );
    let refs = to_param_refs(&params);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT r.date,
                    COALESCE(SUM(r.request_count), 0),
                    COALESCE(SUM(CAST(r.total_cost_usd AS REAL)), 0),
                    COALESCE(SUM(r.input_tokens), 0),
                    COALESCE(SUM(r.output_tokens), 0),
                    COALESCE(SUM(r.cache_read_tokens), 0),
                    COALESCE(SUM(r.cache_creation_tokens), 0),
                    COALESCE(SUM(r.extra_tokens), 0)
             FROM usage_daily_rollups r
             {where_clause}
             GROUP BY r.date
             ORDER BY r.date ASC"
        ))
        .map_err(|error| format!("Failed to prepare gateway rollup trend query: {error}"))?;
    let rows = stmt
        .query_map(refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as u64,
                row_decimal(row, 2)?,
                row.get::<_, i64>(3)?.max(0) as u64,
                row.get::<_, i64>(4)?.max(0) as u64,
                row.get::<_, i64>(5)?.max(0) as u64,
                row.get::<_, i64>(6)?.max(0) as u64,
                row.get::<_, i64>(7)?.max(0) as u64,
            ))
        })
        .map_err(|error| format!("Failed to query gateway rollup trends: {error}"))?;
    for row in rows {
        let (
            date,
            request_count,
            total_cost,
            input,
            output,
            cache_read,
            cache_creation,
            extra_tokens,
        ) = row.map_err(|error| format!("Failed to read gateway rollup trend row: {error}"))?;
        trend_map.entry(date).or_default().add(
            request_count,
            total_cost,
            input,
            output,
            cache_read,
            cache_creation,
            extra_tokens,
        );
    }
    Ok(())
}

fn merge_rollup_provider_stats(
    conn: &Connection,
    stats_map: &mut HashMap<(String, String), StatsAccumulator>,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
) -> Result<(), String> {
    let mut params = Vec::<Box<dyn ToSql>>::new();
    let where_clause = build_rollup_where(
        start_date,
        end_date,
        cli_key,
        Some("r"),
        include_session,
        &mut params,
    );
    let refs = to_param_refs(&params);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT r.app_type, r.provider_id,
                    COALESCE(SUM(r.request_count), 0),
                    COALESCE(SUM(r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_creation_tokens + r.extra_tokens), 0),
                    COALESCE(SUM(CAST(r.total_cost_usd AS REAL)), 0),
                    COALESCE(SUM(r.success_count), 0),
                    COALESCE(SUM(r.avg_latency_ms * COALESCE(r.latency_sample_count, r.request_count)), 0),
                    COALESCE(SUM(r.input_tokens), 0),
                    COALESCE(SUM(r.cache_read_tokens), 0),
                    COALESCE(SUM(r.cache_creation_tokens), 0),
                    COALESCE(SUM(COALESCE(r.latency_sample_count, r.request_count)), 0)
             FROM usage_daily_rollups r
             {where_clause}
             GROUP BY r.app_type, r.provider_id"
        ))
        .map_err(|error| format!("Failed to prepare gateway provider rollup query: {error}"))?;
    let rows = stmt
        .query_map(refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?.max(0) as u64,
                row.get::<_, i64>(3)?.max(0) as u64,
                row_decimal(row, 4)?,
                row.get::<_, i64>(5)?.max(0) as u64,
                row.get::<_, f64>(6)?.max(0.0),
                row.get::<_, i64>(7)?.max(0) as u64,
                row.get::<_, i64>(8)?.max(0) as u64,
                row.get::<_, i64>(9)?.max(0) as u64,
                row.get::<_, i64>(10)?.max(0) as u64,
            ))
        })
        .map_err(|error| format!("Failed to query gateway provider rollups: {error}"))?;
    for row in rows {
        let (
            app_type,
            provider_id,
            request_count,
            total_tokens,
            total_cost,
            success_count,
            latency_weighted_sum,
            input_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            latency_sample_count,
        ) = row.map_err(|error| format!("Failed to read provider rollup row: {error}"))?;
        let item = stats_map.entry((app_type, provider_id)).or_default();
        item.add(
            request_count,
            success_count,
            total_tokens,
            total_cost,
            latency_weighted_sum,
            latency_sample_count,
        );
        item.add_input_usage(input_tokens, cache_read_tokens, cache_creation_tokens);
    }
    Ok(())
}

fn rollup_summary(
    conn: &Connection,
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    include_session: bool,
) -> Result<SummaryAccumulator, String> {
    let mut params: Vec<Box<dyn ToSql>> = Vec::new();
    let where_clause = build_rollup_where(
        start_date,
        end_date,
        cli_key,
        None,
        include_session,
        &mut params,
    );
    let refs = to_param_refs(&params);
    conn.query_row(
        &format!(
            "SELECT COALESCE(SUM(request_count), 0),
                    COALESCE(SUM(CAST(total_cost_usd AS REAL)), 0),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cache_read_tokens), 0),
                    COALESCE(SUM(cache_creation_tokens), 0),
                    COALESCE(SUM(success_count), 0),
                    COALESCE(SUM(extra_tokens), 0)
             FROM usage_daily_rollups {where_clause}"
        ),
        refs.as_slice(),
        row_to_summary_accumulator,
    )
    .map_err(|error| format!("Failed to summarize gateway usage rollups: {error}"))
}

fn row_to_summary_accumulator(row: &rusqlite::Row<'_>) -> rusqlite::Result<SummaryAccumulator> {
    let total_requests = row.get::<_, i64>(0)?.max(0) as u64;
    let input = row.get::<_, i64>(2)?.max(0) as u64;
    let output = row.get::<_, i64>(3)?.max(0) as u64;
    let cache_read = row.get::<_, i64>(4)?.max(0) as u64;
    let cache_creation = row.get::<_, i64>(5)?.max(0) as u64;
    let success_count = row.get::<_, i64>(6)?.max(0) as u64;
    Ok(SummaryAccumulator {
        extra_tokens: row.get::<_, i64>(7)?.max(0) as u64,
        total_requests,
        success_count,
        total_cost_usd: row_decimal(row, 1)?,
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
    })
}

pub(super) fn rollup_and_prune(conn: &Connection, retain_days: i64) -> Result<(), String> {
    if retain_days <= 0 {
        return Ok(());
    }
    let cutoff = local_midnight_cutoff(retain_days)?;
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM proxy_request_logs WHERE created_at < ?1",
            [cutoff],
            |row| row.get(0),
        )
        .map_err(|error| format!("Failed to count old gateway logs: {error}"))?;
    if count == 0 {
        return Ok(());
    }

    let usage_condition = usage_applicable_detail_condition("l", true);
    let rollup_model_expr = rollup_detail_model_expression("l");
    let transaction = conn
        .unchecked_transaction()
        .map_err(|error| format!("Failed to start usage rollup transaction: {error}"))?;
    transaction.execute(
        &format!(
            "INSERT OR REPLACE INTO usage_daily_rollups
            (date, app_type, provider_id, model, request_model, pricing_model, pricing_tier,
             project_path, api_key_id, request_count, success_count,
             input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
             total_cost_usd, avg_latency_ms, latency_sample_count, extra_tokens, credits)
         SELECT
            agg.d, agg.app_type, agg.provider_id, agg.rollup_model,
            agg.request_model, agg.pricing_model, agg.pricing_tier,
            agg.project_path, agg.api_key_id,
            COALESCE(old.request_count, 0) + agg.request_count,
            COALESCE(old.success_count, 0) + agg.success_count,
            COALESCE(old.input_tokens, 0) + agg.input_tokens,
            COALESCE(old.output_tokens, 0) + agg.output_tokens,
            COALESCE(old.cache_read_tokens, 0) + agg.cache_read_tokens,
            COALESCE(old.cache_creation_tokens, 0) + agg.cache_creation_tokens,
            CAST(COALESCE(CAST(old.total_cost_usd AS REAL), 0) + agg.total_cost AS TEXT),
            CASE WHEN COALESCE(old.latency_sample_count, old.request_count, 0) + agg.latency_sample_count > 0
                THEN (COALESCE(old.avg_latency_ms, 0) * COALESCE(old.latency_sample_count, old.request_count, 0)
                      + agg.latency_sum)
                     / (COALESCE(old.latency_sample_count, old.request_count, 0) + agg.latency_sample_count)
                ELSE 0 END,
            COALESCE(old.latency_sample_count, old.request_count, 0) + agg.latency_sample_count,
            COALESCE(old.extra_tokens, 0) + agg.extra_tokens,
            COALESCE(old.credits, 0) + agg.credits
         FROM (
            SELECT date(l.created_at, 'unixepoch', 'localtime') AS d,
                   l.app_type,
                   l.provider_id,
                   {rollup_model_expr} AS rollup_model,
                   COALESCE(l.request_model, '') AS request_model,
                   COALESCE(l.pricing_model, '') AS pricing_model,
                   COALESCE(l.pricing_tier, '') AS pricing_tier,
                   COALESCE(l.project_path, '') AS project_path,
                   COALESCE(l.api_key_id, '') AS api_key_id,
                   SUM(l.usage_request_count) AS request_count,
                   SUM(CASE WHEN (l.stream_outcome = 'completed' OR (l.stream_outcome IS NULL AND l.status_code >= 200 AND l.status_code < 400)) THEN l.usage_request_count ELSE 0 END) AS success_count,
                   COALESCE(SUM(l.input_tokens), 0) AS input_tokens,
                   COALESCE(SUM(l.output_tokens), 0) AS output_tokens,
                   COALESCE(SUM(l.cache_read_tokens), 0) AS cache_read_tokens,
                   COALESCE(SUM(l.cache_creation_tokens), 0) AS cache_creation_tokens,
                   COALESCE(SUM(l.extra_tokens), 0) AS extra_tokens,
                   COALESCE(SUM(l.credits), 0) AS credits,
                   COALESCE(SUM(CAST(l.total_cost_usd AS REAL)), 0) AS total_cost,
                   COALESCE(SUM(CASE WHEN COALESCE(l.data_source, 'proxy') = 'proxy' AND l.request_kind = 'request' THEN l.latency_ms ELSE 0 END), 0) * 1.0 AS latency_sum,
                   SUM(CASE WHEN COALESCE(l.data_source, 'proxy') = 'proxy' AND l.request_kind = 'request' THEN 1 ELSE 0 END) AS latency_sample_count
            FROM proxy_request_logs l
            WHERE l.created_at < ?1
              AND {usage_condition}
            GROUP BY d, l.app_type, l.provider_id, rollup_model, request_model, pricing_model, pricing_tier, project_path, api_key_id
         ) agg
         LEFT JOIN usage_daily_rollups old
            ON old.date = agg.d
            AND old.app_type = agg.app_type
            AND old.provider_id = agg.provider_id
            AND old.model = agg.rollup_model
            AND old.project_path = agg.project_path
            AND old.request_model = agg.request_model
            AND old.pricing_model = agg.pricing_model
            AND old.pricing_tier = agg.pricing_tier
            AND old.api_key_id = agg.api_key_id"
        ),
        [cutoff],
    )
    .map_err(|error| format!("Failed to roll up gateway logs: {error}"))?;
    super::session_import::mark_archived_contributions(&transaction, cutoff)?;
    transaction
        .execute(
            "DELETE FROM proxy_request_logs WHERE created_at < ?1",
            [cutoff],
        )
        .map_err(|error| format!("Failed to prune gateway logs: {error}"))?;
    transaction
        .commit()
        .map_err(|error| format!("Failed to commit usage rollup: {error}"))
}

fn maybe_rollup_and_prune(conn: &Connection, retain_days: i64) -> Result<(), String> {
    if retain_days <= 0 {
        return Ok(());
    }
    let guard = LAST_ROLLUP_PRUNE_AT.get_or_init(|| Mutex::new(None));
    let mut last_run = guard
        .lock()
        .map_err(|_| "Gateway rollup throttle lock poisoned".to_string())?;
    let should_run = last_run
        .map(|instant| instant.elapsed() >= StdDuration::from_secs(ROLLUP_THROTTLE_SECONDS))
        .unwrap_or(true);
    if !should_run {
        return Ok(());
    }
    let result = rollup_and_prune(conn, retain_days);
    // Failed attempts are throttled too, so one maintenance failure does not
    // repeat on every live request. The next interval retries it.
    *last_run = Some(Instant::now());
    result
}

fn local_midnight_cutoff(retain_days: i64) -> Result<i64, String> {
    let target_day = Local::now()
        .checked_sub_signed(Duration::days(retain_days))
        .ok_or_else(|| "Gateway log retention cutoff overflow".to_string())?
        .date_naive();
    let next_day = target_day
        .succ_opt()
        .ok_or_else(|| "Gateway log retention next day overflow".to_string())?;
    let midnight = next_day
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| "Gateway log retention midnight overflow".to_string())?;
    let local_time = Local
        .from_local_datetime(&midnight)
        .earliest()
        .ok_or_else(|| "Gateway log retention local time is invalid".to_string())?;
    Ok(local_time.timestamp())
}

fn build_detail_where(
    filters: &GatewayRequestLogFilters,
    catalog: &UsageDisplayCatalog,
    include_session: bool,
    params: &mut Vec<Box<dyn ToSql>>,
) -> Result<String, String> {
    let mut conditions = Vec::new();
    if !include_session {
        // The display toggle wins over an explicit session source filter, so a
        // disabled toggle turns that filter into a real empty state.
        conditions.push(session_usage_detail_condition("l"));
    }
    if let Some(source) = filters.data_source.as_deref() {
        if !matches!(source, "proxy" | "session") {
            return Err("Unsupported usage data source".into());
        }
        push_condition(
            &mut conditions,
            params,
            "COALESCE(l.data_source, 'proxy')",
            source.to_string(),
        );
    }
    if let Some(cli_key) = filters.cli_key.as_ref() {
        push_app_type_filter(&mut conditions, params, "l.app_type", cli_key);
    }
    if let Some(status_code) = filters.status_code {
        conditions.push("COALESCE(l.data_source, 'proxy') = 'proxy'".to_string());
        push_condition(
            &mut conditions,
            params,
            "l.status_code",
            i64::from(status_code),
        );
    }
    if let Some(start) = filters.start_date {
        conditions.push(format!("l.created_at >= ?{}", params.len() + 1));
        params.push(Box::new(start));
    }
    if let Some(end) = filters.end_date {
        conditions.push(format!("l.created_at <= ?{}", params.len() + 1));
        params.push(Box::new(end));
    }
    if let Some(model) = filters
        .model
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let needle = model.to_ascii_lowercase();
        let pattern = format!("%{model}%");
        let mut parts = Vec::new();
        for column in ["l.model", "l.request_model", "l.upstream_model_name"] {
            params.push(Box::new(pattern.clone()));
            parts.push(format!("{column} LIKE ?{}", params.len()));
        }
        for ((provider_id, model_key), alias) in catalog.channel_model_names.iter() {
            if !alias.to_ascii_lowercase().contains(&needle) {
                continue;
            }
            params.push(Box::new(provider_id.clone()));
            let provider_placeholder = params.len();
            params.push(Box::new(model_key.clone()));
            let model_placeholder = params.len();
            parts.push(format!(
                "(l.provider_id = ?{provider_placeholder} AND l.model = ?{model_placeholder})"
            ));
        }
        for (model_id, display_name) in catalog.route_display_names.iter() {
            if !display_name.to_ascii_lowercase().contains(&needle) {
                continue;
            }
            params.push(Box::new(model_id.clone()));
            parts.push(format!("l.request_model = ?{}", params.len()));
        }
        conditions.push(format!("({})", parts.join(" OR ")));
    }
    if let Some(provider_name) = filters
        .provider_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let needle = provider_name.to_ascii_lowercase();
        let mut exact_matches = Vec::new();
        let mut agent_provider_ids = Vec::new();
        for ((app_type, provider_id), name) in catalog.provider_names.iter() {
            if !name.to_ascii_lowercase().contains(&needle) {
                continue;
            }
            if app_type == AGENT_ANY_APP_TYPE {
                agent_provider_ids.push(provider_id.clone());
            } else {
                exact_matches.push((app_type.clone(), provider_id.clone()));
            }
        }
        exact_matches.sort();
        exact_matches.dedup();
        agent_provider_ids.sort();
        agent_provider_ids.dedup();
        let mut parts = Vec::new();
        parts.push(format!("LOWER(l.provider_id) LIKE ?{}", params.len() + 1));
        parts.push(format!(
            "LOWER(COALESCE(l.provider_name, '')) LIKE ?{}",
            params.len() + 1
        ));
        parts.push(format!(
            "LOWER(COALESCE(json_extract(l.usage_metadata, '$.native_provider'), '')) LIKE ?{}",
            params.len() + 1
        ));
        params.push(Box::new(format!("%{needle}%")));
        for (app_type, provider_id) in exact_matches {
            parts.push(format!(
                "(l.app_type = ?{} AND l.provider_id = ?{})",
                params.len() + 1,
                params.len() + 2
            ));
            params.push(Box::new(app_type));
            params.push(Box::new(provider_id));
        }
        // Agent providers may write under their manifest `usageGroup` instead
        // of `agent:<id>`, so the fallback entry only constrains the provider.
        for provider_id in agent_provider_ids {
            parts.push(format!("l.provider_id = ?{}", params.len() + 1));
            params.push(Box::new(provider_id));
        }
        conditions.push(format!("({})", parts.join(" OR ")));
    }
    if filters.exclude_model_list.unwrap_or(false) {
        conditions.push(format!("NOT {}", model_list_request_sql_condition("l")));
    }
    if filters.only_failed.unwrap_or(false) {
        // Surface only failed requests. A request counts as failed when its
        // HTTP status is non-2xx/3xx, OR its recorded stream outcome is one of
        // the non-success terminal verdicts (incomplete/failed/canceled). This
        // catches mid-stream failures on an already-written 200 that the old
        // status-code-only filter missed.
        let param_index = params.len() + 1;
        params.push(Box::new("incomplete".to_string()));
        params.push(Box::new("failed".to_string()));
        params.push(Box::new("canceled".to_string()));
        conditions.push(format!(
            "((COALESCE(l.stream_outcome, '') NOT IN ('completed', 'incomplete', 'failed', 'canceled') AND (l.status_code < 200 OR l.status_code >= 400)) OR l.stream_outcome IN (?{param_index}, ?{}, ?{})) AND COALESCE(l.error_category, '') <> 'websocket_fallback'",
            param_index + 1,
            param_index + 2,
        ));
    }

    if conditions.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("WHERE {}", conditions.join(" AND ")))
    }
}

fn build_stats_where(
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    alias: &str,
    include_session: bool,
    params: &mut Vec<Box<dyn ToSql>>,
) -> String {
    let mut conditions = build_stats_conditions(start_date, end_date, cli_key, alias, params);
    if !include_session {
        conditions.push(session_usage_detail_condition(alias));
    }
    format_where_clause(conditions)
}

/// Imported session rows are identified by `data_source`; proxy rows that
/// upgraded a session placeholder rewrite this column, so it stays authoritative.
fn session_usage_detail_condition(alias: &str) -> String {
    format!("COALESCE({alias}.data_source, 'proxy') <> 'session'")
}

/// Rollups do not carry `data_source`, but every imported session row keeps the
/// reserved provider id `session` (legacy imports included), and proxy rows
/// always carry a real provider id, so this column separates the two sources.
fn session_usage_rollup_condition(alias: Option<&str>) -> String {
    let prefix = alias.map(|value| format!("{value}.")).unwrap_or_default();
    format!("{prefix}provider_id <> 'session'")
}

/// Locally rejected requests that never routed to an upstream channel keep the
/// placeholder provider id `unknown` (or an empty legacy value). They remain in
/// request logs for diagnosis, but must stay out of usage statistics and the
/// daily rollup archive.
fn routed_provider_sql_condition(alias: Option<&str>) -> String {
    let prefix = alias.map(|value| format!("{value}.")).unwrap_or_default();
    format!("LOWER(TRIM(COALESCE({prefix}provider_id, ''))) NOT IN ('', 'unknown')")
}

fn build_usage_stats_where(
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    alias: &str,
    include_compact: bool,
    include_session: bool,
    params: &mut Vec<Box<dyn ToSql>>,
) -> String {
    let mut conditions = build_stats_conditions(start_date, end_date, cli_key, alias, params);
    conditions.push(usage_applicable_detail_condition(alias, include_compact));
    if !include_session {
        conditions.push(session_usage_detail_condition(alias));
    }
    format_where_clause(conditions)
}

fn build_stats_conditions(
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    alias: &str,
    params: &mut Vec<Box<dyn ToSql>>,
) -> Vec<String> {
    let mut conditions = Vec::new();
    if let Some(start) = start_date {
        conditions.push(format!("{alias}.created_at >= ?{}", params.len() + 1));
        params.push(Box::new(start));
    }
    if let Some(end) = end_date {
        conditions.push(format!("{alias}.created_at <= ?{}", params.len() + 1));
        params.push(Box::new(end));
    }
    if let Some(cli_key) = cli_key {
        push_app_type_filter(&mut conditions, params, &format!("{alias}.app_type"), cli_key);
    }
    conditions
}

fn format_where_clause(conditions: Vec<String>) -> String {
    if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    }
}

fn append_static_where_condition(where_clause: &mut String, condition: &str) {
    if where_clause.trim().is_empty() {
        *where_clause = format!("WHERE {condition}");
    } else {
        where_clause.push_str(" AND ");
        where_clause.push_str(condition);
    }
}

fn build_rollup_where(
    start_date: Option<i64>,
    end_date: Option<i64>,
    cli_key: Option<&GatewayUsageToolFilter>,
    alias: Option<&str>,
    include_session: bool,
    params: &mut Vec<Box<dyn ToSql>>,
) -> String {
    let prefix = alias.map(|value| format!("{value}.")).unwrap_or_default();
    let mut conditions = Vec::new();
    if let Some(start) = start_date {
        conditions.push(format!(
            "{prefix}date >= date(?{}, 'unixepoch', 'localtime')",
            params.len() + 1
        ));
        params.push(Box::new(start));
    }
    if let Some(end) = end_date {
        conditions.push(format!(
            "{prefix}date <= date(?{}, 'unixepoch', 'localtime')",
            params.len() + 1
        ));
        params.push(Box::new(end));
    }
    if let Some(cli_key) = cli_key {
        push_app_type_filter(&mut conditions, params, &format!("{prefix}app_type"), cli_key);
    }
    // Native imports have a reserved provider identity even when their
    // transcript does not record a model name. Rollups retain that identity.
    conditions.push(format!(
        "({} OR {prefix}provider_id = 'session')",
        valid_model_sql_condition(alias)
    ));
    if !include_session {
        conditions.push(session_usage_rollup_condition(alias));
    }
    conditions.push(routed_provider_sql_condition(alias));
    format_where_clause(conditions)
}

fn usage_applicable_detail_condition(alias: &str, include_compact: bool) -> String {
    let valid_model = format!(
        "({} OR {alias}.data_source = 'session')",
        valid_detail_model_sql_condition(alias)
    );
    let ordinary = if include_compact {
        format!(
            "({valid_model} OR {})",
            compact_request_sql_condition(alias)
        )
    } else {
        valid_model
    };
    format!(
        "(({alias}.request_kind = 'request' AND {ordinary}) OR ({alias}.request_kind = 'websocket_warmup' AND ({alias}.input_tokens + {alias}.output_tokens + {alias}.cache_read_tokens + {alias}.cache_creation_tokens) > 0)) AND ({alias}.data_source = 'session' OR {})",
        routed_provider_sql_condition(Some(alias))
    )
}

fn valid_detail_model_sql_condition(alias: &str) -> String {
    format!(
        "({} OR {})",
        valid_model_column_sql_condition(Some(alias), "model"),
        valid_model_column_sql_condition(Some(alias), "request_model")
    )
}

fn model_stats_detail_model_expression(alias: &str) -> String {
    format!(
        "CASE WHEN {} THEN {alias}.model ELSE COALESCE({alias}.request_model, 'unknown') END",
        valid_model_column_sql_condition(Some(alias), "model")
    )
}

fn rollup_detail_model_expression(alias: &str) -> String {
    format!(
        "CASE WHEN {} THEN {alias}.model \
         WHEN {} THEN {alias}.request_model \
         WHEN {alias}.data_source = 'session' THEN 'unknown' \
         ELSE '{COMPACT_ROLLUP_MODEL}' END",
        valid_model_column_sql_condition(Some(alias), "model"),
        valid_model_column_sql_condition(Some(alias), "request_model")
    )
}

fn valid_model_sql_condition(alias: Option<&str>) -> String {
    format!(
        "({} OR {})",
        valid_model_column_sql_condition(alias, "model"),
        compact_rollup_model_sql_condition(alias)
    )
}

fn valid_model_column_sql_condition(alias: Option<&str>, column: &str) -> String {
    let column_ref = alias
        .map(|alias| format!("{alias}.{column}"))
        .unwrap_or_else(|| column.to_string());
    format!("LOWER(TRIM(COALESCE({column_ref}, ''))) NOT IN ('', 'unknown', 'null', 'none')")
}

fn compact_rollup_model_sql_condition(alias: Option<&str>) -> String {
    let column_ref = alias
        .map(|alias| format!("{alias}.model"))
        .unwrap_or_else(|| "model".to_string());
    format!("{column_ref} = '{COMPACT_ROLLUP_MODEL}'")
}

fn compact_request_sql_condition(alias: &str) -> String {
    format!(
        "(UPPER(TRIM(COALESCE({alias}.method, ''))) = 'POST' \
         AND (LOWER(COALESCE({alias}.path, '')) LIKE '%/responses/compact' \
              OR LOWER(COALESCE({alias}.path, '')) LIKE '%/responses/compact?%'))"
    )
}

/// Matches gateway "model list" requests: GET/HEAD to .../models or .../models:listModels.
/// Keep this aligned with frontend `gatewayRequestDisplayKind` modelList detection.
fn model_list_request_sql_condition(alias: &str) -> String {
    // Strip query string and trailing slashes, then require the final segment to be
    // `models` or `models:listmodels` (case-insensitive).
    let path_only = format!(
        "RTRIM( \
           CASE \
             WHEN INSTR(LOWER(COALESCE({alias}.path, '')), '?') > 0 \
               THEN SUBSTR(LOWER(COALESCE({alias}.path, '')), 1, INSTR(LOWER(COALESCE({alias}.path, '')), '?') - 1) \
             ELSE LOWER(TRIM(COALESCE({alias}.path, ''))) \
           END, \
           '/' \
         )"
    );
    format!(
        "(UPPER(TRIM(COALESCE({alias}.method, ''))) IN ('GET', 'HEAD') \
         AND ( \
           {path_only} = 'models' \
           OR {path_only} LIKE '%/models' \
           OR {path_only} = 'models:listmodels' \
           OR {path_only} LIKE '%/models:listmodels' \
         ))"
    )
}

fn push_condition<T: ToSql + 'static>(
    conditions: &mut Vec<String>,
    params: &mut Vec<Box<dyn ToSql>>,
    field: &str,
    value: T,
) {
    conditions.push(format!("{field} = ?{}", params.len() + 1));
    params.push(Box::new(value));
}

/// Filter a usage table by the selected tool.
///
/// Plugin CLI agents write `app_type = "agent:<id>"` (or a manifest
/// `usage_group`). A static `IN (...)` cannot match every agent id, so the
/// agent group uses a prefix match; one exact plugin agent is matched by value.
fn push_app_type_filter(
    conditions: &mut Vec<String>,
    params: &mut Vec<Box<dyn ToSql>>,
    column: &str,
    tool: &GatewayUsageToolFilter,
) {
    match tool {
        GatewayUsageToolFilter::Agent(id) => {
            params.push(Box::new(format!("agent:{id}")));
            conditions.push(format!("{column} = ?{}", params.len()));
        }
        GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Agent) => {
            conditions.push(format!("{column} LIKE 'agent:%'"));
        }
        GatewayUsageToolFilter::BuiltIn(tool) => {
            let values = app_type_filter_values(*tool);
            let placeholders = values
                .iter()
                .map(|value| {
                    params.push(Box::new(value.to_string()));
                    format!("?{}", params.len())
                })
                .collect::<Vec<_>>()
                .join(", ");
            conditions.push(format!("{column} IN ({placeholders})"));
        }
    }
}

/// Resolve `(app_type, provider_id) -> display name` for the usage tables.
///
/// One query over the shared `cli_provider` table, keyed by `cli_key`. The
/// `app_type` spelling is not always the `cli_key` spelling — the gateway files
/// WorkBuddy's proxy rows under its takeover key `workbuddy_desktop` — so the
/// mapping stays explicit. A missing row means those requests lose their name
/// and, for some readers, disappear from the list entirely.
fn load_provider_names(conn: &Connection) -> Result<ProviderNameMap, String> {
    let mut names = HashMap::new();
    let mut stmt = conn
        .prepare("SELECT cli_key, id, json_extract(data, '$.name') FROM cli_provider")
        .map_err(|error| format!("Failed to prepare provider name query: {error}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|error| format!("Failed to query provider names: {error}"))?;
    for row in rows {
        let (cli_key, id, name) =
            row.map_err(|error| format!("Failed to read provider name row: {error}"))?;
        let Some(name) = name
            .map(|value| value.trim().to_string())
            .filter(|v| !v.is_empty())
        else {
            continue;
        };
        if cli_key.starts_with("agent:") {
            // Agent providers are indexed under their exact dynamic app_type
            // and under a fallback that ignores a manifest `usageGroup`, so
            // grouped request rows still resolve the name.
            names.insert((cli_key.clone(), id.clone()), name.clone());
            names.insert((AGENT_ANY_APP_TYPE.to_string(), id), name);
            continue;
        }
        let Some(app_type) = app_type_for_provider_cli_key(&cli_key) else {
            continue;
        };
        names.insert((app_type.to_string(), id), name);
    }
    load_opencode_provider_names(conn, &mut names)?;
    load_custom_channel_provider_names(conn, &mut names)?;
    Ok(names)
}

/// Resolve a provider display name from the usage maps.
///
/// An exact `(app_type, provider_id)` entry always wins; agent providers then
/// fall back to the `usageGroup`-agnostic entry.
fn lookup_provider_name<'a>(
    names: &'a ProviderNameMap,
    app_type: &str,
    provider_id: &str,
) -> Option<&'a str> {
    if let Some(name) = names.get(&(app_type.to_string(), provider_id.to_string())) {
        return Some(name);
    }
    // The Antigravity App/CLI plugins share one official provider scope. Their
    // agents may declare a `usageGroup` of `antigravity`, so the usage row's
    // app_type is the native spelling while the provider lives in
    // `agent:antigravity`.
    if app_type == "antigravity" {
        if let Some(name) = names.get(&("agent:antigravity".to_string(), provider_id.to_string())) {
            return Some(name);
        }
    }
    names
        .get(&(AGENT_ANY_APP_TYPE.to_string(), provider_id.to_string()))
        .map(String::as_str)
}

/// `cli_provider.cli_key` -> the `app_type` its proxy rows are written under.
///
/// `None` for a CLI that cannot serve gateway traffic; its providers are then
/// simply not indexed, which is correct because no request row can name them.
pub(crate) fn app_type_for_provider_cli_key(cli_key: &str) -> Option<&'static str> {
    match cli_key {
        "claude" => Some("claude"),
        "claude_desktop" => Some("claude_desktop"),
        "codex" => Some("codex"),
        "gemini" => Some("gemini"),
        "antigravity" => Some("antigravity"),
        "grok" => Some("grok"),
        "kimi" => Some("kimi"),
        // Without this arm, ZCode request rows already in the database are
        // silently dropped from the list and the statistics.
        "zcode" => Some("zcode"),
        // The WorkBuddy family files proxy rows under its takeover keys, which
        // differ from its native-session keys; using the takeover spelling here
        // keeps `provider_name` populated for gateway-served requests.
        "workbuddy" => Some("workbuddy_desktop"),
        "codebuddy" => Some("codebuddy_cli"),
        _ => None,
    }
}

fn load_opencode_provider_names(
    conn: &Connection,
    names: &mut ProviderNameMap,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(
            "SELECT json_extract(data, '$.provider_id'),
                    json_extract(data, '$.provider_config.name')
             FROM cli_config
             WHERE cli_key = 'opencode' AND kind = 'favorite_provider'",
        )
        .map_err(|error| format!("Failed to prepare OpenCode provider name query: {error}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })
        .map_err(|error| format!("Failed to query OpenCode provider names: {error}"))?;
    for row in rows {
        let (provider_id, name) =
            row.map_err(|error| format!("Failed to read OpenCode provider name row: {error}"))?;
        let Some(provider_id) = provider_id
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        if let Some(name) = name
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            names.insert(("opencode".to_string(), provider_id), name);
        }
    }
    Ok(())
}

/// Index user-defined custom channels (`plugin_entity` / `custom_channel`) in
/// the app-type-agnostic slot so requests routed through them from any CLI
/// resolve their display name in lists, statistics, and name filters.
fn load_custom_channel_provider_names(
    conn: &Connection,
    names: &mut ProviderNameMap,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, json_extract(data, '$.name')
             FROM plugin_entity
             WHERE kind = ?1",
        )
        .map_err(|error| format!("Failed to prepare custom channel name query: {error}"))?;
    let rows = stmt
        .query_map(
            [crate::db::schema::PluginEntityKind::CustomChannel.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .map_err(|error| format!("Failed to query custom channel names: {error}"))?;
    for row in rows {
        let (channel_id, name) =
            row.map_err(|error| format!("Failed to read custom channel name row: {error}"))?;
        let channel_id = channel_id.trim();
        if channel_id.is_empty() {
            continue;
        }
        let Some(name) = name
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        names
            .entry((AGENT_ANY_APP_TYPE.to_string(), channel_id.to_string()))
            .or_insert(name);
    }
    Ok(())
}

/// Maps an `app_type` column value back to a usage tool.
///
/// Two writers share this column: proxy requests store
/// `GatewayCliKey::as_str()`, native-session imports store
/// `GatewayUsageTool::as_str()`. Usually the two strings are identical, so one
/// lookup serves both. The WorkBuddy family is the exception — their takeover
/// keys are `workbuddy_desktop` / `codebuddy_cli`, deliberately distinct from
/// the native-session keys `workbuddy` / `codebuddy` so the two row kinds stay
/// tellable apart in the table. Both belong to the same reported tool, so the
/// takeover spelling is folded back onto it here; without this the gateway's
/// own requests for those CLIs would be dropped from every list and statistic.
pub(crate) fn cli_key_from_app_type(app_type: &str) -> Option<GatewayUsageTool> {
    if let Some(tool) = GatewayUsageTool::all()
        .into_iter()
        .find(|tool| tool.as_str() == app_type)
    {
        return Some(tool);
    }
    if app_type.starts_with("agent:") {
        return Some(GatewayUsageTool::Agent);
    }
    match app_type {
        "workbuddy_desktop" => Some(GatewayUsageTool::Workbuddy),
        "codebuddy_cli" => Some(GatewayUsageTool::Codebuddy),
        _ => None,
    }
}

/// Normalize a stored `app_type` into the key the UI can filter on.
///
/// A valid plugin agent keeps its exact `agent:<id>`; built-in spellings fold
/// back onto `GatewayUsageTool::as_str()` (so `workbuddy_desktop` becomes
/// `workbuddy`). Unknown or malformed agent ids are skipped instead of being
/// reported as the generic `agent` bucket.
fn normalized_usage_app_type(app_type: &str) -> Option<String> {
    if let Some(id) = app_type.strip_prefix("agent:") {
        return crate::plugins::agent_rt::is_valid_agent_id(id)
            .then(|| app_type.to_string());
    }
    match cli_key_from_app_type(app_type) {
        Some(GatewayUsageTool::Agent) | None => None,
        Some(tool) => Some(tool.as_str().to_string()),
    }
}

/// Inverse of `cli_key_from_app_type` for WHERE clauses: every `app_type`
/// spelling a filter on `tool` must match.
///
/// The WorkBuddy family stores two spellings for one reported tool — native
/// transcripts write `workbuddy` / `codebuddy`, takeover proxy rows write
/// `workbuddy_desktop` / `codebuddy_cli`. Filtering by only `tool.as_str()`
/// hides every proxied request from the statistics and request pages.
///
/// `GatewayUsageTool::Agent` is intentionally absent: its ids are dynamic and
/// matched by `push_app_type_filter` with `LIKE 'agent:%'` instead.
pub(crate) fn app_type_filter_values(tool: GatewayUsageTool) -> Vec<&'static str> {
    match tool {
        GatewayUsageTool::Workbuddy => vec!["workbuddy", "workbuddy_desktop"],
        GatewayUsageTool::Codebuddy => vec!["codebuddy", "codebuddy_cli"],
        other => vec![other.as_str()],
    }
}

fn timestamp_to_utc(timestamp: i64) -> chrono::DateTime<Utc> {
    Utc.timestamp_opt(timestamp, 0)
        .single()
        .unwrap_or_else(|| Utc.timestamp_opt(0, 0).single().unwrap())
}

fn is_success_status(status_code: u16) -> bool {
    (200..400).contains(&status_code)
}

fn percent(numerator: u64, denominator: u64) -> f32 {
    if denominator == 0 {
        0.0
    } else {
        ((numerator as f64 / denominator as f64) * 1000.0).round() as f32 / 10.0
    }
}

fn to_param_refs(params: &[Box<dyn ToSql>]) -> Vec<&dyn ToSql> {
    params.iter().map(|param| param.as_ref()).collect()
}

const MAX_DB_ERROR_MESSAGE_CHARS: usize = 4096;

fn truncate_error_message_for_db(message: &str) -> String {
    let mut chars = message.chars();
    let prefix: String = chars.by_ref().take(MAX_DB_ERROR_MESSAGE_CHARS).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

fn calculate_cost_with_1h(
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cache_creation_1h_tokens: u64,
    rates: &EffectivePricingRates,
) -> CostBreakdown {
    // Anthropic's 5m cache write is 1.25x input and 1h cache write is 2x input.
    // The pricing table stores the 5m cache-write rate, so the 1h subset is
    // billed at 1.6x that rate (cc-switch 533055bb).
    let capped_1h = cache_creation_1h_tokens.min(cache_creation_tokens);
    let standard_creation = cache_creation_tokens.saturating_sub(capped_1h);
    let cache_creation_cost_usd = (Decimal::from(standard_creation)
        + Decimal::from(capped_1h) * Decimal::new(16, 1))
        * rates.cache_creation_cost_per_million
        / Decimal::from(1_000_000_u64);
    CostBreakdown {
        input_cost_usd: token_cost(input_tokens, rates.input_cost_per_million),
        output_cost_usd: token_cost(output_tokens, rates.output_cost_per_million),
        cache_read_cost_usd: token_cost(cache_read_tokens, rates.cache_read_cost_per_million),
        cache_creation_cost_usd,
    }
}

fn token_cost(tokens: u64, cost_per_million: Decimal) -> Decimal {
    Decimal::from(tokens) * cost_per_million / Decimal::from(1_000_000_u64)
}

pub(super) fn format_decimal_cost(value: Decimal) -> String {
    format!("{:.6}", value.round_dp(6))
}

#[derive(Debug, Clone, Default)]
pub(super) struct SessionPricingResult {
    pub(super) cost: CostBreakdown,
    pub(super) pricing_model: Option<String>,
    pub(super) pricing_tier: Option<String>,
}

/// Kept with its original signature for existing callers/tests; prices one
/// session-style token summary with context tiers enabled.
#[allow(dead_code)]
pub(super) fn calculate_session_costs(
    conn: &Connection,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
) -> CostBreakdown {
    calculate_session_costs_with_1h(
        conn,
        model,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        0,
    )
}

/// Kept with its original signature for existing callers/tests; prices one
/// session-style token summary with context tiers enabled.
#[allow(dead_code)]
pub(super) fn calculate_session_costs_with_1h(
    conn: &Connection,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cache_creation_1h_tokens: u64,
) -> CostBreakdown {
    calculate_session_costs_with_1h_and_tiers(
        conn,
        model,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        cache_creation_1h_tokens,
        true,
    )
    .cost
}

/// Price one session-style usage row, optionally resolving context tiers from
/// the row's prompt tokens. Multi-call aggregates must pass `false`: their
/// accumulated tokens are not a single request's context length.
pub(super) fn calculate_session_costs_with_1h_and_tiers(
    conn: &Connection,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cache_creation_1h_tokens: u64,
    apply_context_tiers: bool,
) -> SessionPricingResult {
    let Some(matched) = find_matched_model_pricing(conn, model) else {
        return SessionPricingResult::default();
    };
    let prompt_tokens = apply_context_tiers.then(|| {
        prompt_token_count(input_tokens, cache_read_tokens, cache_creation_tokens)
    });
    let (rates, pricing_tier) = matched
        .pricing
        .effective_rates_for_prompt_tokens(prompt_tokens);
    SessionPricingResult {
        cost: calculate_cost_with_1h(
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            cache_creation_1h_tokens,
            &rates,
        ),
        pricing_model: Some(matched.model_id),
        pricing_tier,
    }
}

pub(super) fn session_model_has_pricing(conn: &Connection, model: &str) -> bool {
    find_model_pricing(conn, model).is_some()
}

fn parse_decimal_or_default(value: &str, default: Decimal) -> Decimal {
    Decimal::from_str(value.trim()).unwrap_or(default)
}

fn decimal_from_f64(value: f64) -> Decimal {
    Decimal::from_f64(value).unwrap_or_default()
}

fn row_decimal(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Decimal> {
    row.get::<_, f64>(index).map(decimal_from_f64)
}

fn find_model_pricing(conn: &Connection, model_id: &str) -> Option<ModelPricing> {
    find_matched_model_pricing(conn, model_id).map(|matched| matched.pricing)
}

fn find_matched_model_pricing(
    conn: &Connection,
    model_id: &str,
) -> Option<MatchedModelPricing> {
    let candidates = model_pricing_candidates(model_id);
    find_matched_pricing_for_candidates(conn, &candidates)
}

/// Per-million token prices resolved for callers outside this module.
///
/// Plain `f64` keeps the internal `Decimal` type private. A value that cannot
/// be represented as a finite non-negative `f64` becomes `NaN`, so each caller
/// (the CLI cost projection, for example) can drop just that field.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResolvedModelPricingPerMillion {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// How the pricing matcher found a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelPricingMatchKind {
    Exact,
    Fallback,
}

impl ModelPricingMatchKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Fallback => "fallback",
        }
    }
}

/// A resolved price plus the table row that produced it.
///
/// `matched_model_id` is the actual `model_pricing.model_id`, so callers can
/// show that a prefix or alias match was not an exact price.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResolvedModelPricingLookup {
    pub matched_model_id: String,
    pub match_kind: ModelPricingMatchKind,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub context_tiers: Vec<ModelPricingContextTier>,
}

/// Resolve pricing through the gateway's single matcher, keeping match metadata.
///
/// `Exact` means the trimmed request id itself named a row; `Fallback` means
/// the full matcher (namespace/date/effort aliases, then prefix) found one.
pub(crate) fn find_model_pricing_lookup(
    db: &SqliteDbState,
    model_id: &str,
) -> Result<Option<ResolvedModelPricingLookup>, String> {
    let model_id = model_id.trim();
    if model_id.is_empty() {
        return Ok(None);
    }
    db.with_conn(|conn| {
        // Run the exact same candidates and exact/prefix stages as
        // `find_model_pricing`, so gateway billing and every external editor
        // can never disagree about which row prices a model id.
        let Some(matched) =
            find_matched_pricing_for_candidates(conn, &model_pricing_candidates(model_id))
        else {
            return Ok(None);
        };
        let match_kind = if matched.model_id.eq_ignore_ascii_case(model_id) {
            ModelPricingMatchKind::Exact
        } else {
            ModelPricingMatchKind::Fallback
        };
        Ok(Some(ResolvedModelPricingLookup {
            matched_model_id: matched.model_id,
            match_kind,
            input: price_per_million(&matched.pricing.input_cost_per_million),
            output: price_per_million(&matched.pricing.output_cost_per_million),
            cache_read: price_per_million(&matched.pricing.cache_read_cost_per_million),
            cache_write: price_per_million(&matched.pricing.cache_creation_cost_per_million),
            context_tiers: matched.pricing.context_tier_dtos(),
        }))
    })
}

/// Resolve the pricing table for one model id through the gateway's single
/// matcher; delegates to [`find_model_pricing_lookup`].
///
/// The CLI sync path prices whole model lists through
/// [`find_model_pricing_for_models`], so this single-id form has no in-tree
/// caller today; keep it as the documented one-model accessor.
#[allow(dead_code)]
pub(crate) fn find_model_pricing_for_model(
    db: &SqliteDbState,
    model_id: &str,
) -> Result<Option<ResolvedModelPricingPerMillion>, String> {
    Ok(find_model_pricing_lookup(db, model_id)?.map(|lookup| ResolvedModelPricingPerMillion {
        input: lookup.input,
        output: lookup.output,
        cache_read: lookup.cache_read,
        cache_write: lookup.cache_write,
    }))
}

/// Resolve the pricing table for several model ids in one database snapshot.
///
/// Uses the same matcher as [`find_model_pricing_lookup`]; the map is keyed by
/// the trimmed model id and unresolved ids are absent. Callers that price a
/// whole model list (CLI sync) use this instead of acquiring the connection
/// lock once per model.
pub(crate) fn find_model_pricing_for_models(
    db: &SqliteDbState,
    model_ids: &[&str],
) -> Result<HashMap<String, ResolvedModelPricingPerMillion>, String> {
    let mut resolved = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    db.with_conn(|conn| {
        for raw_model_id in model_ids {
            let model_id = raw_model_id.trim();
            if model_id.is_empty() || !seen.insert(model_id) {
                continue;
            }
            let Some(matched) =
                find_matched_pricing_for_candidates(conn, &model_pricing_candidates(model_id))
            else {
                continue;
            };
            resolved.insert(
                model_id.to_string(),
                ResolvedModelPricingPerMillion {
                    input: price_per_million(&matched.pricing.input_cost_per_million),
                    output: price_per_million(&matched.pricing.output_cost_per_million),
                    cache_read: price_per_million(&matched.pricing.cache_read_cost_per_million),
                    cache_write: price_per_million(
                        &matched.pricing.cache_creation_cost_per_million,
                    ),
                },
            );
        }
        Ok(())
    })?;
    Ok(resolved)
}

fn price_per_million(value: &Decimal) -> f64 {
    value
        .to_f64()
        .filter(|price| price.is_finite() && *price >= 0.0)
        .unwrap_or(f64::NAN)
}

pub(super) fn session_model_needs_legacy_fallback(conn: &Connection, model: &str) -> bool {
    find_pricing_for_candidates(conn, &pricing_candidates_with_legacy_aliases(model, false))
        .is_none()
        && find_model_pricing(conn, model).is_some()
}

/// One pricing-table row plus the real `model_id` that matched.
///
/// Callers that report *which* row priced a model (the model-router editor and
/// the CLI cost projection) need the id, not only the numbers.
#[derive(Debug, Clone)]
struct MatchedModelPricing {
    model_id: String,
    pricing: ModelPricing,
}

fn find_pricing_for_candidates(conn: &Connection, candidates: &[String]) -> Option<ModelPricing> {
    find_matched_pricing_for_candidates(conn, candidates).map(|matched| matched.pricing)
}

fn find_matched_pricing_for_candidates(
    conn: &Connection,
    candidates: &[String],
) -> Option<MatchedModelPricing> {
    for candidate in candidates {
        if let Some(matched) = query_model_pricing_exact(conn, candidate) {
            return Some(matched);
        }
    }

    for candidate in candidates {
        if !should_try_pricing_prefix_match(candidate) {
            continue;
        }
        if let Some(matched) = query_model_pricing_prefix(conn, candidate) {
            return Some(matched);
        }
    }
    None
}

fn find_summary_model_pricing(
    conn: &Connection,
    summary: &GatewayRequestLogSummary,
    upstream_model: &str,
) -> Option<MatchedModelPricing> {
    let pricing_source = summary
        .pricing_model_source
        .as_deref()
        .unwrap_or("upstream")
        .trim()
        .to_ascii_lowercase();
    let requested_model = summary.requested_model.as_deref();
    let candidates = if matches!(pricing_source.as_str(), "request" | "requested") {
        [requested_model, Some(upstream_model)]
    } else {
        [Some(upstream_model), requested_model]
    };
    candidates
        .into_iter()
        .flatten()
        .find_map(|model| find_matched_model_pricing(conn, model))
}

fn query_model_pricing_exact(conn: &Connection, model_id: &str) -> Option<MatchedModelPricing> {
    conn.query_row(
        "SELECT model_id, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million,
                context_tiers
         FROM model_pricing
         WHERE LOWER(model_id) = LOWER(?1)
         LIMIT 1",
        [model_id],
        row_to_matched_model_pricing,
    )
    .optional()
    .ok()
    .flatten()
}

fn query_model_pricing_prefix(conn: &Connection, model_id: &str) -> Option<MatchedModelPricing> {
    // Escape LIKE metacharacters so a model id containing `_` or `%` is
    // matched literally instead of accidentally pricing a different family.
    let escaped = model_id
        .to_ascii_lowercase()
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let like_pattern = format!("{escaped}-%");
    conn.query_row(
        "SELECT model_id, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million,
                context_tiers
         FROM model_pricing
         WHERE LOWER(model_id) LIKE ?1 ESCAPE '\\'
         ORDER BY LENGTH(model_id) ASC
         LIMIT 1",
        [like_pattern],
        row_to_matched_model_pricing,
    )
    .optional()
    .ok()
    .flatten()
}

fn row_to_matched_model_pricing(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<MatchedModelPricing> {
    let raw_context_tiers = row.get::<_, Option<String>>(5)?.unwrap_or_default();
    Ok(MatchedModelPricing {
        model_id: row.get::<_, String>(0)?,
        pricing: ModelPricing {
            input_cost_per_million: parse_decimal_or_default(
                &row.get::<_, String>(1)?,
                Decimal::ZERO,
            ),
            output_cost_per_million: parse_decimal_or_default(
                &row.get::<_, String>(2)?,
                Decimal::ZERO,
            ),
            cache_read_cost_per_million: parse_decimal_or_default(
                &row.get::<_, String>(3)?,
                Decimal::ZERO,
            ),
            cache_creation_cost_per_million: parse_decimal_or_default(
                &row.get::<_, String>(4)?,
                Decimal::ZERO,
            ),
            context_tiers: parse_resolved_context_tiers(&raw_context_tiers),
        },
    })
}

fn model_pricing_candidates(model_id: &str) -> Vec<String> {
    pricing_candidates_with_legacy_aliases(model_id, true)
}

fn pricing_candidates_with_legacy_aliases(
    model_id: &str,
    include_legacy_aliases: bool,
) -> Vec<String> {
    let trimmed = model_id.trim();
    let cleaned = clean_model_id_for_pricing(model_id);
    if is_placeholder_pricing_model(&cleaned) {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    // The caller's own id (for example `anthropic/claude-sonnet-5`) wins over
    // every cleaned derivative when a row is stored under that exact id. It is
    // only pre-pushed when it differs from `cleaned`: the queue below must
    // still see the cleaned candidate as new so its alias derivations run.
    if !trimmed.is_empty() && !is_placeholder_pricing_model(trimmed) && trimmed != cleaned {
        push_candidate(&mut candidates, trimmed.to_string());
    }
    let mut queue = vec![cleaned];

    while let Some(candidate) = queue.pop() {
        if !push_candidate(&mut candidates, candidate.clone()) {
            continue;
        }

        if let Some(stripped) = strip_known_model_namespace(&candidate) {
            queue.push(stripped);
        }
        if let Some(stripped) = strip_claude_desktop_non_anthropic_prefix(&candidate) {
            queue.push(stripped);
        }
        if let Some(stripped) = strip_bedrock_model_version_suffix(&candidate) {
            queue.push(stripped);
        }
        if let Some(stripped) = strip_known_model_date_suffix(&candidate) {
            queue.push(stripped);
        }
        if include_legacy_aliases {
            if let Some(stripped) = strip_month_day_suffix(&candidate) {
                queue.push(stripped);
            }
            if candidate.starts_with("claude-") || candidate.starts_with("deepseek-") {
                if let Some(stripped) = candidate.strip_suffix("-thinking") {
                    queue.push(stripped.to_string());
                }
            }
        }
        if let Some(stripped) = strip_reasoning_effort_suffix(&candidate) {
            queue.push(stripped);
        }
        if candidate.starts_with("claude-") && candidate.contains('.') {
            queue.push(candidate.replace('.', "-"));
        }
    }

    candidates
}

fn clean_model_id_for_pricing(model_id: &str) -> String {
    model_id
        .rsplit_once('/')
        .map_or(model_id, |(_, right)| right)
        .split(':')
        .next()
        .unwrap_or(model_id)
        .trim()
        .replace('@', "-")
        .to_ascii_lowercase()
        .trim_end_matches(ONE_M_CONTEXT_MARKER)
        .trim()
        .to_string()
}

fn is_placeholder_pricing_model(model_id: &str) -> bool {
    model_id.trim().is_empty() || matches!(model_id.trim(), "unknown" | "null" | "none")
}

fn push_candidate(candidates: &mut Vec<String>, value: String) -> bool {
    if !value.is_empty() && !candidates.iter().any(|candidate| candidate == &value) {
        candidates.push(value);
        return true;
    }
    false
}

fn strip_known_model_namespace(model_id: &str) -> Option<String> {
    if let Some(position) = model_id.rfind("claude-") {
        if position > 0 {
            return Some(model_id[position..].to_string());
        }
    }

    for marker in [
        "openai.",
        "anthropic.",
        "google.",
        "moonshot.",
        "moonshotai.",
        "bedrock.",
        "global.",
    ] {
        if let Some(stripped) = model_id.strip_prefix(marker) {
            return Some(stripped.to_string());
        }
    }

    None
}

fn strip_claude_desktop_non_anthropic_prefix(model_id: &str) -> Option<String> {
    const NON_ANTHROPIC_MARKERS: &[&str] = &[
        "abab",
        "ark-code",
        "arctic",
        "astron",
        "codex",
        "command-r",
        "deepseek",
        "doubao",
        "ernie",
        "gemini",
        "gemma",
        "glm",
        "gpt",
        "grok",
        "hermes",
        "hy3",
        "hunyuan",
        "jamba",
        "kimi",
        "lfm",
        "llama",
        "longcat",
        "mercury",
        "mimo",
        "minimax",
        "mistral",
        "mixtral",
        "moonshot",
        "nemotron",
        "nova-",
        "openai",
        "qianfan",
        "qwen",
        "seed-",
        "solar",
        "stepfun",
    ];

    let rest = model_id.strip_prefix("claude-")?;
    NON_ANTHROPIC_MARKERS
        .iter()
        .any(|marker| rest.starts_with(marker))
        .then(|| rest.to_string())
}

fn strip_bedrock_model_version_suffix(model_id: &str) -> Option<String> {
    let (base, suffix) = model_id.rsplit_once("-v")?;
    (!base.is_empty() && !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_digit()))
        .then(|| base.to_string())
}

fn strip_known_model_date_suffix(value: &str) -> Option<String> {
    if let Some(stripped) = strip_iso_date_suffix(value) {
        return Some(stripped);
    }
    if let Some(stripped) = strip_hyphenated_date_suffix(value) {
        return Some(stripped);
    }
    let parts = value.rsplit_once('-')?;
    let date = parts.1;
    if date.len() == 8 && date.chars().all(|ch| ch.is_ascii_digit()) {
        return Some(parts.0.to_string());
    }
    None
}

fn strip_month_day_suffix(value: &str) -> Option<String> {
    let (model, date) = value.rsplit_once('-')?;
    if model.is_empty() || date.len() != 4 || !date.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let month = date[..2].parse().ok()?;
    let day = date[2..].parse().ok()?;
    chrono::NaiveDate::from_ymd_opt(2000, month, day).map(|_| model.to_string())
}

fn strip_iso_date_suffix(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    if bytes.len() <= 11 {
        return None;
    }

    let start = bytes.len() - 11;
    let suffix = &bytes[start..];
    let is_iso_date = suffix[0] == b'-'
        && suffix[1..5].iter().all(|byte| byte.is_ascii_digit())
        && suffix[5] == b'-'
        && suffix[6..8].iter().all(|byte| byte.is_ascii_digit())
        && suffix[8] == b'-'
        && suffix[9..11].iter().all(|byte| byte.is_ascii_digit());
    is_iso_date.then(|| value[..start].to_string())
}

fn strip_hyphenated_date_suffix(value: &str) -> Option<String> {
    let parts = value.rsplitn(4, '-').collect::<Vec<_>>();
    if parts.len() < 4 {
        return None;
    }
    let day = parts[0];
    let month = parts[1];
    let year = parts[2];
    if year.len() == 4
        && month.len() == 2
        && day.len() == 2
        && year.chars().all(|ch| ch.is_ascii_digit())
        && month.chars().all(|ch| ch.is_ascii_digit())
        && day.chars().all(|ch| ch.is_ascii_digit())
    {
        return Some(parts[3].to_string());
    }
    None
}

fn strip_reasoning_effort_suffix(value: &str) -> Option<String> {
    for suffix in ["-minimal", "-low", "-medium", "-high", "-xhigh", "-max"] {
        if let Some(stripped) = value.strip_suffix(suffix) {
            if !stripped.is_empty() {
                return Some(stripped.to_string());
            }
        }
    }
    None
}

fn should_try_pricing_prefix_match(model_id: &str) -> bool {
    let dash_count = model_id.matches('-').count();

    if model_id.starts_with("claude-") {
        return dash_count >= 3;
    }

    if ["o1", "o3", "o4", "o5"]
        .iter()
        .any(|prefix| model_id.starts_with(prefix))
    {
        return dash_count >= 1;
    }

    const PREFIX_MATCH_FAMILIES: &[&str] = &[
        "gpt-",
        "gemini-",
        "deepseek-",
        "qwen-",
        "glm-",
        "kimi-",
        "minimax-",
    ];

    PREFIX_MATCH_FAMILIES
        .iter()
        .any(|prefix| model_id.starts_with(prefix))
        && dash_count >= 2
}

pub fn request_log_detail_from_summary(
    db: &SqliteDbState,
    trace_id: &str,
) -> Result<Option<GatewayRequestLogDetail>, String> {
    request_log_detail_from_summary_with_plugin_rows(db, trace_id, &[])
}

pub fn request_log_detail_from_summary_with_plugin_rows(
    db: &SqliteDbState,
    trace_id: &str,
    plugin_rows: &[PluginProviderRow],
) -> Result<Option<GatewayRequestLogDetail>, String> {
    let trace_id = trace_id.trim();
    if trace_id.is_empty() {
        return Ok(None);
    }
    db.with_conn(|conn| {
        let catalog = UsageDisplayCatalog::load(conn, plugin_rows)?;
        conn.query_row(
            "SELECT request_id, provider_id, app_type, model, request_model,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    latency_ms, first_token_ms, COALESCE(duration_ms, latency_ms, 0), status_code, error_message,
                    created_at, is_streaming, total_cost_usd, provider_type,
                    cost_multiplier, pricing_model_source, detail_file, detail_offset,
                    route_name, method, path, upstream_status_code,
                    stream_outcome, error_category, attempt_count, total_attempt_count, reasoning_effort,
                    COALESCE(data_source, 'proxy'), json(usage_metadata), extra_tokens, transport, request_kind,
                    service_tier, service_tier_multiplier, compaction_mode, native_tools_used,
                    aux_task, aux_route_source, pricing_model, pricing_tier,
                    upstream_model_name, provider_name
             FROM proxy_request_logs
             WHERE request_id = ?1",
            [trace_id],
            |row| {
                let app_type: String = row.get(2)?;
                let provider_id: String = row.get(1)?;
                let upstream_model_id: String = row.get(3)?;
                let cli_key = cli_key_from_app_type(&app_type);
                let input_tokens = row.get::<_, i64>(5)?.max(0) as u64;
                let output_tokens = row.get::<_, i64>(6)?.max(0) as u64;
                let cache_read_tokens = row.get::<_, i64>(7)?.max(0) as u64;
                let cache_creation_tokens = row.get::<_, i64>(8)?.max(0) as u64;
                let duration_ms = row.get::<_, i64>(11)?.max(0) as u64;
                let ended_at = timestamp_to_utc(row.get(14)?);
                let started_at = ended_at - Duration::milliseconds(duration_ms as i64);
                let status_code = row.get::<_, i64>(12)?.max(0) as u16;
                let is_session = row.get::<_, String>(31)? == "session";
                let stream_outcome = row
                    .get::<_, Option<String>>(26)?
                    .filter(|value| !value.trim().is_empty())
                    .and_then(|value| GatewayStreamOutcome::from_str(&value));
                let success = match stream_outcome {
                    Some(outcome) => outcome.is_success(),
                    None => is_success_status(status_code),
                };
                let total_tokens = input_tokens
                    .saturating_add(output_tokens)
                    .saturating_add(cache_read_tokens)
                    .saturating_add(cache_creation_tokens)
                    .saturating_add(row.get::<_, i64>(33)?.max(0) as u64);
                Ok(GatewayRequestLogDetail {
                    privacy: None,
                    websocket: None,
                    auxiliary: None,
                    // The compact column only carries "observed to run", so the
                    // fallback detail can still say a tool ran. `declared` /
                    // `forwarded` were never collected there and stay false.
                    native_tools: parse_native_tools_used(row.get(39)?)
                        .into_iter()
                        .map(|kind| GatewayNativeToolRecord {
                            kind,
                            declared: false,
                            forwarded: false,
                            used: true,
                        })
                        .collect(),
                    rewrites: Vec::new(),
                    summary: GatewayRequestLogSummary {
                        app_type_override: None,
                        transport: super::types::GatewayRequestTransport::from_str(&row.get::<_, String>(34)?),
                        request_kind: super::types::GatewayRequestKind::from_str(&row.get::<_, String>(35)?),
                        aux_task: row
                            .get::<_, Option<String>>(40)?
                            .map(|value| CodexAuxTaskKind::from_str(&value)),
                        aux_route_source: row.get(41)?,
                        usage_metadata: row.get::<_, Option<String>>(32)?.and_then(|value| serde_json::from_str(&value).ok()),
                        data_source: Some(row.get(31)?),
                        trace_id: row.get(0)?,
                        started_at,
                        ended_at,
                        cli_key,
                        route_name: row
                            .get::<_, Option<String>>(22)?
                            .filter(|value| !value.trim().is_empty())
                            .unwrap_or_else(|| app_type.clone()),
                        method: row
                            .get::<_, Option<String>>(23)?
                            .filter(|value| !value.trim().is_empty())
                            .unwrap_or_default(),
                        path: row
                            .get::<_, Option<String>>(24)?
                            .filter(|value| !value.trim().is_empty())
                            .unwrap_or_default(),
                        provider_id: Some(provider_id.clone()),
                        provider_name: catalog.resolve_provider_name(
                            &app_type,
                            &provider_id,
                            row.get::<_, Option<String>>(45)?.as_deref(),
                        ),
                        provider_type: row.get(17)?,
                        cost_multiplier: row.get(18)?,
                        pricing_model_source: row.get(19)?,
                        pricing_model: row
                            .get::<_, Option<String>>(42)?
                            .filter(|value| !value.trim().is_empty()),
                        pricing_tier: row
                            .get::<_, Option<String>>(43)?
                            .filter(|value| !value.trim().is_empty()),
                        requested_model: row.get(4)?,
                        upstream_model_id: Some(upstream_model_id.clone()),
                        upstream_model_name: catalog.resolve_upstream_model_name(
                            &provider_id,
                            &upstream_model_id,
                            row.get::<_, Option<String>>(44)?.as_deref(),
                        ),
                        reasoning_effort: row.get(30)?,
                        service_tier: row.get(36)?,
                        service_tier_multiplier: row.get(37)?,
                        compaction_mode: row.get(38)?,
                        upstream_url: None,
                        status_code: (!is_session && status_code != 0).then_some(status_code),
                        upstream_status_code: row
                            .get::<_, Option<i64>>(25)?
                            .map(|value| value.max(0) as u16),
                        success,
                        error_category: row.get::<_, Option<String>>(27)?,
                        error_message: row.get(13)?,
                        stream_outcome,
                        duration_ms,
                        attempt_count: row
                            .get::<_, Option<i64>>(28)?
                            .map(|value| value.max(0) as u32)
                            .unwrap_or(1),
                        total_attempt_count: row
                            .get::<_, Option<i64>>(29)?
                            .map(|value| value.max(0) as u32)
                            .unwrap_or(1),
                        failover: false,
                        input_tokens: Some(input_tokens),
                        output_tokens: Some(output_tokens),
                        cache_read_tokens: Some(cache_read_tokens),
                        cache_creation_tokens: Some(cache_creation_tokens),
                        cache_creation_1h_tokens: None,
                        total_tokens: Some(total_tokens),
                        request_body_bytes: 0,
                        response_body_bytes: 0,
                        is_streaming: row.get::<_, i64>(15)? != 0,
                        first_token_ms: row
                            .get::<_, Option<i64>>(10)?
                            .map(|value| value.max(0) as u64),
                        detail_file: row.get(20)?,
                        detail_offset: row
                            .get::<_, Option<i64>>(21)?
                            .map(|value| value.max(0) as u64),
                        api_key_id: None,
                    },
                    request_headers: None,
                    request_body: None,
                    upstream_request_body: None,
                    upstream_request_headers: None,
                    plugin_request_body: None,
                    response_headers: None,
                    upstream_response_body: None,
                    response_body: None,
                    provider_attempts: Vec::new(),
                })
            },
        )
        .optional()
        .map_err(|error| format!("Failed to load gateway request summary detail: {error}"))
    })
}

/// Fill the summary and provider-attempt display names of a request detail
/// (including historical JSONL details) from the live catalog first, then the
/// detail's own snapshot, then the SQLite summary snapshot.
pub fn overlay_request_log_display_names(
    db: &SqliteDbState,
    trace_id: &str,
    detail: &mut GatewayRequestLogDetail,
    plugin_rows: &[PluginProviderRow],
) -> Result<(), String> {
    let trace_id = trace_id.trim();
    if trace_id.is_empty() {
        return Ok(());
    }
    db.with_conn(|conn| {
        let catalog = UsageDisplayCatalog::load(conn, plugin_rows)?;
        let (stored_upstream_model_name, stored_provider_name) =
            load_stored_display_names(conn, trace_id)?.unwrap_or((None, None));
        let app_type = summary_app_type(&detail.summary).unwrap_or_default();
        let summary_provider_id = detail.summary.provider_id.clone().unwrap_or_default();
        let summary_upstream_model_id = detail
            .summary
            .upstream_model_id
            .clone()
            .unwrap_or_default();
        {
            let provider_fallback = normalized_display_name(
                detail.summary.provider_name.as_deref(),
                &summary_provider_id,
            )
            .or_else(|| {
                normalized_display_name(stored_provider_name.as_deref(), &summary_provider_id)
            });
            detail.summary.provider_name = catalog.resolve_provider_name(
                &app_type,
                &summary_provider_id,
                provider_fallback.as_deref(),
            );
            let upstream_fallback = normalized_display_name(
                detail.summary.upstream_model_name.as_deref(),
                &summary_upstream_model_id,
            )
            .or_else(|| {
                normalized_display_name(
                    stored_upstream_model_name.as_deref(),
                    &summary_upstream_model_id,
                )
            });
            detail.summary.upstream_model_name = catalog.resolve_upstream_model_name(
                &summary_provider_id,
                &summary_upstream_model_id,
                upstream_fallback.as_deref(),
            );
        }
        for attempt in detail.provider_attempts.iter_mut() {
            let provider_id = attempt.provider_id.clone().unwrap_or_default();
            let upstream_model_id = attempt.upstream_model_id.clone().unwrap_or_default();
            let same_as_summary_provider = provider_id == summary_provider_id;
            let provider_fallback =
                normalized_display_name(attempt.provider_name.as_deref(), &provider_id).or_else(
                    || {
                        same_as_summary_provider
                            .then(|| {
                                normalized_display_name(
                                    stored_provider_name.as_deref(),
                                    &provider_id,
                                )
                            })
                            .flatten()
                    },
                );
            if let Some(name) =
                catalog.resolve_provider_name(&app_type, &provider_id, provider_fallback.as_deref())
            {
                attempt.provider_name = Some(name);
            }
            let upstream_fallback = normalized_display_name(
                attempt.upstream_model_name.as_deref(),
                &upstream_model_id,
            )
            .or_else(|| {
                (same_as_summary_provider && upstream_model_id == summary_upstream_model_id)
                    .then(|| {
                        normalized_display_name(
                            stored_upstream_model_name.as_deref(),
                            &upstream_model_id,
                        )
                    })
                    .flatten()
            });
            if let Some(name) = catalog.resolve_upstream_model_name(
                &provider_id,
                &upstream_model_id,
                upstream_fallback.as_deref(),
            ) {
                attempt.upstream_model_name = Some(name);
            }
        }
        Ok(())
    })
}

fn summary_app_type(summary: &GatewayRequestLogSummary) -> Option<String> {
    summary
        .app_type_override
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            summary
                .cli_key
                .and_then(GatewayUsageTool::gateway_cli)
                .map(|cli_key| cli_key.as_str().to_string())
        })
}

fn load_stored_display_names(
    conn: &Connection,
    trace_id: &str,
) -> Result<Option<(Option<String>, Option<String>)>, String> {
    conn.query_row(
        "SELECT upstream_model_name, provider_name
         FROM proxy_request_logs
         WHERE request_id = ?1
         LIMIT 1",
        [trace_id],
        |row| {
            let normalize = |value: Option<String>| {
                value
                    .map(|text| text.trim().to_string())
                    .filter(|text| !text.is_empty())
            };
            Ok((
                normalize(row.get::<_, Option<String>>(0)?),
                normalize(row.get::<_, Option<String>>(1)?),
            ))
        },
    )
    .optional()
    .map_err(|error| format!("Failed to load stored gateway display names: {error}"))
}

pub fn request_exists(conn: &Connection, request_id: &str) -> Result<bool, String> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM proxy_request_logs WHERE request_id = ?1)",
        [request_id],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map(|value| value.unwrap_or(0) != 0)
    .map_err(|error| format!("Failed to check gateway request log existence: {error}"))
}

/// Pricing metadata stored on the SQLite summary row. Used to keep JSONL
/// detail summaries consistent with the SQLite summary/fallback path.
pub fn request_log_pricing_metadata(
    db: &SqliteDbState,
    trace_id: &str,
) -> Result<Option<(Option<String>, Option<String>)>, String> {
    let trace_id = trace_id.trim();
    if trace_id.is_empty() {
        return Ok(None);
    }
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT pricing_model, pricing_tier
             FROM proxy_request_logs
             WHERE request_id = ?1
             LIMIT 1",
            [trace_id],
            |row| {
                let normalize = |value: Option<String>| {
                    value
                        .map(|text| text.trim().to_string())
                        .filter(|text| !text.is_empty())
                };
                Ok((
                    normalize(row.get::<_, Option<String>>(0)?),
                    normalize(row.get::<_, Option<String>>(1)?),
                ))
            },
        )
        .optional()
        .map_err(|error| format!("Failed to load gateway request pricing metadata: {error}"))
    })
}

pub fn request_log_location(
    db: &SqliteDbState,
    trace_id: &str,
) -> Result<Option<(String, u64)>, String> {
    let trace_id = trace_id.trim();
    if trace_id.is_empty() {
        return Ok(None);
    }
    db.with_conn(|conn| {
        conn.query_row(
            "SELECT detail_file, detail_offset
             FROM proxy_request_logs
             WHERE request_id = ?1
             LIMIT 1",
            [trace_id],
            |row| {
                let detail_file = row.get::<_, Option<String>>(0)?;
                let detail_offset = row.get::<_, Option<i64>>(1)?;
                Ok(match (detail_file, detail_offset) {
                    (Some(detail_file), Some(detail_offset)) if detail_offset >= 0 => {
                        Some((detail_file, detail_offset as u64))
                    }
                    _ => None,
                })
            },
        )
        .optional()
        .map(|value| value.flatten())
        .map_err(|error| format!("Failed to load gateway request detail location: {error}"))
    })
}

#[cfg(test)]
mod provider_name_scope_tests {
    use super::app_type_for_provider_cli_key;
    use crate::coding::proxy_gateway::provider_switch::provider_table;
    use crate::coding::proxy_gateway::types::GatewayCliKey;
    use crate::db::schema::DbTable;

    /// The two namespaces this mapping bridges must stay aligned for every CLI
    /// the gateway can take over.
    ///
    /// `cli_provider.cli_key` is `Cli::as_str()` (`workbuddy`); the `app_type`
    /// its proxy rows carry is `GatewayCliKey::as_str()` (`workbuddy_desktop`).
    /// They differ for the WorkBuddy family, which is the whole reason the
    /// mapping exists. Getting it wrong is silent: the provider's usage rows
    /// lose their display name, and filtering by provider name drops them from
    /// the statistics with no error.
    #[test]
    fn every_gateway_provider_table_maps_to_its_gateway_app_type() {
        let mut checked = 0;
        for cli_key in GatewayCliKey::supported_mvp() {
            let Some(DbTable::CliProvider(cli)) = provider_table(cli_key) else {
                continue;
            };
            assert_eq!(
                app_type_for_provider_cli_key(cli.as_str()),
                Some(cli_key.as_str()),
                "provider rows for {cli_key:?} are stored under cli_key {:?} but tagged {:?};                  the two must resolve to each other or usage rows lose their name",
                cli.as_str(),
                cli_key.as_str()
            );
            checked += 1;
        }
        assert!(checked >= 8, "expected the gateway CLIs, checked {checked}");
    }

    /// A usage-only tool has no gateway provider table, so it must not resolve:
    /// mapping it would mean inventing a provider name for rows that cannot
    /// exist under that scope.
    #[test]
    fn usage_only_tools_are_not_mapped() {
        for cli_key in ["pi", "oh_my_pi", "omo_native", "dsh", "hermes", "openclaw"] {
            assert_eq!(app_type_for_provider_cli_key(cli_key), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::proxy_gateway::types::GatewayCliKey;
    use crate::coding::proxy_gateway::types::{DataSourceBreakdownInput, GatewayProviderAttempt, GatewayRequestLogSummary};
    use crate::db::helpers::db_put;
    use crate::db::schema::{Cli, DbTable, ScopedTable, TableScope};
    use rusqlite::params;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("sqlite")
    }

    fn insert_provider(db: &SqliteDbState, id: &str, name: &str) {
        insert_provider_for_cli(db, GatewayCliKey::Claude, id, name);
    }

    fn insert_provider_for_cli(db: &SqliteDbState, cli_key: GatewayCliKey, id: &str, name: &str) {
        let table = match cli_key {
            GatewayCliKey::Claude => DbTable::CliProvider(Cli::Claude),
            GatewayCliKey::ClaudeDesktop => DbTable::CliProvider(Cli::ClaudeDesktop),
            GatewayCliKey::Codex => DbTable::CliProvider(Cli::Codex),
            GatewayCliKey::Grok => DbTable::CliProvider(Cli::Grok),
            GatewayCliKey::Kimi => DbTable::CliProvider(Cli::Kimi),
            GatewayCliKey::Gemini => DbTable::CliProvider(Cli::Gemini),
            GatewayCliKey::Antigravity => DbTable::CliProvider(Cli::Antigravity),
            GatewayCliKey::Workbuddy => DbTable::CliProvider(Cli::Workbuddy),
            GatewayCliKey::Codebuddy => DbTable::CliProvider(Cli::Codebuddy),
            GatewayCliKey::OpenCode => {
                panic!("OpenCode provider insertion is not used by usage_stats unit tests")
            }
        };
        db.with_conn(|conn| {
            db_put(
                conn,
                table,
                id,
                &json!({
                    "name": name,
                    "is_applied": true,
                    "sort_index": 0,
                }),
            )
            .map(|_| ())
        })
        .expect("insert provider");
    }

    /// Agent providers live in the dynamic `agent:<id>` scope of the same
    /// `cli_provider` table.
    fn insert_agent_provider(db: &SqliteDbState, agent_id: &str, id: &str, name: &str) {
        let table = ScopedTable::new(
            DbTable::CliProvider(Cli::Claude).name(),
            TableScope::dynamic_cli(format!("agent:{agent_id}")),
        );
        db.with_conn(|conn| {
            db_put(
                conn,
                table.clone(),
                id,
                &json!({
                    "name": name,
                    "is_applied": true,
                    "sort_index": 0,
                }),
            )
            .map(|_| ())
        })
        .expect("insert agent provider");
    }

    fn insert_rollup(db: &SqliteDbState) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, request_count, success_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, avg_latency_ms
                ) VALUES (
                    '2026-05-18', 'claude', 'provider-alpha', 'anthropic/claude-sonnet-4-5',
                    4, 3, 40, 12, 5, 2, '0.250000', 300
                )",
                [],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert rollup");
    }

    fn set_request_data_source(db: &SqliteDbState, request_id: &str, data_source: &str) {
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE proxy_request_logs SET data_source = ?1 WHERE request_id = ?2",
                rusqlite::params![data_source, request_id],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("set data source");
    }

    fn insert_model_pricing(
        db: &SqliteDbState,
        model_id: &str,
        input_cost: &str,
        output_cost: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO model_pricing (
                    model_id, display_name, input_cost_per_million, output_cost_per_million,
                    cache_read_cost_per_million, cache_creation_cost_per_million
                ) VALUES (?1, ?1, ?2, ?3, '0', '0')
                ON CONFLICT(model_id) DO UPDATE SET
                    input_cost_per_million = excluded.input_cost_per_million,
                    output_cost_per_million = excluded.output_cost_per_million,
                    cache_read_cost_per_million = excluded.cache_read_cost_per_million,
                    cache_creation_cost_per_million = excluded.cache_creation_cost_per_million,
                    context_tiers = '[]'",
                params![model_id, input_cost, output_cost],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert model pricing");
    }

    fn make_detail(
        trace_id: &str,
        provider_id: &str,
        status_code: u16,
        input_tokens: u64,
        output_tokens: u64,
    ) -> GatewayRequestLogDetail {
        make_detail_for_cli(
            GatewayCliKey::Claude,
            trace_id,
            provider_id,
            status_code,
            input_tokens,
            output_tokens,
        )
    }

    fn make_detail_for_cli(
        cli_key: GatewayCliKey,
        trace_id: &str,
        provider_id: &str,
        status_code: u16,
        input_tokens: u64,
        output_tokens: u64,
    ) -> GatewayRequestLogDetail {
        let ended_at = Utc.with_ymd_and_hms(2026, 5, 20, 8, 30, 0).unwrap();
        let mut request_headers = BTreeMap::new();
        request_headers.insert("authorization".to_string(), "Bearer redacted".to_string());
        let (route_name, path) = match cli_key {
            GatewayCliKey::Claude => ("claude_messages", "/v1/messages"),
            GatewayCliKey::ClaudeDesktop => ("claude_desktop_messages", "/v1/messages"),
            GatewayCliKey::Codex => ("codex_responses", "/v1/responses"),
            GatewayCliKey::Grok => ("grok_responses", "/v1/responses"),
            GatewayCliKey::Kimi => ("kimi_chat", "/v1/chat/completions"),
            GatewayCliKey::Gemini => ("gemini_generate", "/v1beta/models/gemini:generateContent"),
            GatewayCliKey::Antigravity => (
                "antigravity_generate",
                "/v1beta/models/antigravity:generateContent",
            ),
            GatewayCliKey::Workbuddy => ("workbuddy_chat", "/v1/chat/completions"),
            GatewayCliKey::Codebuddy => ("codebuddy_chat", "/v1/chat/completions"),
            GatewayCliKey::OpenCode => ("opencode", "/v1/chat/completions"),
        };
        GatewayRequestLogDetail {
            privacy: None,
            websocket: None,
            auxiliary: None,
            native_tools: Vec::new(),
            rewrites: Vec::new(),
            summary: GatewayRequestLogSummary {
                app_type_override: None,
                transport: Default::default(),
                request_kind: Default::default(),
                aux_task: None,
                aux_route_source: None,
                usage_metadata: None,
                data_source: None,
                trace_id: trace_id.to_string(),
                started_at: ended_at - Duration::milliseconds(1200),
                ended_at,
                cli_key: Some(cli_key.into()),
                route_name: route_name.to_string(),
                method: "POST".to_string(),
                path: path.to_string(),
                provider_id: Some(provider_id.to_string()),
                provider_name: Some("Runtime Name".to_string()),
                provider_type: None,
                cost_multiplier: None,
                pricing_model_source: None,
                pricing_model: None,
                pricing_tier: None,
                requested_model: Some("claude-sonnet-4-5".to_string()),
                upstream_model_id: Some("anthropic/claude-sonnet-4-5".to_string()),
                upstream_model_name: None,
                reasoning_effort: None,
                service_tier: None,
                service_tier_multiplier: None,
                compaction_mode: None,
                upstream_url: Some("https://example.test/v1/messages".to_string()),
                status_code: Some(status_code),
                upstream_status_code: None,
                success: (200..400).contains(&status_code),
                error_category: None,
                error_message: None,
                stream_outcome: None,
                duration_ms: 1200,
                attempt_count: 2,
                total_attempt_count: 3,
                failover: true,
                input_tokens: Some(input_tokens),
                output_tokens: Some(output_tokens),
                cache_read_tokens: Some(0),
                cache_creation_tokens: Some(0),
                cache_creation_1h_tokens: None,
                total_tokens: Some(input_tokens + output_tokens),
                request_body_bytes: 512,
                response_body_bytes: 1024,
                is_streaming: false,
                first_token_ms: None,
                detail_file: None,
                detail_offset: None,
                api_key_id: None,
            },
            request_headers: Some(request_headers),
            request_body: Some(
                "{\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}".to_string(),
            ),
            upstream_request_body: Some(
                "{\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}".to_string(),
            ),
            upstream_request_headers: None,
            plugin_request_body: None,
            response_headers: Some(BTreeMap::from([(
                "content-type".to_string(),
                "application/json".to_string(),
            )])),
            upstream_response_body: Some("{\"id\":\"upstream_msg_1\"}".to_string()),
            response_body: Some("{\"id\":\"msg_1\"}".to_string()),
            provider_attempts: Vec::new(),
        }
    }

    fn make_no_model_detail(
        trace_id: &str,
        provider_id: &str,
        method: &str,
        path: &str,
        input_tokens: u64,
        output_tokens: u64,
    ) -> GatewayRequestLogDetail {
        let mut detail = make_detail(trace_id, provider_id, 200, input_tokens, output_tokens);
        detail.summary.route_name = "openai-compatible".to_string();
        detail.summary.method = method.to_string();
        detail.summary.path = path.to_string();
        detail.summary.requested_model = None;
        detail.summary.upstream_model_id = None;
        detail.summary.total_tokens = Some(input_tokens + output_tokens);
        detail
    }

    #[test]
    fn websocket_warmup_and_handshake_do_not_change_request_or_latency_counts_after_rollup() {
        use super::super::types::{GatewayRequestKind, GatewayRequestTransport};
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        let mut request = make_detail("ws-generation", "provider", 0, 100, 20);
        request.summary.transport = GatewayRequestTransport::Websocket;
        request.summary.status_code = None;
        request.summary.is_streaming = true;
        request.summary.stream_outcome = Some(GatewayStreamOutcome::Completed);
        request.summary.success = true;
        request.summary.ended_at = Utc::now() - Duration::days(400);
        request.summary.started_at = request.summary.ended_at - Duration::milliseconds(100);
        request.summary.first_token_ms = Some(20);
        request.summary.duration_ms = 100;
        record_request_summary(&db, &settings, &request).unwrap();
        let mut warmup = request.clone();
        warmup.summary.trace_id = "ws-warmup".to_string();
        warmup.summary.request_kind = GatewayRequestKind::WebsocketWarmup;
        warmup.summary.input_tokens = Some(5);
        warmup.summary.output_tokens = Some(0);
        warmup.summary.first_token_ms = Some(9000);
        warmup.summary.duration_ms = 10000;
        record_request_summary(&db, &settings, &warmup).unwrap();
        let mut handshake = warmup.clone();
        handshake.summary.trace_id = "ws-handshake".to_string();
        handshake.summary.request_kind = GatewayRequestKind::WebsocketHandshake;
        handshake.summary.status_code = Some(426);
        handshake.summary.input_tokens = Some(0);
        handshake.summary.stream_outcome = None;
        handshake.summary.success = false;
        record_request_summary(&db, &settings, &handshake).unwrap();
        let before = usage_summary(&db, None, None, None, true).unwrap();
        assert_eq!(before.total_requests, 1);
        assert_eq!(before.total_tokens, 125);
        assert_eq!(before.success_rate, 100.0);
        assert_eq!(
            provider_stats(&db, None, None, None, true).unwrap()[0].avg_latency_ms,
            Some(20)
        );
        db.with_conn(|conn| rollup_and_prune(conn, 1)).unwrap();
        let after = usage_summary(&db, None, None, None, true).unwrap();
        assert_eq!(after, before);
        assert_eq!(
            provider_stats(&db, None, None, None, true).unwrap()[0].avg_latency_ms,
            Some(20)
        );
    }

    #[test]
    fn record_request_summary_stores_only_compact_fields() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        let mut detail = make_detail("trace-summary", "provider-alpha", 200, 10, 20);
        detail.summary.reasoning_effort = Some("high".to_string());

        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record summary");

        let column_names = db
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare("PRAGMA table_info(proxy_request_logs)")
                    .map_err(|error| error.to_string())?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(1))
                    .map_err(|error| error.to_string())?;
                let mut names = Vec::new();
                for row in rows {
                    names.push(row.map_err(|error| error.to_string())?);
                }
                Ok(names)
            })
            .expect("column names");
        for detail_column in [
            "request_headers",
            "request_body",
            "upstream_request_body",
            "response_headers",
            "upstream_response_body",
            "response_body",
            "request_body_bytes",
            "response_body_bytes",
        ] {
            assert!(
                !column_names.iter().any(|name| name == detail_column),
                "{detail_column} should remain file-only"
            );
        }

        let logs = request_logs(
            &db,
            &GatewayRequestLogFilters {
                cli_key: Some(GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
                provider_name: Some("Alpha".to_string()),
                model: Some("sonnet".to_string()),
                status_code: Some(200),
                ..GatewayRequestLogFilters::default()
            },
            0,
            10,
            true,
        )
        .expect("request logs");

        assert_eq!(logs.total, 1);
        assert_eq!(logs.data.len(), 1);
        assert_eq!(
            logs.data[0].provider_name.as_deref(),
            Some("Alpha Provider")
        );
        assert_eq!(logs.data[0].provider_id, "provider-alpha");
        assert_eq!(logs.data[0].total_tokens, 30);
        assert_eq!(logs.data[0].reasoning_effort.as_deref(), Some("high"));
        assert!(logs.data[0].success);
        assert_eq!(logs.data[0].route_name.as_deref(), Some("claude_messages"));
        assert_eq!(logs.data[0].method.as_deref(), Some("POST"));
        assert_eq!(logs.data[0].path.as_deref(), Some("/v1/messages"));
    }

    #[test]
    fn record_request_summary_redacts_request_path_query() {
        let db = test_db();
        let mut detail = make_detail("trace-redact-path", "provider-alpha", 200, 0, 0);
        detail.summary.method = "GET".to_string();
        detail.summary.path =
            "/v1beta/models?key=secret&client_version=0.1&access_token=token&api%5Fkey=encoded&api-key=hyphen&client-secret=clientSecretValue"
                .to_string();

        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record summary");

        let path = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT path FROM proxy_request_logs WHERE request_id = 'trace-redact-path'",
                    [],
                    |row| row.get::<_, Option<String>>(0),
                )
                .map_err(|error| error.to_string())
            })
            .expect("path")
            .expect("path should be stored");

        assert_eq!(
            path,
            "/v1beta/models?key=xxx&client_version=0.1&access_token=xxx&api%5Fkey=xxx&api-key=xxx&client-secret=xxx"
        );
        assert!(!path.contains("hyphen"));
        assert!(!path.contains("clientSecretValue"));
    }

    #[test]
    fn provider_filter_matches_visible_provider_id_without_name_match() {
        let db = test_db();
        let detail = make_detail("trace-provider-id", "provider-alpha", 200, 10, 20);

        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record summary");

        let logs = request_logs(
            &db,
            &GatewayRequestLogFilters {
                provider_name: Some("provider-alpha".to_string()),
                ..GatewayRequestLogFilters::default()
            },
            0,
            10,
            true,
        )
        .expect("request logs");

        assert_eq!(logs.total, 1);
        assert_eq!(logs.data[0].provider_id, "provider-alpha");
    }

    /// One reported tool, two stored `app_type` spellings. A filter on the tool
    /// must match both or the property page silently hides half the traffic:
    /// gateway-served requests land under `workbuddy_desktop` (the takeover
    /// key), native transcripts under `workbuddy`.
    #[test]
    fn request_logs_filter_matches_every_app_type_spelling_of_a_tool() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();

        let proxy_row = make_detail_for_cli(
            GatewayCliKey::Workbuddy,
            "trace-workbuddy-proxy",
            "provider-alpha",
            200,
            10,
            5,
        );
        record_request_summary(&db, &settings, &proxy_row).expect("record proxy row");

        // A native transcript row: same tool, the usage-collector spelling.
        let mut native_row = make_detail_for_cli(
            GatewayCliKey::Workbuddy,
            "trace-workbuddy-native",
            "provider-alpha",
            200,
            7,
            3,
        );
        native_row.summary.cli_key = Some(GatewayUsageTool::Workbuddy);
        record_request_summary(&db, &settings, &native_row).expect("record native row");
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE proxy_request_logs SET app_type = 'workbuddy' \
                 WHERE request_id = 'trace-workbuddy-native'",
                [],
            )
            .map_err(|error| error.to_string())
        })
        .unwrap();

        let filters = GatewayRequestLogFilters {
            cli_key: Some(GatewayUsageToolFilter::from(GatewayUsageTool::Workbuddy)),
            ..Default::default()
        };
        let logs = request_logs(&db, &filters, 0, 100, true).expect("filtered request logs");
        let mut trace_ids = logs
            .data
            .iter()
            .map(|entry| entry.trace_id.as_str())
            .collect::<Vec<_>>();
        trace_ids.sort_unstable();
        assert_eq!(
            trace_ids,
            vec!["trace-workbuddy-native", "trace-workbuddy-proxy"],
            "both app_type spellings belong to the Workbuddy filter"
        );

        let summary = usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Workbuddy)), true)
            .expect("filtered usage summary");
        assert_eq!(summary.total_requests, 2, "the summary agrees with the list");
    }

    /// Plugin agents without a `usage_group` write `app_type = "agent:<id>"`.
    /// The dynamic id cannot be enumerated in a static `IN (...)`, so every
    /// usage query must match the prefix or the rows vanish from the UI.
    #[test]
    fn agent_usage_rows_survive_request_logs_and_statistics() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();

        let mut ungrouped = make_detail("trace-agent-ungrouped", "provider-alpha", 200, 10, 5);
        ungrouped.summary.app_type_override = Some("agent:antigravity_app".to_string());
        record_request_summary(&db, &settings, &ungrouped).expect("record ungrouped agent row");

        // A community agent with its own id exercises the wildcard match; a
        // grouped agent resolves to its declared usage group instead.
        let mut community = make_detail("trace-agent-community", "provider-alpha", 200, 7, 3);
        community.summary.app_type_override = Some("agent:aider".to_string());
        record_request_summary(&db, &settings, &community).expect("record community agent row");

        // A declared `usageGroup` is written verbatim; Antigravity routes its
        // agent traffic into the existing native Antigravity bucket.
        let mut grouped = make_detail("trace-agent-grouped", "provider-alpha", 200, 4, 2);
        grouped.summary.app_type_override = Some("antigravity".to_string());
        record_request_summary(&db, &settings, &grouped).expect("record grouped agent row");

        let filters = GatewayRequestLogFilters {
            cli_key: Some(GatewayUsageToolFilter::from(GatewayUsageTool::Agent)),
            ..Default::default()
        };
        let logs = request_logs(&db, &filters, 0, 100, true).expect("agent request logs");
        let mut trace_ids = logs
            .data
            .iter()
            .map(|entry| entry.trace_id.as_str())
            .collect::<Vec<_>>();
        trace_ids.sort_unstable();
        assert_eq!(trace_ids, vec!["trace-agent-community", "trace-agent-ungrouped"]);

        let summary = usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Agent)), true)
            .expect("agent usage summary");
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.total_tokens, 25);

        let providers = provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Agent)), true)
            .expect("agent provider stats");
        assert_eq!(
            providers
                .iter()
                .map(|stats| stats.request_count)
                .sum::<u64>(),
            2
        );

        let grouped_summary =
            usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Antigravity)), true)
                .expect("grouped agent summary");
        assert_eq!(grouped_summary.total_requests, 1);
        assert_eq!(grouped_summary.total_tokens, 6);
    }

    /// `/plugin/*` and Magpie root requests land in the built-in `plugin`
    /// bucket and remain filterable through every usage read path.
    #[test]
    fn plugin_usage_rows_survive_request_logs_and_statistics() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        let filter = GatewayUsageToolFilter::from(GatewayUsageTool::Plugin);

        let mut plugin_row = make_detail("trace-plugin", "provider-plugin", 200, 10, 5);
        plugin_row.summary.app_type_override = Some("plugin".to_string());
        plugin_row.summary.cli_key = Some(GatewayUsageTool::Plugin);
        plugin_row.summary.route_name = "plugin".to_string();
        plugin_row.summary.trace_id = "SESSION:plugin:provider-plugin:msg_1".to_string();
        record_request_summary(&db, &settings, &plugin_row).expect("record plugin row");

        let mut magpie_row = make_detail("trace-magpie", "provider-plugin", 200, 20, 7);
        magpie_row.summary.app_type_override = Some("plugin".to_string());
        magpie_row.summary.cli_key = Some(GatewayUsageTool::Plugin);
        magpie_row.summary.route_name = "magpie".to_string();
        magpie_row.summary.trace_id = "SESSION:plugin:provider-plugin:msg_2".to_string();
        record_request_summary(&db, &settings, &magpie_row).expect("record magpie row");

        // A native row stays outside the plugin filter.
        record_request_summary(
            &db,
            &settings,
            &make_detail("trace-claude", "provider-claude", 200, 4, 2),
        )
        .expect("record native row");

        let logs = request_logs(
            &db,
            &GatewayRequestLogFilters {
                cli_key: Some(filter.clone()),
                ..Default::default()
            },
            0,
            100,
            true,
        )
        .expect("plugin request logs");
        let mut trace_ids = logs
            .data
            .iter()
            .map(|entry| entry.trace_id.as_str())
            .collect::<Vec<_>>();
        trace_ids.sort_unstable();
        assert_eq!(
            trace_ids,
            vec![
                "SESSION:plugin:provider-plugin:msg_1",
                "SESSION:plugin:provider-plugin:msg_2"
            ]
        );
        assert!(logs
            .data
            .iter()
            .all(|entry| entry.cli_key == GatewayUsageTool::Plugin
                && entry.app_type.as_deref() == Some("plugin")));

        let summary = usage_summary(&db, None, None, Some(&filter), true).expect("plugin summary");
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.total_tokens, 42);

        let providers =
            provider_stats(&db, None, None, Some(&filter), true).expect("plugin provider stats");
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].cli_key, GatewayUsageTool::Plugin);
        assert_eq!(providers[0].app_type.as_deref(), Some("plugin"));
        assert_eq!(providers[0].request_count, 2);

        let models = model_stats(&db, None, None, Some(&filter), true).expect("plugin model stats");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].cli_key, GatewayUsageTool::Plugin);
        assert_eq!(models[0].request_count, 2);
        assert_eq!(models[0].total_tokens, 42);

        let by_cli = usage_summary_by_cli(&db, None, None, true).expect("summary by cli");
        let plugin_summary = by_cli
            .iter()
            .find(|item| item.cli_key == GatewayUsageTool::Plugin)
            .expect("plugin row in summary by cli");
        assert_eq!(plugin_summary.app_type.as_deref(), Some("plugin"));
        assert_eq!(plugin_summary.summary.total_requests, 2);
    }

    /// A provider saved under `agent:<id>` must resolve its display name for
    /// request rows that carry the same dynamic app_type.
    #[test]
    fn agent_provider_names_resolve_for_the_agent_app_type() {
        let db = test_db();
        insert_agent_provider(&db, "aider", "provider-aider", "Aider Channel");
        let mut detail = make_detail_for_cli(
            GatewayCliKey::Kimi,
            "trace-agent-aider-name",
            "provider-aider",
            200,
            3,
            2,
        );
        detail.summary.app_type_override = Some("agent:aider".to_string());
        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record agent request");

        let providers = provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Agent)), true)
            .expect("agent provider stats");
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].provider_name.as_deref(), Some("Aider Channel"));
    }

    /// A manifest `usageGroup` makes the request row use a native app_type
    /// (`antigravity`), while the provider row stays in `agent:antigravity_app`.
    /// The provider name must still resolve.
    #[test]
    fn grouped_agent_provider_names_fall_back_to_the_agent_scope() {
        let db = test_db();
        insert_agent_provider(
            &db,
            "antigravity_app",
            "provider-agy-agent",
            "Antigravity Agent Channel",
        );
        let mut detail = make_detail_for_cli(
            GatewayCliKey::Gemini,
            "trace-agent-grouped-name",
            "provider-agy-agent",
            200,
            4,
            2,
        );
        detail.summary.app_type_override = Some("antigravity".to_string());
        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record grouped agent request");

        let providers = provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Antigravity)), true)
            .expect("grouped provider stats");
        assert_eq!(providers.len(), 1);
        assert_eq!(
            providers[0].provider_name.as_deref(),
            Some("Antigravity Agent Channel")
        );
    }

    /// The exact shared-scope provider must win over the generic agent
    /// fallback when both carry the same id.
    #[test]
    fn exact_shared_scope_provider_name_wins_over_the_agent_fallback() {
        let db = test_db();
        insert_agent_provider(
            &db,
            "antigravity",
            "shared-provider",
            "Shared Scope Channel",
        );
        insert_agent_provider(
            &db,
            "antigravity_app",
            "shared-provider",
            "Usage Group Fallback Channel",
        );
        let mut detail = make_detail_for_cli(
            GatewayCliKey::Antigravity,
            "trace-native-priority",
            "shared-provider",
            200,
            2,
            1,
        );
        detail.summary.app_type_override = Some("antigravity".to_string());
        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record antigravity request");

        let providers = provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::Antigravity)), true)
            .expect("antigravity provider stats");
        assert_eq!(providers.len(), 1);
        assert_eq!(
            providers[0].provider_name.as_deref(),
            Some("Shared Scope Channel")
        );
    }

    /// Filtering by provider display name must also find grouped agent rows,
    /// which are filed under a non-agent app_type.
    #[test]
    fn provider_name_filter_finds_grouped_agent_rows() {
        let db = test_db();
        insert_agent_provider(
            &db,
            "antigravity_app",
            "provider-agy-filter",
            "Antigravity Agent Channel",
        );
        let mut detail = make_detail_for_cli(
            GatewayCliKey::Gemini,
            "trace-filter-grouped-agent",
            "provider-agy-filter",
            200,
            2,
            1,
        );
        detail.summary.app_type_override = Some("antigravity".to_string());
        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record grouped agent request");

        let filters = GatewayRequestLogFilters {
            provider_name: Some("Antigravity Agent".to_string()),
            ..Default::default()
        };
        let logs = request_logs(&db, &filters, 0, 100, true).expect("filtered request logs");
        assert_eq!(logs.data.len(), 1);
        assert_eq!(logs.data[0].trace_id, "trace-filter-grouped-agent");
    }

    #[test]
    fn custom_channel_provider_name_resolves_in_logs_stats_and_filter() {
        let db = test_db();
        let channel_id = "custom-channel-alpha";
        let now = Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            crate::db::helpers::db_put(
                conn,
                crate::db::schema::DbTable::PluginEntity(
                    crate::db::schema::PluginEntityKind::CustomChannel,
                ),
                channel_id,
                &serde_json::json!({
                    "id": channel_id,
                    "name": "Relay Alpha Channel",
                    "protocol": "openai-chat",
                    "baseUrl": "https://relay.example.test/v1",
                    "apiKey": "sk-test-placeholder",
                    "enabled": true,
                    "createdAt": now,
                    "updatedAt": now,
                }),
            )
        })
        .expect("insert custom channel");

        let detail = make_detail_for_cli(
            GatewayCliKey::Claude,
            "trace-custom-channel-429",
            channel_id,
            429,
            0,
            0,
        );
        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record custom channel request");

        let all_logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 100, true)
            .expect("list request logs");
        assert_eq!(all_logs.data.len(), 1);
        assert_eq!(all_logs.data[0].provider_id, channel_id);
        assert_eq!(
            all_logs.data[0].provider_name.as_deref(),
            Some("Relay Alpha Channel")
        );

        let provider_rows =
            provider_stats(&db, None, None, None, true).expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(provider_rows[0].provider_id, channel_id);
        assert_eq!(
            provider_rows[0].provider_name.as_deref(),
            Some("Relay Alpha Channel")
        );

        let matched = request_logs(
            &db,
            &GatewayRequestLogFilters {
                provider_name: Some("relay alpha".to_string()),
                ..Default::default()
            },
            0,
            100,
            true,
        )
        .expect("filter by custom channel display name");
        assert_eq!(matched.data.len(), 1);
        assert_eq!(matched.data[0].trace_id, "trace-custom-channel-429");

        let unmatched = request_logs(
            &db,
            &GatewayRequestLogFilters {
                provider_name: Some("nonexistent-channel".to_string()),
                ..Default::default()
            },
            0,
            100,
            true,
        )
        .expect("filter by non-matching name");
        assert!(unmatched.data.is_empty());
    }

    #[test]
    fn request_logs_can_exclude_model_list_requests() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();

        let mut model_list = make_detail("trace-model-list", "provider-alpha", 200, 0, 0);
        model_list.summary.method = "GET".to_string();
        model_list.summary.path = "/v1/models".to_string();
        model_list.summary.requested_model = None;
        model_list.summary.upstream_model_id = None;
        record_request_summary(&db, &settings, &model_list).expect("record model list");

        let mut model_list_with_query =
            make_detail("trace-model-list-query", "provider-alpha", 200, 0, 0);
        model_list_with_query.summary.method = "GET".to_string();
        model_list_with_query.summary.path = "/v1beta/models?key=secret".to_string();
        model_list_with_query.summary.requested_model = None;
        model_list_with_query.summary.upstream_model_id = None;
        record_request_summary(&db, &settings, &model_list_with_query)
            .expect("record model list with query");

        let mut list_models = make_detail("trace-list-models", "provider-alpha", 200, 0, 0);
        list_models.summary.method = "GET".to_string();
        list_models.summary.path = "/v1beta/models:listModels".to_string();
        list_models.summary.requested_model = None;
        list_models.summary.upstream_model_id = None;
        record_request_summary(&db, &settings, &list_models).expect("record listModels");

        let chat = make_detail("trace-chat", "provider-alpha", 200, 10, 20);
        record_request_summary(&db, &settings, &chat).expect("record chat");

        let all_logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("all request logs");
        assert_eq!(all_logs.total, 4);

        let filtered = request_logs(
            &db,
            &GatewayRequestLogFilters {
                exclude_model_list: Some(true),
                ..GatewayRequestLogFilters::default()
            },
            0,
            10,
            true,
        )
        .expect("filtered request logs");

        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.data.len(), 1);
        assert_eq!(filtered.data[0].trace_id, "trace-chat");
        assert_eq!(filtered.data[0].method.as_deref(), Some("POST"));
    }

    #[test]
    fn record_request_summary_persists_cache_tokens_and_calculates_cost() {
        let db = test_db();
        let mut detail = make_detail("trace-cache", "provider-alpha", 200, 1000, 500);
        detail.summary.cache_read_tokens = Some(200);
        detail.summary.cache_creation_tokens = Some(100);
        detail.summary.total_tokens = Some(1800);
        detail.summary.first_token_ms = Some(250);
        detail.summary.is_streaming = true;

        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record summary");

        let row = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT cache_read_tokens, cache_creation_tokens, total_cost_usd,
                            latency_ms, first_token_ms, is_streaming
                     FROM proxy_request_logs
                     WHERE request_id = 'trace-cache'",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, Option<i64>>(4)?,
                            row.get::<_, i64>(5)?,
                        ))
                    },
                )
                .map_err(|error| error.to_string())
            })
            .expect("row");

        assert_eq!(row.0, 200);
        assert_eq!(row.1, 100);
        assert!(row.2.parse::<f64>().unwrap() > 0.0);
        assert_eq!(row.3, 250);
        assert_eq!(row.4, Some(250));
        assert_eq!(row.5, 1);
    }

    /// Fast/Ultrafast billing is opt-in per channel: with no provider multiplier
    /// the tier is still recorded at the standard price, and a configured one
    /// stacks on top of the provider cost multiplier.
    #[test]
    fn service_tier_multiplier_stacks_on_the_provider_multiplier() {
        let db = test_db();
        insert_model_pricing(&db, "gpt-5.6-sol", "1", "0");

        let settings = ProxyGatewaySettings::default();
        // Both the provider multiplier and the tier multiplier are resolved by
        // the runtime/observability and travel on the summary.
        let record = |trace_id: &str, service_tier: Option<&str>, tier_multiplier: Option<&str>| {
            let mut detail = make_detail_for_cli(
                GatewayCliKey::Codex,
                trace_id,
                "provider-alpha",
                200,
                1_000_000,
                0,
            );
            detail.summary.requested_model = Some("gpt-5.6-sol".to_string());
            detail.summary.upstream_model_id = Some("gpt-5.6-sol".to_string());
            detail.summary.cost_multiplier = Some("2".to_string());
            detail.summary.service_tier = service_tier.map(str::to_string);
            detail.summary.service_tier_multiplier = tier_multiplier.map(str::to_string);
            record_request_summary(&db, &settings, &detail).expect("record summary");
            db.with_conn(|conn| {
                conn.query_row(
                    "SELECT total_cost_usd, service_tier FROM proxy_request_logs WHERE request_id = ?1",
                    [trace_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .map_err(|error| error.to_string())
            })
            .expect("cost row")
        };

        // No surcharge configured: the tier is recorded but the price stays standard.
        let (standard_cost, standard_tier) = record("trace-tier-standard", Some("fast"), Some("1.0"));
        assert_eq!(standard_cost, "2.000000");
        assert_eq!(standard_tier.as_deref(), Some("fast"));

        // 1 USD base × provider 2 × fast 2.5.
        let (fast_cost, fast_tier) = record("trace-tier-fast", Some("fast"), Some("2.5"));
        assert_eq!(fast_cost, "5.000000");
        assert_eq!(fast_tier.as_deref(), Some("fast"));

        // 1 USD base × provider 2 × ultrafast 6.
        let (ultrafast_cost, _) = record("trace-tier-ultrafast", Some("ultrafast"), Some("6"));
        assert_eq!(ultrafast_cost, "12.000000");

        // A request that declares no premium tier keeps the plain provider multiplier.
        let (no_tier_cost, no_tier) = record("trace-tier-none", None, None);
        assert_eq!(no_tier_cost, "2.000000");
        assert_eq!(no_tier, None);
    }

    /// The compaction label survives the SQLite round trip on both the list
    /// query and the summary fallback, and stays NULL on rows that predate the
    /// column so an old log reads as "not a compaction turn" rather than a guess.
    #[test]
    fn compaction_mode_round_trips_and_defaults_to_absent() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        for (trace_id, mode) in [
            ("trace-compact-native", Some("native")),
            ("trace-compact-simulated", Some("simulated")),
            ("trace-compact-none", None),
        ] {
            let mut detail = make_detail_for_cli(GatewayCliKey::Codex, trace_id, "provider-alpha", 200, 1_000, 20);
            detail.summary.compaction_mode = mode.map(str::to_string);
            record_request_summary(&db, &settings, &detail).expect("record summary");
        }

        for (trace_id, expected) in [
            ("trace-compact-native", Some("native")),
            ("trace-compact-simulated", Some("simulated")),
            ("trace-compact-none", None),
        ] {
            let stored: Option<String> = db
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT compaction_mode FROM proxy_request_logs WHERE request_id = ?1",
                        [trace_id],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .map_err(|error| error.to_string())
                })
                .expect("stored label");
            assert_eq!(stored.as_deref(), expected, "{trace_id}");

            let fallback = request_log_detail_from_summary(&db, trace_id)
                .expect("fallback detail")
                .expect("summary detail exists");
            assert_eq!(
                fallback.summary.compaction_mode.as_deref(),
                expected,
                "{trace_id} must survive the summary fallback"
            );
        }
    }

    /// Only the tools actually invoked reach the compact column, and a request
    /// with none observed stores NULL rather than an empty array: "not
    /// inspected" and "inspected, nothing ran" must stay distinguishable so the
    /// list never renders a negative it cannot prove.
    #[test]
    fn native_tools_used_records_only_invoked_tools_and_stays_null_otherwise() {
        use super::super::types::GatewayNativeToolRecord;

        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        let tool = |kind: &str, declared, forwarded, used| GatewayNativeToolRecord {
            kind: kind.to_string(),
            declared,
            forwarded,
            used,
        };
        let cases: [(&str, Vec<GatewayNativeToolRecord>); 3] = [
            // Declared and forwarded but never called: not usage.
            (
                "trace-tools-declared-only",
                vec![tool("web_search", true, true, false)],
            ),
            // A provider-side default search the client never declared.
            ("trace-tools-used", vec![tool("web_search", false, false, true)]),
            ("trace-tools-none", Vec::new()),
        ];
        for (trace_id, native_tools) in cases {
            let mut detail =
                make_detail_for_cli(GatewayCliKey::Codex, trace_id, "provider-alpha", 200, 1_000, 20);
            detail.native_tools = native_tools;
            record_request_summary(&db, &settings, &detail).expect("record summary");
        }
        // Neighbouring compact columns must stay independent: a column-index
        // slip in the read path would silently return the wrong one, and every
        // one of these is NULL or a short string, so only a distinct sentinel
        // catches it.
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE proxy_request_logs SET compaction_mode = 'native', service_tier = 'ultrafast'
                 WHERE request_id = 'trace-tools-used'",
                [],
            )
            .map_err(|error| error.to_string())
        })
        .expect("label neighbours");

        let stored = |trace_id: &str| -> Option<String> {
            db.with_conn(|conn| {
                conn.query_row(
                    "SELECT native_tools_used FROM proxy_request_logs WHERE request_id = ?1",
                    [trace_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .map_err(|error| error.to_string())
            })
            .expect("stored column")
        };
        assert_eq!(stored("trace-tools-declared-only"), None);
        assert_eq!(stored("trace-tools-used").as_deref(), Some(r#"["web_search"]"#));
        assert_eq!(stored("trace-tools-none"), None);

        // The list DTO carries it; the summary fallback detail rebuilds the
        // single dimension it can prove.
        let listed = request_logs(
            &db,
            &GatewayRequestLogFilters::default(),
            0,
            MAX_PAGE_SIZE,
            true,
        )
        .expect("list requests");
        let used_row = listed
            .data
            .iter()
            .find(|row| row.trace_id == "trace-tools-used")
            .expect("used row listed");
        assert_eq!(used_row.native_tools_used, vec!["web_search".to_string()]);
        let unused_row = listed
            .data
            .iter()
            .find(|row| row.trace_id == "trace-tools-declared-only")
            .expect("declared-only row listed");
        assert!(unused_row.native_tools_used.is_empty());

        let fallback = request_log_detail_from_summary(&db, "trace-tools-used")
            .expect("fallback detail")
            .expect("summary detail exists");
        assert_eq!(fallback.native_tools, vec![tool("web_search", false, false, true)]);
    }

    #[test]
    fn request_log_detail_falls_back_to_sqlite_summary() {
        let db = test_db();
        let mut detail = make_detail("trace-summary-detail", "provider-alpha", 200, 10, 20);
        detail.summary.cache_read_tokens = Some(3);
        detail.summary.cache_creation_tokens = Some(2);
        detail.summary.total_tokens = Some(35);
        detail.summary.cost_multiplier = Some("1.75".to_string());
        detail.summary.pricing_model_source = Some("requested".to_string());
        detail.summary.reasoning_effort = Some("xhigh".to_string());
        detail.summary.service_tier = Some("ultrafast".to_string());

        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record summary");

        let fallback = request_log_detail_from_summary(&db, "trace-summary-detail")
            .expect("fallback detail")
            .expect("summary detail exists");

        assert_eq!(fallback.summary.trace_id, "trace-summary-detail");
        assert_eq!(fallback.summary.input_tokens, Some(10));
        assert_eq!(fallback.summary.output_tokens, Some(20));
        assert_eq!(fallback.summary.cache_read_tokens, Some(3));
        assert_eq!(fallback.summary.cache_creation_tokens, Some(2));
        assert_eq!(fallback.summary.total_tokens, Some(35));
        assert_eq!(fallback.summary.reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(fallback.summary.service_tier.as_deref(), Some("ultrafast"));
        assert_eq!(fallback.summary.cost_multiplier.as_deref(), Some("1.75"));
        assert_eq!(
            fallback.summary.pricing_model_source.as_deref(),
            Some("requested")
        );
        assert_eq!(fallback.summary.route_name, "claude_messages");
        assert_eq!(fallback.summary.method, "POST");
        assert_eq!(fallback.summary.path, "/v1/messages");
        assert!(fallback.request_body.is_none());
        assert!(fallback.response_body.is_none());
    }

    #[test]
    fn request_log_detail_summary_fallback_preserves_missing_method() {
        let db = test_db();
        let mut detail = make_detail("trace-summary-missing-method", "provider-alpha", 200, 0, 0);
        detail.summary.method = String::new();
        detail.summary.path = "/openai/v1/models".to_string();

        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record summary");

        let fallback = request_log_detail_from_summary(&db, "trace-summary-missing-method")
            .expect("fallback detail")
            .expect("summary detail exists");

        assert_eq!(fallback.summary.method, "");
        assert_eq!(fallback.summary.path, "/openai/v1/models");
    }

    #[test]
    fn record_request_summary_skips_identical_proxy_semantic_replay() {
        let db = test_db();
        let detail = make_detail("SESSION:msg_stable", "provider-alpha", 200, 11, 7);

        assert!(matches!(
            record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
                .expect("first write"),
            RecordRequestSummaryOutcome::Written { .. }
        ));
        // With an attached detail locator, identical proxy semantics must skip.
        update_request_detail_locator(
            &db,
            "SESSION:msg_stable",
            Some("stable-detail.jsonl"),
            Some(1),
        )
        .expect("attach locator");
        assert_eq!(
            record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
                .expect("identical replay"),
            RecordRequestSummaryOutcome::Skipped
        );

        let count: i64 = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM proxy_request_logs WHERE request_id = 'SESSION:msg_stable'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())
            })
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn record_request_summary_uses_collision_fallback_for_different_semantics() {
        let db = test_db();
        let first = make_detail("SESSION:codex:p1:resp_1", "provider-alpha", 200, 10, 1);
        let mut second = make_detail("SESSION:codex:p1:resp_1", "provider-alpha", 200, 99, 5);
        second.summary.upstream_model_id = Some("other-model".to_string());

        assert!(matches!(
            record_request_summary(&db, &ProxyGatewaySettings::default(), &first)
                .expect("first write"),
            RecordRequestSummaryOutcome::Written {
                request_id,
                collision: false
            } if request_id == "SESSION:codex:p1:resp_1"
        ));
        let second_outcome = record_request_summary(&db, &ProxyGatewaySettings::default(), &second)
            .expect("collision fallback write");
        match second_outcome {
            RecordRequestSummaryOutcome::Written {
                request_id,
                collision,
            } => {
                assert!(collision);
                assert!(request_id.starts_with("SESSION:codex:p1:resp_1:collision:"));
            }
            RecordRequestSummaryOutcome::Skipped
            | RecordRequestSummaryOutcome::NeedsDetail { .. } => {
                panic!("expected collision write")
            }
        }

        let ids = db
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT request_id FROM proxy_request_logs
                         WHERE request_id = 'SESSION:codex:p1:resp_1'
                            OR request_id LIKE 'SESSION:codex:p1:resp_1:collision:%'
                         ORDER BY request_id",
                    )
                    .map_err(|error| error.to_string())?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|error| error.to_string())?;
                let mut values = Vec::new();
                for row in rows {
                    values.push(row.map_err(|error| error.to_string())?);
                }
                Ok(values)
            })
            .expect("ids");
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], "SESSION:codex:p1:resp_1");
        assert!(ids[1].starts_with("SESSION:codex:p1:resp_1:collision:"));
    }

    #[test]
    fn record_request_summary_upgrades_session_import_row_and_keeps_existing_detail() {
        let db = test_db();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, request_model,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    input_cost_usd, output_cost_usd, cache_read_cost_usd, cache_creation_cost_usd,
                    total_cost_usd, latency_ms, status_code, created_at, data_source,
                    detail_file, detail_offset, session_id
                ) VALUES (
                    'SESSION:msg_upgrade', 'session', 'claude', 'claude-sonnet', NULL,
                    1, 1, 0, 0, '0', '0', '0', '0', '0', 0, 200,
                    CAST(strftime('%s', 'now') AS INTEGER), 'session',
                    'old-detail.jsonl', 42, 'imported-session-x'
                )",
                [],
            )
            .map_err(|error| error.to_string())
        })
        .expect("seed session row");

        let detail = make_detail("SESSION:msg_upgrade", "provider-alpha", 200, 10, 20);
        assert!(matches!(
            record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
                .expect("upgrade session row"),
            RecordRequestSummaryOutcome::Written { .. }
        ));

        let (provider_id, data_source, input_tokens, detail_file, detail_offset, session_id): (
            String,
            String,
            i64,
            Option<String>,
            Option<i64>,
            Option<String>,
        ) = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT provider_id, data_source, input_tokens, detail_file, detail_offset, session_id
                     FROM proxy_request_logs WHERE request_id = 'SESSION:msg_upgrade'",
                    [],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .map_err(|error| error.to_string())
            })
            .expect("upgraded row");
        assert_eq!(provider_id, "provider-alpha");
        assert_eq!(data_source, "proxy");
        assert_eq!(input_tokens, 10);
        assert_eq!(detail_file.as_deref(), Some("old-detail.jsonl"));
        assert_eq!(detail_offset, Some(42));
        assert_eq!(session_id.as_deref(), Some("imported-session-x"));
    }

    #[test]
    fn record_request_summary_allows_detail_retry_when_locator_missing() {
        let db = test_db();
        let detail = make_detail("SESSION:msg_half_write", "provider-alpha", 200, 10, 20);
        assert!(matches!(
            record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
                .expect("first summary write"),
            RecordRequestSummaryOutcome::Written {
                request_id,
                collision: false
            } if request_id == "SESSION:msg_half_write"
        ));

        // First write left summary without detail locator (detail half-write failure).
        let first_replay = record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("detail retry plan");
        assert!(matches!(
            first_replay,
            RecordRequestSummaryOutcome::NeedsDetail {
                request_id
            } if request_id == "SESSION:msg_half_write"
        ));

        // After a locator is attached, identical semantics must skip again.
        update_request_detail_locator(
            &db,
            "SESSION:msg_half_write",
            Some("retry-detail.jsonl"),
            Some(7),
        )
        .expect("attach locator");
        assert!(matches!(
            record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
                .expect("skip after detail attached"),
            RecordRequestSummaryOutcome::Skipped
        ));

        let count: i64 = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM proxy_request_logs WHERE request_id = 'SESSION:msg_half_write'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())
            })
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn record_request_summary_retries_when_detail_locator_is_partial() {
        for (request_id, detail_file, detail_offset) in [
            ("SESSION:msg_file_only", Some("partial.jsonl"), None),
            ("SESSION:msg_offset_only", None, Some(9)),
        ] {
            let db = test_db();
            let detail = make_detail(request_id, "provider-alpha", 200, 10, 20);
            assert!(matches!(
                record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
                    .expect("first summary write"),
                RecordRequestSummaryOutcome::Written { .. }
            ));
            update_request_detail_locator(&db, request_id, detail_file, detail_offset)
                .expect("attach partial locator");

            assert!(matches!(
                record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
                    .expect("partial locator retry plan"),
                RecordRequestSummaryOutcome::NeedsDetail {
                    request_id: retry_request_id
                } if retry_request_id == request_id
            ));
        }
    }

    #[test]
    fn record_request_summary_uses_requested_pricing_model_source() {
        let db = test_db();
        insert_model_pricing(&db, "pricing-request-model", "1", "2");
        insert_model_pricing(&db, "pricing-upstream-model", "100", "200");
        let mut detail = make_detail(
            "trace-request-pricing",
            "provider-alpha",
            200,
            1_000_000,
            500_000,
        );
        detail.summary.requested_model = Some("pricing-request-model".to_string());
        detail.summary.upstream_model_id = Some("pricing-upstream-model".to_string());
        detail.summary.pricing_model_source = Some("requested".to_string());
        detail.summary.cost_multiplier = Some("2".to_string());

        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record summary");

        let row = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT total_cost_usd, pricing_model_source
                     FROM proxy_request_logs
                     WHERE request_id = 'trace-request-pricing'",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .map_err(|error| error.to_string())
            })
            .expect("request pricing row");

        assert_eq!(row.0, "4.000000");
        assert_eq!(row.1, "requested");
    }

    #[test]
    fn load_provider_names_resolves_grok_provider_display_name() {
        let db = test_db();
        insert_provider_for_cli(
            &db,
            GatewayCliKey::Grok,
            "provider-grok",
            "Grok Display Name",
        );
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail_for_cli(
                GatewayCliKey::Grok,
                "trace-grok",
                "provider-grok",
                200,
                9,
                4,
            ),
        )
        .expect("record grok summary");

        let provider_rows = provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Grok))), true)
            .expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(provider_rows[0].provider_id, "provider-grok");
        assert_eq!(
            provider_rows[0].provider_name.as_deref(),
            Some("Grok Display Name"),
            "Grok usage rows must resolve display names from grok_provider"
        );
        assert_eq!(provider_rows[0].request_count, 1);
        assert_eq!(provider_rows[0].total_tokens, 13);
    }

    #[test]
    fn load_provider_names_resolves_antigravity_provider_display_name_from_agent_scope() {
        let db = test_db();
        insert_agent_provider(
            &db,
            "antigravity",
            "provider-agy",
            "Antigravity Agent Display Name",
        );
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail_for_cli(
                GatewayCliKey::Antigravity,
                "trace-agy",
                "provider-agy",
                200,
                12,
                8,
            ),
        )
        .expect("record antigravity summary");

        let provider_rows = provider_stats(
            &db,
            None,
            None,
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Antigravity))),
            true,
        )
        .expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(provider_rows[0].provider_id, "provider-agy");
        assert_eq!(
            provider_rows[0].provider_name.as_deref(),
            Some("Antigravity Agent Display Name"),
            "Antigravity usage rows must resolve display names from agent:antigravity"
        );
        assert_eq!(provider_rows[0].request_count, 1);
        assert_eq!(provider_rows[0].total_tokens, 20);
    }

    #[test]
    fn kimi_usage_rows_appear_in_request_logs_and_resolve_provider_name() {
        let db = test_db();
        insert_provider_for_cli(&db, GatewayCliKey::Kimi, "provider-kimi", "Relay Kimi");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail_for_cli(
                GatewayCliKey::Kimi,
                "trace-kimi",
                "provider-kimi",
                200,
                9,
                4,
            ),
        )
        .expect("record kimi summary");

        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("request logs");
        assert_eq!(logs.total, 1);
        assert_eq!(logs.data.len(), 1);
        assert_eq!(logs.data[0].cli_key, GatewayUsageTool::Kimi);
        assert_eq!(
            logs.data[0].provider_name.as_deref(),
            Some("Relay Kimi"),
            "Kimi request rows must not be dropped and must resolve display names from kimi_provider"
        );

        let provider_rows = provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Kimi))), true)
            .expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(
            provider_rows[0].provider_name.as_deref(),
            Some("Relay Kimi")
        );
    }

    #[test]
    fn usage_summary_and_stats_read_recorded_summaries() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail("trace-success", "provider-alpha", 200, 11, 5),
        )
        .expect("record success");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail("trace-error", "provider-alpha", 500, 7, 3),
        )
        .expect("record error");

        let summary = usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("summary");
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.total_input_tokens, 18);
        assert_eq!(summary.total_output_tokens, 8);
        assert_eq!(summary.total_tokens, 26);
        assert_eq!(summary.success_rate, 50.0);

        let provider_rows =
            provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
                .expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(
            provider_rows[0].provider_name.as_deref(),
            Some("Alpha Provider")
        );
        assert_eq!(provider_rows[0].request_count, 2);
        assert_eq!(provider_rows[0].success_rate, 50.0);

        let model_rows = model_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("model stats");
        assert_eq!(model_rows.len(), 1);
        assert_eq!(model_rows[0].request_count, 2);
        assert_eq!(model_rows[0].total_tokens, 26);
        assert_eq!(model_rows[0].success_rate, Some(50.0));
        assert_eq!(model_rows[0].cache_hit_rate, Some(0.0));
    }

    #[test]
    fn unrouted_local_rejects_stay_in_request_logs_but_stay_out_of_stats_and_rollups() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        let ended_at = Utc::now() - Duration::days(60);

        let mut cooling_down = make_detail("trace-cooling-down", "unknown", 503, 0, 0);
        cooling_down.summary.provider_name = None;
        cooling_down.summary.error_category = Some("cooling_down".to_string());
        cooling_down.summary.success = false;
        cooling_down.summary.first_token_ms = None;
        cooling_down.summary.duration_ms = 19;
        cooling_down.summary.ended_at = ended_at;
        cooling_down.summary.started_at = ended_at - Duration::milliseconds(19);
        cooling_down.summary.requested_model = Some("local-rejected-model".to_string());
        cooling_down.summary.upstream_model_id = Some("upstream/local-rejected-model".to_string());
        record_request_summary(&db, &settings, &cooling_down)
            .expect("record cooling down reject");

        let mut upstream = make_detail("trace-upstream", "provider-alpha", 200, 10, 5);
        upstream.summary.first_token_ms = None;
        upstream.summary.duration_ms = 300;
        upstream.summary.ended_at = ended_at;
        upstream.summary.started_at = ended_at - Duration::milliseconds(300);
        record_request_summary(&db, &settings, &upstream).expect("record upstream success");

        // 1. Request details keep the local rejection for diagnosis.
        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("request logs");
        assert_eq!(logs.total, 2);
        let cooling_row = logs
            .data
            .iter()
            .find(|item| item.trace_id == "trace-cooling-down")
            .expect("cooling down row stays in request details");
        assert_eq!(cooling_row.provider_id, "unknown");
        assert_eq!(cooling_row.status_code, 503);
        assert_eq!(cooling_row.error_category.as_deref(), Some("cooling_down"));
        assert!(!cooling_row.success);

        // Historical archive rows written before this rule are filtered too.
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, request_count, success_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, avg_latency_ms, latency_sample_count
                ) VALUES (
                    '2020-01-01', 'claude', 'unknown', 'anthropic/claude-sonnet-4-5',
                    4, 0, 0, 0, 0, 0, '0.000000', 19, 4
                )",
                [],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert historical unknown rollup");

        let cli_filter = GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude));

        // 2. Usage statistics exclude the unrouted row from every view.
        let summary = usage_summary(&db, None, None, Some(&cli_filter), true)
            .expect("usage summary");
        assert_eq!(summary.total_requests, 1);
        assert_eq!(summary.success_rate, 100.0);
        assert_eq!(summary.total_tokens, 15);

        let provider_rows = provider_stats(&db, None, None, Some(&cli_filter), true)
            .expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(provider_rows[0].provider_id, "provider-alpha");
        assert_eq!(provider_rows[0].request_count, 1);
        assert_eq!(provider_rows[0].success_rate, 100.0);
        assert_eq!(provider_rows[0].avg_latency_ms, Some(300));

        let model_rows = model_stats(&db, None, None, Some(&cli_filter), true)
            .expect("model stats");
        assert_eq!(model_rows.len(), 1);
        assert_eq!(model_rows[0].model, "anthropic/claude-sonnet-4-5");
        assert_eq!(model_rows[0].request_count, 1);
        assert_eq!(model_rows[0].avg_latency_ms, Some(300));

        let trend_start = Utc
            .with_ymd_and_hms(2019, 12, 31, 0, 0, 0)
            .unwrap()
            .timestamp();
        let trend_end = Utc::now().timestamp() + 3600;
        let trend_rows = usage_trends(
            &db,
            Some(trend_start),
            Some(trend_end),
            Some(&cli_filter),
            true,
        )
        .expect("usage trends");
        let trend_requests: u64 = trend_rows.iter().map(|row| row.request_count).sum();
        assert_eq!(trend_requests, 1);

        // 3. Rolling up old details never archives an unknown-provider bucket.
        db.with_conn(|conn| rollup_and_prune(conn, 30))
            .expect("rollup and prune");
        let (unknown_rollups, provider_rollups, remaining_logs) = db
            .with_conn(|conn| {
                let unknown_rollups: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM usage_daily_rollups
                         WHERE provider_id = 'unknown' AND date <> '2020-01-01'",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|error| error.to_string())?;
                let provider_rollups: Vec<(String, i64, i64, i64)> = conn
                    .prepare(
                        "SELECT provider_id, request_count, latency_sample_count, avg_latency_ms
                         FROM usage_daily_rollups
                         WHERE provider_id = 'provider-alpha'
                         ORDER BY date",
                    )
                    .map_err(|error| error.to_string())?
                    .query_map([], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })
                    .map_err(|error| error.to_string())?
                    .collect::<Result<_, _>>()
                    .map_err(|error| error.to_string())?;
                let remaining_logs: i64 = conn
                    .query_row("SELECT COUNT(*) FROM proxy_request_logs", [], |row| row.get(0))
                    .map_err(|error| error.to_string())?;
                Ok((unknown_rollups, provider_rollups, remaining_logs))
            })
            .expect("inspect rollups");
        assert_eq!(unknown_rollups, 0, "unrouted reject must not be archived");
        assert_eq!(
            provider_rollups,
            vec![("provider-alpha".to_string(), 1, 1, 300)]
        );
        assert_eq!(remaining_logs, 0, "rolled-up detail rows are pruned");

        // Archived and historical unknown-provider buckets stay out of statistics.
        let summary_after = usage_summary(&db, None, None, Some(&cli_filter), true)
            .expect("summary after rollup");
        assert_eq!(summary_after.total_requests, 1);
        assert_eq!(summary_after.success_rate, 100.0);
        let providers_after = provider_stats(&db, None, None, Some(&cli_filter), true)
            .expect("provider stats after rollup");
        assert_eq!(providers_after.len(), 1);
        assert_eq!(providers_after[0].provider_id, "provider-alpha");
        assert_eq!(providers_after[0].avg_latency_ms, Some(300));
        let models_after = model_stats(&db, None, None, Some(&cli_filter), true)
            .expect("model stats after rollup");
        assert_eq!(models_after.len(), 1);
        assert_eq!(models_after[0].avg_latency_ms, Some(300));
    }

    #[test]
    fn model_success_rate_ignores_session_placeholder_status() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail("trace-failed", "provider-alpha", 500, 10, 3),
        )
        .expect("record failed proxy request");
        let (stored_model, stored_created_at) = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT model, created_at FROM proxy_request_logs WHERE request_id = 'trace-failed'",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )
                .map_err(|error| error.to_string())
            })
            .expect("read stored proxy summary");
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (request_id, provider_id, app_type, model,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    created_at, status_code, stream_outcome, data_source, total_cost_usd, usage_request_count)
                 VALUES ('trace-session', 'session', 'claude', ?1,
                    90, 3, 100, 0, ?2, 200, NULL, 'session', '0', 1)",
                rusqlite::params![stored_model, stored_created_at],
            )
            .map_err(|error| error.to_string())
        })
        .expect("insert session placeholder row");

        let model_rows = model_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("model stats");
        assert_eq!(model_rows.len(), 1);
        assert_eq!(model_rows[0].request_count, 2);
        // The session row stores the placeholder status 200; the success rate
        // must come from proxy traffic only, otherwise it would read 50.0.
        assert_eq!(model_rows[0].success_rate, Some(0.0));
        // Session cache tokens are real usage and participate in the hit rate:
        // cache_read 100 / (proxy input 10 + session input 90 + cache_read 100).
        assert_eq!(model_rows[0].cache_hit_rate, Some(0.5));
    }

    #[test]
    fn usage_stats_exclude_no_usage_requests_but_include_compact() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail("trace-model", "provider-alpha", 200, 10, 5),
        )
        .expect("record model request");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_no_model_detail(
                "trace-model-list",
                "provider-alpha",
                "GET",
                "/openai/v1/models",
                99,
                88,
            ),
        )
        .expect("record model list request");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_no_model_detail(
                "trace-probe",
                "provider-alpha",
                "HEAD",
                "/gemini/v1beta",
                77,
                66,
            ),
        )
        .expect("record connection probe");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_no_model_detail(
                "trace-generic",
                "provider-alpha",
                "POST",
                "/openai/v1/embeddings",
                55,
                44,
            ),
        )
        .expect("record generic no-model request");
        let mut compact_detail = make_no_model_detail(
            "trace-compact",
            "provider-alpha",
            "POST",
            "/openai/v1/responses/compact",
            3,
            2,
        );
        compact_detail.summary.requested_model = Some("gpt-5-mini".to_string());
        compact_detail.summary.upstream_model_id = Some("openai/gpt-5-mini".to_string());
        record_request_summary(&db, &ProxyGatewaySettings::default(), &compact_detail)
            .expect("record compact request");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_no_model_detail(
                "trace-compact-no-model",
                "provider-alpha",
                "POST",
                "/openai/v1/responses/compact",
                4,
                1,
            ),
        )
        .expect("record no-model compact request");

        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("request logs");
        assert_eq!(logs.total, 6);

        let summary = usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("summary");
        assert_eq!(summary.total_requests, 3);
        assert_eq!(summary.total_input_tokens, 17);
        assert_eq!(summary.total_output_tokens, 8);
        assert_eq!(summary.total_tokens, 25);
        assert_eq!(summary.success_rate, 100.0);

        let provider_rows =
            provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
                .expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(provider_rows[0].provider_id, "provider-alpha");
        assert_eq!(provider_rows[0].request_count, 3);
        assert_eq!(provider_rows[0].total_tokens, 25);

        let model_rows = model_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("model stats");
        let model_map = model_rows
            .iter()
            .map(|item| (item.model.as_str(), item))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(model_map.len(), 2);
        assert_eq!(
            model_map
                .get("anthropic/claude-sonnet-4-5")
                .expect("normal model")
                .request_count,
            1
        );
        assert_eq!(
            model_map
                .get("anthropic/claude-sonnet-4-5")
                .expect("normal model")
                .total_tokens,
            15
        );
        assert_eq!(
            model_map
                .get("openai/gpt-5-mini")
                .expect("compact model")
                .request_count,
            1
        );
        assert_eq!(
            model_map
                .get("openai/gpt-5-mini")
                .expect("compact model")
                .total_tokens,
            5
        );
        assert!(!model_map.contains_key("unknown"));
        assert!(!model_map.contains_key(COMPACT_ROLLUP_MODEL));

        let start = Utc
            .with_ymd_and_hms(2026, 5, 20, 0, 0, 0)
            .unwrap()
            .timestamp();
        let end = Utc
            .with_ymd_and_hms(2026, 5, 20, 23, 59, 59)
            .unwrap()
            .timestamp();
        let trend_rows = usage_trends(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("trends");
        assert_eq!(trend_rows.len(), 1);
        assert_eq!(trend_rows[0].request_count, 3);
        assert_eq!(trend_rows[0].total_tokens, 25);
    }

    #[test]
    fn usage_rollups_count_compact_sentinel_but_hide_it_from_model_stats() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, request_count, success_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, avg_latency_ms
                ) VALUES
                ('2026-05-18', 'claude', 'provider-alpha', 'anthropic/claude-sonnet-4-5',
                    2, 2, 20, 8, 1, 0, '0.100000', 200),
                ('2026-05-18', 'claude', 'provider-alpha', 'openai/gpt-5-mini',
                    1, 1, 3, 2, 0, 0, '0.020000', 120),
                ('2026-05-18', 'claude', 'provider-alpha', '__context_compact__',
                    1, 1, 3, 2, 0, 0, '0.010000', 100),
                ('2026-05-18', 'claude', 'provider-alpha', 'unknown',
                    9, 9, 900, 900, 0, 0, '9.000000', 50)",
                [],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert rollups");

        let start = Utc
            .with_ymd_and_hms(2026, 5, 18, 0, 0, 0)
            .unwrap()
            .timestamp();
        let end = Utc
            .with_ymd_and_hms(2026, 5, 18, 23, 59, 59)
            .unwrap()
            .timestamp();

        let summary = usage_summary(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("summary");
        assert_eq!(summary.total_requests, 4);
        assert_eq!(summary.total_tokens, 39);
        assert_eq!(summary.success_rate, 100.0);

        let provider_rows = provider_stats(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(provider_rows[0].request_count, 4);
        assert_eq!(provider_rows[0].total_tokens, 39);

        let model_rows = model_stats(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("model stats");
        let model_map = model_rows
            .iter()
            .map(|item| (item.model.as_str(), item))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(model_map.len(), 2);
        assert_eq!(
            model_map
                .get("anthropic/claude-sonnet-4-5")
                .expect("normal model")
                .request_count,
            2
        );
        assert_eq!(
            model_map
                .get("anthropic/claude-sonnet-4-5")
                .expect("normal model")
                .total_tokens,
            29
        );
        assert_eq!(
            model_map
                .get("openai/gpt-5-mini")
                .expect("compact model")
                .request_count,
            1
        );
        assert_eq!(
            model_map
                .get("openai/gpt-5-mini")
                .expect("compact model")
                .total_tokens,
            5
        );
        assert!(!model_map.contains_key("unknown"));
        assert!(!model_map.contains_key(COMPACT_ROLLUP_MODEL));

        let trend_rows = usage_trends(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("trends");
        assert_eq!(trend_rows.len(), 1);
        assert_eq!(trend_rows[0].request_count, 4);
        assert_eq!(trend_rows[0].total_tokens, 39);
    }

    #[test]
    fn rollup_and_prune_preserves_valid_compact_model_and_hides_no_model_compact() {
        let db = test_db();
        let old_created_at = Utc::now().timestamp() - 40 * 24 * 60 * 60;
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, request_model,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, latency_ms, status_code, created_at, method, path
                ) VALUES
                ('old-normal', 'provider-alpha', 'claude', 'anthropic/claude-sonnet-4-5', 'claude-sonnet-4-5',
                    10, 5, 0, 0, '0.100000', 200, 200, ?1, 'POST', '/v1/messages'),
                ('old-compact-model', 'provider-alpha', 'claude', 'openai/gpt-5-mini', 'gpt-5-mini',
                    3, 2, 0, 0, '0.020000', 120, 200, ?1, 'POST', '/openai/v1/responses/compact'),
                ('old-compact-no-model', 'provider-alpha', 'claude', 'unknown', NULL,
                    4, 1, 0, 0, '0.010000', 100, 200, ?1, 'POST', '/openai/v1/responses/compact'),
                ('old-model-list', 'provider-alpha', 'claude', 'unknown', NULL,
                    90, 80, 0, 0, '9.000000', 50, 200, ?1, 'GET', '/openai/v1/models')",
                [old_created_at],
            )
            .map_err(|error| error.to_string())?;

            rollup_and_prune(conn, 30)
        })
        .expect("roll up old compact logs");

        let rollup_models = db
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT model, request_count,
                                input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens AS total_tokens
                         FROM usage_daily_rollups
                         ORDER BY model",
                    )
                    .map_err(|error| error.to_string())?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)? as u64,
                            row.get::<_, i64>(2)? as u64,
                        ))
                    })
                    .map_err(|error| error.to_string())?;
                let mut items = Vec::new();
                for row in rows {
                    items.push(row.map_err(|error| error.to_string())?);
                }
                Ok(items)
            })
            .expect("rollup rows");
        assert_eq!(
            rollup_models,
            vec![
                ("__context_compact__".to_string(), 1, 5),
                ("anthropic/claude-sonnet-4-5".to_string(), 1, 15),
                ("openai/gpt-5-mini".to_string(), 1, 5),
            ]
        );

        let summary = usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("summary from rollups");
        assert_eq!(summary.total_requests, 3);
        assert_eq!(summary.total_tokens, 25);

        let model_rows = model_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("model stats");
        let model_map = model_rows
            .iter()
            .map(|item| (item.model.as_str(), item))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(model_map.len(), 2);
        assert_eq!(
            model_map
                .get("anthropic/claude-sonnet-4-5")
                .expect("normal model")
                .total_tokens,
            15
        );
        assert_eq!(
            model_map
                .get("openai/gpt-5-mini")
                .expect("compact model")
                .total_tokens,
            5
        );
        assert!(!model_map.contains_key("unknown"));
        assert!(!model_map.contains_key(COMPACT_ROLLUP_MODEL));
    }

    #[test]
    fn record_request_summary_persists_the_authenticating_api_key() {
        let db = test_db();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        let mut keyed = make_detail("gw-keyed", "provider-a", 200, 10, 4);
        keyed.summary.api_key_id = Some("key-1".to_string());
        record_request_summary(&db, &settings, &keyed).expect("record keyed summary");
        let keyless = make_detail("gw-keyless", "provider-a", 200, 10, 4);
        record_request_summary(&db, &settings, &keyless).expect("record keyless summary");

        db.with_conn(|conn| {
            let keyed_id: Option<String> = conn
                .query_row(
                    "SELECT api_key_id FROM proxy_request_logs WHERE request_id = 'gw-keyed'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())?;
            assert_eq!(keyed_id.as_deref(), Some("key-1"));
            let keyless_id: Option<String> = conn
                .query_row(
                    "SELECT api_key_id FROM proxy_request_logs WHERE request_id = 'gw-keyless'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())?;
            assert_eq!(keyless_id, None, "unattributed rows stay NULL, not ''");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn rollup_and_prune_keeps_api_key_attribution() {
        let db = test_db();
        let old_created_at = Utc::now().timestamp() - 40 * 24 * 60 * 60;
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, input_tokens, output_tokens,
                    total_cost_usd, latency_ms, status_code, created_at, api_key_id
                ) VALUES
                ('old-key-a-1', 'provider-alpha', 'claude', 'model-x', 10, 5,
                 '0.100000', 200, 200, ?1, 'key-a'),
                ('old-key-a-2', 'provider-alpha', 'claude', 'model-x', 20, 10,
                 '0.200000', 200, 200, ?1, 'key-a'),
                ('old-key-b', 'provider-alpha', 'claude', 'model-x', 30, 15,
                 '0.300000', 200, 200, ?1, 'key-b'),
                ('old-keyless', 'provider-alpha', 'claude', 'model-x', 40, 20,
                 '0.400000', 200, 200, ?1, NULL)",
                [old_created_at],
            )
            .map_err(|error| error.to_string())?;
            rollup_and_prune(conn, 30)
        })
        .expect("roll up keyed logs");

        db.with_conn(|conn| {
            let rows: Vec<(String, i64, i64, String)> = conn
                .prepare(
                    "SELECT api_key_id, request_count, success_count, total_cost_usd
                     FROM usage_daily_rollups ORDER BY api_key_id",
                )
                .map_err(|error| error.to_string())?
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .map_err(|error| error.to_string())?
                .collect::<Result<_, _>>()
                .map_err(|error| error.to_string())?;
            assert_eq!(
                rows,
                vec![
                    ("".to_string(), 1, 1, "0.4".to_string()),
                    ("key-a".to_string(), 2, 2, "0.3".to_string()),
                    ("key-b".to_string(), 1, 1, "0.3".to_string()),
                ],
                "each key keeps its own archived bucket"
            );
            let remaining: i64 = conn
                .query_row("SELECT COUNT(*) FROM proxy_request_logs", [], |row| {
                    row.get(0)
                })
                .map_err(|error| error.to_string())?;
            assert_eq!(remaining, 0, "rolled-up detail rows are pruned");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn model_pricing_matching_normalizes_common_provider_wrappers() {
        let db = test_db();

        db.with_conn(|conn| {
            assert!(find_model_pricing(conn, "anthropic/claude-opus-4.8").is_some());
            assert!(find_model_pricing(conn, "global.anthropic.claude-opus-4-8-v1:0").is_some());
            assert!(find_model_pricing(conn, "claude-opus-4-8@20260527").is_some());
            assert!(find_model_pricing(conn, "OpenAI/GPT-5.5@HIGH").is_some());
            assert!(find_model_pricing(conn, "claude-gpt-5.5").is_some());
            assert!(find_model_pricing(conn, "kimi-for-coding").is_none());
            Ok(())
        })
        .expect("pricing normalization assertions");
    }

    #[test]
    fn model_pricing_lookup_reports_the_matched_row_and_match_kind() {
        let db = test_db();
        insert_model_pricing(&db, "lookup-exact-model", "1.25", "5");
        insert_model_pricing(&db, "deepseek-lookup-alpha-0731", "0.5", "2");
        insert_model_pricing(&db, "claude-lookup-alias", "3", "15");

        let exact = find_model_pricing_lookup(&db, "  LOOKUP-EXACT-MODEL  ")
            .unwrap()
            .expect("exact pricing");
        assert_eq!(exact.matched_model_id, "lookup-exact-model");
        assert_eq!(exact.match_kind, ModelPricingMatchKind::Exact);
        assert_eq!(exact.match_kind.as_str(), "exact");
        assert!((exact.input - 1.25).abs() < 1e-9);
        assert!((exact.output - 5.0).abs() < 1e-9);

        // A namespace wrapper only resolves through the fallback matcher, but
        // still reports the real table row.
        let namespaced = find_model_pricing_lookup(&db, "anthropic/lookup-exact-model")
            .unwrap()
            .expect("namespaced pricing");
        assert_eq!(namespaced.match_kind, ModelPricingMatchKind::Fallback);
        assert_eq!(namespaced.matched_model_id, "lookup-exact-model");
        assert_eq!(namespaced.input, exact.input);

        // A shorter family id matches the released variant by prefix.
        let prefix = find_model_pricing_lookup(&db, "deepseek-lookup-alpha")
            .unwrap()
            .expect("prefix pricing");
        assert_eq!(prefix.match_kind, ModelPricingMatchKind::Fallback);
        assert_eq!(prefix.matched_model_id, "deepseek-lookup-alpha-0731");
        assert!((prefix.input - 0.5).abs() < 1e-9);

        // Legacy `-thinking` aliases resolve to the base model row.
        let alias = find_model_pricing_lookup(&db, "claude-lookup-alias-thinking")
            .unwrap()
            .expect("alias pricing");
        assert_eq!(alias.match_kind, ModelPricingMatchKind::Fallback);
        assert_eq!(alias.matched_model_id, "claude-lookup-alias");
        assert!((alias.output - 15.0).abs() < 1e-9);

        assert_eq!(
            find_model_pricing_lookup(&db, "unpriced-model-zz").unwrap(),
            None
        );
        assert_eq!(find_model_pricing_lookup(&db, "   ").unwrap(), None);
    }

    #[test]
    fn prefix_pricing_lookup_escapes_like_wildcards() {
        let db = test_db();
        // `_` is a single-character LIKE wildcard: without escaping the
        // pattern for `deepseek-my_model-v1` would also match this row.
        insert_model_pricing(&db, "deepseek-myxmodel-v1-pro", "10", "10");

        assert_eq!(
            find_model_pricing_lookup(&db, "deepseek-my_model-v1").unwrap(),
            None
        );

        insert_model_pricing(&db, "deepseek-my_model-v1-pro", "2", "8");

        let matched = find_model_pricing_lookup(&db, "deepseek-my_model-v1")
            .unwrap()
            .expect("literal prefix pricing");
        assert_eq!(matched.matched_model_id, "deepseek-my_model-v1-pro");
        assert_eq!(matched.match_kind, ModelPricingMatchKind::Fallback);
        assert!((matched.input - 2.0).abs() < 1e-9);
    }

    #[test]
    fn gateway_billing_and_lookup_prefer_a_row_stored_under_the_raw_model_id() {
        let db = test_db();
        insert_model_pricing(&db, "claude-sonnet-5", "2", "10");
        insert_model_pricing(&db, "anthropic/claude-sonnet-5", "3", "15");
        insert_model_pricing(&db, "my-vendor/custom-v1", "1", "4");

        // Gateway billing (`find_model_pricing`) and session pricing must
        // resolve the same raw row the editor's lookup reports as exact.
        db.with_conn(|conn| {
            let base = find_model_pricing(conn, "claude-sonnet-5").expect("base row");
            assert_eq!(base.input_cost_per_million, Decimal::from(2));
            assert_eq!(base.output_cost_per_million, Decimal::from(10));

            let raw = find_model_pricing(conn, "anthropic/claude-sonnet-5")
                .expect("namespaced row prices the namespaced id");
            assert_eq!(raw.input_cost_per_million, Decimal::from(3));
            assert_eq!(raw.output_cost_per_million, Decimal::from(15));
            assert!(session_model_has_pricing(conn, "anthropic/claude-sonnet-5"));

            let custom = find_model_pricing(conn, "my-vendor/custom-v1")
                .expect("custom namespaced row prices the custom id");
            assert_eq!(custom.input_cost_per_million, Decimal::ONE);
            assert_eq!(custom.output_cost_per_million, Decimal::from(4));
            assert!(session_model_has_pricing(conn, "my-vendor/custom-v1"));
            // The namespaced custom row is the only price source for this id.
            assert!(find_model_pricing(conn, "custom-v1").is_none());
            Ok(())
        })
        .expect("gateway pricing assertions");

        let namespaced = find_model_pricing_lookup(&db, "anthropic/claude-sonnet-5")
            .unwrap()
            .expect("namespaced lookup");
        assert_eq!(namespaced.matched_model_id, "anthropic/claude-sonnet-5");
        assert_eq!(namespaced.match_kind, ModelPricingMatchKind::Exact);
        assert!((namespaced.input - 3.0).abs() < 1e-9);
        assert!((namespaced.output - 15.0).abs() < 1e-9);

        let custom = find_model_pricing_lookup(&db, "my-vendor/custom-v1")
            .unwrap()
            .expect("custom lookup");
        assert_eq!(custom.matched_model_id, "my-vendor/custom-v1");
        assert_eq!(custom.match_kind, ModelPricingMatchKind::Exact);
        assert!((custom.input - 1.0).abs() < 1e-9);
        assert!((custom.output - 4.0).abs() < 1e-9);

        // Without a row under the raw id, the cleaned base row still wins and
        // is reported as a fallback rather than a false exact match.
        let fallback = find_model_pricing_lookup(&db, "openai/claude-sonnet-5")
            .unwrap()
            .expect("fallback lookup");
        assert_eq!(fallback.matched_model_id, "claude-sonnet-5");
        assert_eq!(fallback.match_kind, ModelPricingMatchKind::Fallback);
        assert!((fallback.input - 2.0).abs() < 1e-9);
        assert!((fallback.output - 10.0).abs() < 1e-9);
    }

    #[test]
    fn model_pricing_supports_month_day_releases_and_preserves_exact_prices() {
        let db = test_db();
        // Simulate a database seeded before the exact `-0731` row shipped, so
        // the date-suffix fallback path is still exercised.
        db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM model_pricing WHERE model_id = 'deepseek-v4-flash-0731'",
                [],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("remove exact release row");
        insert_model_pricing(&db, "deepseek-v4-flash", "0.14", "0.28");
        db.with_conn(|conn| {
            let pricing = find_model_pricing(conn, "provider/deepseek-v4-flash-0731-high").unwrap();
            assert_eq!(pricing.input_cost_per_million, Decimal::new(14, 2));
            assert!(session_model_needs_legacy_fallback(
                conn,
                "deepseek-v4-flash-0731"
            ));
            assert!(find_model_pricing(conn, "deepseek-v4-flash-1331").is_none());
            assert!(find_model_pricing(conn, "deepseek-v4-flash-0230").is_none());
            assert!(find_model_pricing(conn, "deepseek-v4-flash-8192").is_none());
            Ok(())
        })
        .unwrap();
        insert_model_pricing(&db, "deepseek-v4-flash-0731", "0", "0");
        db.with_conn(|conn| {
            assert_eq!(
                find_model_pricing(conn, "deepseek-v4-flash-0731")
                    .unwrap()
                    .input_cost_per_million,
                Decimal::ZERO
            );
            assert!(!session_model_needs_legacy_fallback(
                conn,
                "deepseek-v4-flash-0731"
            ));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn model_pricing_resolves_known_thinking_aliases_without_overriding_exact_or_free_models() {
        let db = test_db();
        insert_model_pricing(&db, "claude-opus-4-5-20251101", "5", "25");
        insert_model_pricing(&db, "deepseek-v3.2", "0.28", "0.42");
        insert_model_pricing(&db, "grok-4.5", "2", "6");
        db.with_conn(|conn| {
            let opus = "provider/gemini-claude-opus-4-5-thinking";
            assert_eq!(
                find_model_pricing(conn, opus)
                    .unwrap()
                    .input_cost_per_million,
                Decimal::new(5, 0)
            );
            assert!(session_model_needs_legacy_fallback(conn, opus));
            assert_eq!(
                find_model_pricing(conn, "deepseek-v3.2-thinking")
                    .unwrap()
                    .input_cost_per_million,
                Decimal::new(28, 2)
            );
            assert!(find_model_pricing(conn, "deepseek-v3.2-free").is_none());
            assert!(find_model_pricing(conn, "grok-4.5-thinking").is_none());
            Ok(())
        })
        .unwrap();
        insert_model_pricing(&db, "claude-opus-4-5-thinking", "0", "0");
        insert_model_pricing(&db, "deepseek-v3.2-thinking", "1", "2");
        db.with_conn(|conn| {
            assert_eq!(
                find_model_pricing(conn, "gemini-claude-opus-4-5-thinking")
                    .unwrap()
                    .input_cost_per_million,
                Decimal::ZERO
            );
            assert_eq!(
                find_model_pricing(conn, "deepseek-v3.2-thinking")
                    .unwrap()
                    .input_cost_per_million,
                Decimal::ONE
            );
            assert!(!session_model_needs_legacy_fallback(
                conn,
                "deepseek-v3.2-thinking"
            ));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn model_pricing_prefix_matching_does_not_promote_short_base_to_variant() {
        let db = test_db();

        db.with_conn(|conn| {
            conn.execute("DELETE FROM model_pricing WHERE model_id LIKE 'gpt-5%'", [])
                .map_err(|error| error.to_string())?;
            for (model_id, display_name) in
                [("gpt-5-mini", "GPT-5 Mini"), ("gpt-5-pro", "GPT-5 Pro")]
            {
                conn.execute(
                    "INSERT INTO model_pricing (
                        model_id, display_name, input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million
                    ) VALUES (?1, ?2, '1', '2', '0', '0')",
                    params![model_id, display_name],
                )
                .map_err(|error| error.to_string())?;
            }

            assert!(find_model_pricing(conn, "gpt-5").is_none());
            Ok(())
        })
        .expect("short base pricing should not match variants");
    }

    #[test]
    fn model_pricing_matching_preserves_max_as_part_of_canonical_model_id() {
        let db = test_db();
        insert_model_pricing(&db, "qwen3.7", "1", "2");
        insert_model_pricing(&db, "qwen3.7-max", "3", "4");

        db.with_conn(|conn| {
            let pricing = find_model_pricing(conn, "qwen3.7-max")
                .expect("canonical max model pricing should exist");
            assert_eq!(pricing.input_cost_per_million, Decimal::from(3));
            assert_eq!(pricing.output_cost_per_million, Decimal::from(4));
            Ok(())
        })
        .expect("canonical max model pricing should stay exact");
    }

    #[test]
    fn model_pricing_matching_falls_back_from_appended_max_effort() {
        let db = test_db();
        insert_model_pricing(&db, "gpt-5.6-sol", "5", "6");

        db.with_conn(|conn| {
            let pricing = find_model_pricing(conn, "gpt-5.6-sol-max")
                .expect("appended max effort should fall back to base model pricing");
            assert_eq!(pricing.input_cost_per_million, Decimal::from(5));
            assert_eq!(pricing.output_cost_per_million, Decimal::from(6));
            Ok(())
        })
        .expect("appended max effort pricing should use the base model");
    }

    #[test]
    fn data_source_breakdown_groups_proxy_and_filters_by_cli_and_time() {
        let db = test_db();
        for request_id in [
            "trace-proxy-one",
            "trace-proxy-two",
            "trace-session-one",
            "trace-session-two",
            "trace-session-three",
        ] {
            record_request_summary(
                &db,
                &ProxyGatewaySettings::default(),
                &make_detail(request_id, "provider-alpha", 200, 10, 2),
            )
            .expect("record claude summary");
        }

        let mut codex_detail = make_detail("trace-codex-one", "provider-beta", 200, 4, 1);
        codex_detail.summary.cli_key = Some(GatewayCliKey::Codex.into());
        record_request_summary(&db, &ProxyGatewaySettings::default(), &codex_detail)
            .expect("record codex summary");

        set_request_data_source(&db, "trace-proxy-one", "");
        set_request_data_source(&db, "trace-proxy-two", "   ");
        set_request_data_source(&db, "trace-session-one", "session");
        set_request_data_source(&db, "trace-session-two", "session");
        set_request_data_source(&db, "trace-session-three", "session");
        set_request_data_source(&db, "trace-codex-one", "session");

        let all_sources = data_source_breakdown(&db, DataSourceBreakdownInput::default(), true)
            .expect("all data source breakdown");
        let all_rows: Vec<_> = all_sources
            .iter()
            .map(|item| (item.data_source.as_str(), item.request_count))
            .collect();
        assert_eq!(all_rows, vec![("session", 4), ("proxy", 2)]);

        let claude_sources = data_source_breakdown(
            &db,
            DataSourceBreakdownInput {
                cli_key: Some(GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
                ..DataSourceBreakdownInput::default()
            },
            true,
        )
        .expect("claude data source breakdown");
        let claude_rows: Vec<_> = claude_sources
            .iter()
            .map(|item| (item.data_source.as_str(), item.request_count))
            .collect();
        assert_eq!(claude_rows, vec![("session", 3), ("proxy", 2)]);

        let after_known_records = data_source_breakdown(
            &db,
            DataSourceBreakdownInput {
                start_unix_secs: Some(
                    Utc.with_ymd_and_hms(2026, 5, 20, 8, 30, 1)
                        .unwrap()
                        .timestamp(),
                ),
                ..DataSourceBreakdownInput::default()
            },
            true,
        )
        .expect("future data source breakdown");
        assert!(after_known_records.is_empty());
    }

    #[test]
    fn provider_cache_hit_rate_distinguishes_zero_missing_and_full_input_usage() {
        let db = test_db();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        for (provider_id, input, creation, read, expected) in [
            ("mixed", 100, 20, 80, Some(0.4)),
            ("no-cache", 100, 0, 0, Some(0.0)),
            ("no-input", 0, 0, 0, None),
            ("all-cache", 0, 0, 100, Some(1.0)),
        ] {
            let mut detail = make_detail(provider_id, provider_id, 200, input, 10_000);
            detail.summary.cache_creation_tokens = Some(creation);
            detail.summary.cache_read_tokens = Some(read);
            record_request_summary(&db, &settings, &detail).expect("record cache usage");
            let rows =
                provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true).unwrap();
            let row = rows
                .iter()
                .find(|row| row.provider_id == provider_id)
                .unwrap();
            assert_eq!(row.cache_hit_rate, expected, "{provider_id}");
        }
    }

    #[test]
    fn provider_cache_hit_rate_weights_detail_and_rollup_tokens_and_respects_filters() {
        let db = test_db();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        insert_rollup(&db); // 40 fresh + 2 creation + 5 read, four requests on May 18.
        for (trace_id, input, read, cli_key, provider_id) in [
            (
                "cache-mixed",
                100,
                80,
                GatewayCliKey::Claude,
                "provider-alpha",
            ),
            (
                "cache-miss",
                800,
                0,
                GatewayCliKey::Claude,
                "provider-alpha",
            ),
            ("other-cli", 0, 1000, GatewayCliKey::Codex, "provider-alpha"),
            (
                "other-provider",
                0,
                1000,
                GatewayCliKey::Claude,
                "provider-beta",
            ),
        ] {
            let mut detail =
                make_detail_for_cli(cli_key, trace_id, provider_id, 200, input, 50_000);
            detail.summary.cache_read_tokens = Some(read);
            detail.summary.cache_creation_tokens =
                Some(if trace_id == "cache-mixed" { 20 } else { 0 });
            record_request_summary(&db, &settings, &detail).unwrap();
        }
        let all_rows =
            provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true).unwrap();
        let alpha = all_rows
            .iter()
            .find(|row| row.provider_id == "provider-alpha")
            .unwrap();
        assert_eq!(alpha.request_count, 6);
        assert_eq!(alpha.cache_hit_rate, Some(85.0 / 1047.0));

        let start = Utc
            .with_ymd_and_hms(2026, 5, 20, 0, 0, 0)
            .unwrap()
            .timestamp();
        let end = Utc
            .with_ymd_and_hms(2026, 5, 20, 23, 59, 59)
            .unwrap()
            .timestamp();
        let filtered = provider_stats(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .unwrap();
        let alpha = filtered
            .iter()
            .find(|row| row.provider_id == "provider-alpha")
            .unwrap();
        assert_eq!(alpha.request_count, 2);
        assert_eq!(alpha.cache_hit_rate, Some(0.08));
        let codex = provider_stats(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Codex))),
            true,
        )
        .unwrap();
        assert_eq!(codex.len(), 1);
        assert_eq!(codex[0].cache_hit_rate, Some(1.0));

        db.with_conn(|conn| rollup_and_prune(conn, 30))
            .expect("roll older details into history");
        let rolled =
            provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true).unwrap();
        let alpha = rolled
            .iter()
            .find(|row| row.provider_id == "provider-alpha")
            .unwrap();
        assert_eq!(alpha.request_count, 6);
        assert_eq!(alpha.cache_hit_rate, Some(85.0 / 1047.0));
    }

    #[test]
    fn native_usage_does_not_dilute_http_latency_before_or_after_rollup() {
        let db = test_db();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        for (id, provider_id, latency) in [
            ("http-one", "provider-alpha", 201),
            ("http-two", "provider-alpha", 400),
            ("native-one", "session", 0),
        ] {
            let mut detail = make_detail(id, provider_id, 200, 10, 20);
            detail.summary.duration_ms = latency;
            detail.summary.ended_at = Utc::now() - Duration::days(400);
            detail.summary.started_at =
                detail.summary.ended_at - Duration::milliseconds(latency as i64);
            record_request_summary(&db, &settings, &detail).unwrap();
        }
        set_request_data_source(&db, "native-one", "session");
        for archived in [false, true] {
            if archived {
                db.with_conn(|conn| rollup_and_prune(conn, 30)).unwrap();
            }
            let models = model_stats(&db, None, None, None, true).unwrap();
            assert_eq!(models.len(), 1);
            assert_eq!(models[0].request_count, 3);
            assert_eq!(models[0].avg_latency_ms, Some(301));
            let providers = provider_stats(&db, None, None, None, true).unwrap();
            assert_eq!(
                providers
                    .iter()
                    .find(|row| row.provider_id == "session")
                    .unwrap()
                    .avg_latency_ms,
                None
            );
        }
        let mut live = make_detail("http-live", "provider-alpha", 200, 10, 20);
        live.summary.ended_at = Utc::now();
        live.summary.duration_ms = 600;
        record_request_summary(&db, &settings, &live).unwrap();
        assert_eq!(
            model_stats(&db, None, None, None, true).unwrap()[0].avg_latency_ms,
            Some(400)
        );
    }

    #[test]
    fn maintenance_failure_does_not_drop_a_new_proxy_summary() {
        let db = test_db();
        let mut old_detail = make_detail("old-before-maintenance", "provider-alpha", 200, 10, 20);
        old_detail.summary.ended_at = Utc::now() - Duration::days(400);
        record_request_summary(
            &db,
            &ProxyGatewaySettings {
                log_retention_days: 0,
                ..Default::default()
            },
            &old_detail,
        )
        .unwrap();
        db.with_conn(|conn| {
            conn.execute_batch("ALTER TABLE usage_daily_rollups DROP COLUMN latency_sample_count")
                .map_err(|error| error.to_string())?;
            assert!(rollup_and_prune(conn, 30).is_err());
            Ok(())
        })
        .unwrap();
        let current_detail = make_detail(
            "current-after-maintenance-failure",
            "provider-alpha",
            200,
            30,
            40,
        );
        let result = record_request_summary(
            &db,
            &ProxyGatewaySettings {
                log_retention_days: 30,
                ..Default::default()
            },
            &current_detail,
        )
        .unwrap();
        assert!(matches!(
            result,
            RecordRequestSummaryOutcome::Written { .. }
        ));
        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true).unwrap();
        assert_eq!(logs.total, 2);
        assert!(logs.data.iter().any(
            |row| row.trace_id == "current-after-maintenance-failure" && row.total_tokens == 70
        ));
    }

    #[test]
    fn rollup_and_prune_are_atomic_when_deleting_details_fails() {
        let db = test_db();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        let mut detail = make_detail("atomic-rollup", "provider-alpha", 200, 10, 20);
        detail.summary.ended_at = Utc::now() - Duration::days(400);
        record_request_summary(&db, &settings, &detail).unwrap();
        db.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER reject_prune BEFORE DELETE ON proxy_request_logs
                BEGIN SELECT RAISE(ABORT, 'simulated prune failure'); END;",
            )
            .map_err(|error| error.to_string())?;
            assert!(rollup_and_prune(conn, 30).is_err());
            let rolled: i64 = conn
                .query_row("SELECT COUNT(*) FROM usage_daily_rollups", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rolled, 0);
            conn.execute_batch("DROP TRIGGER reject_prune")
                .map_err(|error| error.to_string())?;
            rollup_and_prune(conn, 30)
        })
        .unwrap();
        assert_eq!(
            usage_summary(&db, None, None, None, true)
                .unwrap()
                .total_requests,
            1
        );
    }

    #[test]
    fn session_usage_toggle_filters_details_and_rollups() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail("trace-proxy", "provider-alpha", 200, 10, 20),
        )
        .expect("record proxy");
        record_request_summary(
            &db,
            &ProxyGatewaySettings::default(),
            &make_detail("trace-session", "provider-alpha", 200, 30, 40),
        )
        .expect("record session");
        set_request_data_source(&db, "trace-session", "session");
        insert_rollup(&db);
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, request_count, success_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, avg_latency_ms
                ) VALUES (
                    '2026-05-18', 'claude', 'session', 'unknown',
                    7, 7, 70, 0, 0, 0, '0.000000', 0
                )",
                [],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert session rollup");

        let start = Utc
            .with_ymd_and_hms(2026, 5, 17, 0, 0, 0)
            .unwrap()
            .timestamp();
        let end = Utc
            .with_ymd_and_hms(2026, 5, 21, 23, 59, 59)
            .unwrap()
            .timestamp();

        // Default view (toggle on): proxy + session details, both rollup rows.
        let included = usage_summary(&db, Some(start), Some(end), None, true).unwrap();
        assert_eq!(included.total_requests, 2 + 4 + 7);
        let included_providers = provider_stats(&db, Some(start), Some(end), None, true).unwrap();
        assert_eq!(included_providers.len(), 2);
        let included_models = model_stats(&db, Some(start), Some(end), None, true).unwrap();
        assert!(included_models.iter().any(|row| row.model == "unknown"));
        let included_trends = usage_trends(&db, Some(start), Some(end), None, true).unwrap();
        let total: u64 = included_trends.iter().map(|row| row.request_count).sum();
        assert_eq!(total, 2 + 4 + 7);
        let included_logs =
            request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true).unwrap();
        assert_eq!(included_logs.total, 2);

        // Toggle off: only proxy details and the proxy rollup row remain.
        let excluded = usage_summary(&db, Some(start), Some(end), None, false).unwrap();
        assert_eq!(excluded.total_requests, 1 + 4);
        let excluded_providers = provider_stats(&db, Some(start), Some(end), None, false).unwrap();
        assert_eq!(excluded_providers.len(), 1);
        assert_eq!(excluded_providers[0].provider_id, "provider-alpha");
        let excluded_models = model_stats(&db, Some(start), Some(end), None, false).unwrap();
        assert!(excluded_models.iter().all(|row| row.model != "unknown"));
        let excluded_trends = usage_trends(&db, Some(start), Some(end), None, false).unwrap();
        let total: u64 = excluded_trends.iter().map(|row| row.request_count).sum();
        assert_eq!(total, 1 + 4);
        let excluded_logs =
            request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, false).unwrap();
        assert_eq!(excluded_logs.total, 1);
        assert_eq!(excluded_logs.data[0].data_source, "proxy");

        // An explicit session source filter becomes a real empty state when the
        // display toggle is off.
        let filters = GatewayRequestLogFilters {
            data_source: Some("session".into()),
            ..GatewayRequestLogFilters::default()
        };
        assert_eq!(request_logs(&db, &filters, 0, 10, false).unwrap().total, 0);
        assert_eq!(request_logs(&db, &filters, 0, 10, true).unwrap().total, 1);
    }

    #[test]
    fn rollups_are_included_in_usage_breakdowns_and_trends() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        insert_rollup(&db);

        let start = Utc
            .with_ymd_and_hms(2026, 5, 17, 0, 0, 0)
            .unwrap()
            .timestamp();
        let end = Utc
            .with_ymd_and_hms(2026, 5, 19, 23, 59, 59)
            .unwrap()
            .timestamp();

        let summary = usage_summary(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("summary");
        assert_eq!(summary.total_requests, 4);
        assert_eq!(summary.total_tokens, 59);
        assert_eq!(summary.success_rate, 75.0);

        let provider_rows = provider_stats(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("provider stats");
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(
            provider_rows[0].provider_name.as_deref(),
            Some("Alpha Provider")
        );
        assert_eq!(provider_rows[0].request_count, 4);
        assert_eq!(provider_rows[0].total_tokens, 59);
        assert_eq!(provider_rows[0].success_rate, 75.0);
        assert_eq!(provider_rows[0].avg_latency_ms, Some(300));

        let model_rows = model_stats(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("model stats");
        assert_eq!(model_rows.len(), 1);
        assert_eq!(model_rows[0].request_count, 4);
        assert_eq!(model_rows[0].total_tokens, 59);
        assert_eq!(model_rows[0].avg_latency_ms, Some(300));

        let trend_rows = usage_trends(
            &db,
            Some(start),
            Some(end),
            Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))),
            true,
        )
        .expect("trends");
        assert_eq!(trend_rows.len(), 1);
        assert_eq!(trend_rows[0].date, "2026-05-18");
        assert_eq!(trend_rows[0].request_count, 4);
        assert_eq!(trend_rows[0].total_tokens, 59);
    }

    #[test]
    fn record_request_summary_persists_stream_outcome_and_category() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        let mut detail = make_detail("trace-stream-failed", "provider-alpha", 200, 10, 20);
        detail.summary.success = false;
        detail.summary.stream_outcome = Some(GatewayStreamOutcome::Incomplete);
        detail.summary.error_category = Some("stream_incomplete".to_string());
        detail.summary.error_message = Some("stream ended without a terminal event".to_string());
        detail.summary.attempt_count = 2;
        detail.summary.total_attempt_count = 3;

        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record summary");

        let loaded = request_log_detail_from_summary(&db, "trace-stream-failed")
            .expect("load detail")
            .expect("row exists");
        let summary = loaded.summary;
        assert!(
            !summary.success,
            "a 200 with an incomplete stream is not success"
        );
        assert_eq!(
            summary.stream_outcome,
            Some(GatewayStreamOutcome::Incomplete)
        );
        assert_eq!(summary.error_category.as_deref(), Some("stream_incomplete"));
        assert_eq!(summary.attempt_count, 2);
        assert_eq!(summary.total_attempt_count, 3);
    }

    #[test]
    fn request_logs_only_failed_surfaces_mid_stream_failures_on_200() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        insert_provider(&db, "provider-alpha", "Alpha Provider");

        // Clean 200 success.
        let success = make_detail("trace-success", "provider-alpha", 200, 10, 20);
        record_request_summary(&db, &settings, &success).expect("record success");

        // 200 whose stream never delivered a terminal event (the bug class).
        let mut incomplete = make_detail("trace-incomplete", "provider-alpha", 200, 10, 20);
        incomplete.summary.stream_outcome = Some(GatewayStreamOutcome::Incomplete);
        incomplete.summary.success = false;
        record_request_summary(&db, &settings, &incomplete).expect("record incomplete");

        // A genuine 500 failure.
        let mut failed = make_detail("trace-failed", "provider-alpha", 500, 10, 20);
        failed.summary.success = false;
        record_request_summary(&db, &settings, &failed).expect("record failed");

        let logs = request_logs(
            &db,
            &GatewayRequestLogFilters {
                only_failed: Some(true),
                ..GatewayRequestLogFilters::default()
            },
            0,
            10,
            true,
        )
        .expect("request logs");

        let trace_ids: Vec<&str> = logs
            .data
            .iter()
            .map(|item| item.trace_id.as_str())
            .collect();
        assert!(trace_ids.contains(&"trace-incomplete"));
        assert!(trace_ids.contains(&"trace-failed"));
        assert!(!trace_ids.contains(&"trace-success"));
        assert_eq!(logs.total, 2);
        // The mid-stream failure must read as success=false despite status 200.
        let incomplete_item = logs
            .data
            .iter()
            .find(|item| item.trace_id == "trace-incomplete")
            .expect("incomplete row present");
        assert!(!incomplete_item.success);
        assert_eq!(incomplete_item.status_code, 200);
    }

    #[test]
    fn request_logs_only_failed_falls_back_to_status_for_legacy_rows() {
        // Rows written before the stream_outcome column (NULL) must still surface
        // in the failed filter when their HTTP status is a failure.
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        let mut legacy = make_detail("trace-legacy-429", "provider-alpha", 429, 10, 20);
        legacy.summary.success = false;
        legacy.summary.stream_outcome = None;
        record_request_summary(&db, &ProxyGatewaySettings::default(), &legacy)
            .expect("record legacy");

        let logs = request_logs(
            &db,
            &GatewayRequestLogFilters {
                only_failed: Some(true),
                ..GatewayRequestLogFilters::default()
            },
            0,
            10,
            true,
        )
        .expect("request logs");
        assert_eq!(logs.total, 1);
        assert_eq!(logs.data[0].trace_id, "trace-legacy-429");
        for legacy_outcome in ["", "not_streaming", "unknown"] {
            db.with_conn(|conn| conn.execute(
                "UPDATE proxy_request_logs SET stream_outcome = ?1 WHERE request_id = 'trace-legacy-429'",
                [legacy_outcome],
            ).map(|_| ()).map_err(|error| error.to_string())).unwrap();
            let logs = request_logs(
                &db,
                &GatewayRequestLogFilters {
                    only_failed: Some(true),
                    ..Default::default()
                },
                0,
                10,
                true,
            )
            .unwrap();
            assert_eq!(logs.total, 1);
            assert!(!logs.data[0].success);
        }
    }

    #[test]
    fn record_request_summary_marks_error_terminal_event_as_failed() {
        // A 200 stream that delivered an `error` / `response.failed` envelope
        // ends properly (terminal event delivered) but is a failure, not a
        // success — the original bug class recorded these as clean successes.
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        let mut detail = make_detail("trace-error-envelope", "provider-alpha", 200, 10, 20);
        detail.summary.stream_outcome = Some(GatewayStreamOutcome::Failed);
        detail.summary.success = false;
        detail.summary.error_category = Some("upstream_stream_error".to_string());
        detail.summary.error_message =
            Some("upstream stream delivered a non-success terminal event".to_string());
        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record error envelope");

        let loaded = request_log_detail_from_summary(&db, "trace-error-envelope")
            .expect("load detail")
            .expect("row exists");
        assert_eq!(
            loaded.summary.stream_outcome,
            Some(GatewayStreamOutcome::Failed)
        );
        assert!(!loaded.summary.success);
        assert_eq!(
            loaded.summary.error_category.as_deref(),
            Some("upstream_stream_error")
        );

        // And the only-failed filter surfaces it despite the 200 status.
        let logs = request_logs(
            &db,
            &GatewayRequestLogFilters {
                only_failed: Some(true),
                ..GatewayRequestLogFilters::default()
            },
            0,
            10,
            true,
        )
        .expect("request logs");
        assert_eq!(logs.total, 1);
        assert_eq!(logs.data[0].trace_id, "trace-error-envelope");
        assert_eq!(logs.data[0].status_code, 200);
        assert!(!logs.data[0].success);
    }

    #[test]
    fn usage_summary_success_rate_counts_stream_failures_on_200() {
        // The core bug: a 200 whose stream never delivered a terminal event
        // (Incomplete) must lower the stats-page success rate, not read as 100%.
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        insert_provider(&db, "provider-alpha", "Alpha Provider");

        // Clean 200 success.
        let ok = make_detail("trace-ok", "provider-alpha", 200, 10, 20);
        record_request_summary(&db, &settings, &ok).expect("record ok");

        // 200 + Incomplete stream: must NOT count as success in stats.
        let mut incomplete = make_detail("trace-incomplete", "provider-alpha", 200, 10, 20);
        incomplete.summary.stream_outcome = Some(GatewayStreamOutcome::Incomplete);
        incomplete.summary.success = false;
        record_request_summary(&db, &settings, &incomplete).expect("record incomplete");

        let summary = usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("summary");
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.success_rate, 50.0);

        // Provider stats must agree.
        let provider_rows =
            provider_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
                .expect("provider stats");
        assert_eq!(provider_rows[0].request_count, 2);
        assert_eq!(provider_rows[0].success_rate, 50.0);
    }

    #[test]
    fn usage_summary_success_rate_counts_failed_terminal_on_200() {
        // A 200 that delivered an `error`/`response.failed` envelope (Failed)
        // must also lower the success rate.
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        insert_provider(&db, "provider-alpha", "Alpha Provider");

        let ok = make_detail("trace-ok", "provider-alpha", 200, 10, 20);
        record_request_summary(&db, &settings, &ok).expect("record ok");

        let mut failed = make_detail("trace-failed", "provider-alpha", 200, 10, 20);
        failed.summary.stream_outcome = Some(GatewayStreamOutcome::Failed);
        failed.summary.success = false;
        record_request_summary(&db, &settings, &failed).expect("record failed");

        let summary = usage_summary(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("summary");
        assert_eq!(summary.success_rate, 50.0);
    }

    #[test]
    fn usage_semantic_distinguishes_completed_from_failed_on_same_envelope() {
        // Same envelope id + tokens + 200, but one Completed and one Failed:
        // the second must NOT be deduplicated as a same-semantic replay.
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        insert_provider(&db, "provider-alpha", "Alpha Provider");

        let mut completed = make_detail("trace-shared", "provider-alpha", 200, 10, 20);
        completed.summary.stream_outcome = Some(GatewayStreamOutcome::Completed);
        completed.summary.success = true;
        record_request_summary(&db, &settings, &completed).expect("record completed");

        let mut failed = make_detail("trace-shared", "provider-alpha", 200, 10, 20);
        failed.summary.stream_outcome = Some(GatewayStreamOutcome::Failed);
        failed.summary.success = false;
        failed.summary.error_category = Some("upstream_stream_error".to_string());
        // Different trace_id so the collision-fallback path is exercised by
        // the stream_outcome difference, not the trace id.
        let _ = failed;
        record_request_summary(&db, &settings, &failed).expect("record failed");

        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("request logs");
        // Both rows survive (the replay idempotency did not swallow the failed one).
        assert_eq!(logs.total, 2);
    }

    #[test]
    fn model_stats_reports_which_models_have_no_pricing() {
        let db = test_db();
        insert_provider(&db, "provider-alpha", "Alpha Provider");
        let settings = ProxyGatewaySettings::default();

        // Priced through the normalizing matcher: the bundled table has
        // `claude-sonnet-4-5-20250929`, so `anthropic/claude-sonnet-4-5`
        // (the default `make_detail` upstream model) resolves by prefix.
        let priced = make_detail("trace-priced", "provider-alpha", 200, 10, 20);
        record_request_summary(&db, &settings, &priced).expect("record priced");

        // A model id nobody prices yet: zero cost is allowed for it, but the
        // stats row must say why. The requested model is unpriced too so the
        // stored pricing snapshot stays empty and no fallback price applies.
        let mut unpriced = make_detail("trace-unpriced", "provider-alpha", 200, 10, 20);
        unpriced.summary.upstream_model_id = Some("unpriced-test-model-9".to_string());
        unpriced.summary.requested_model = Some("unpriced-requested-model-9".to_string());
        record_request_summary(&db, &settings, &unpriced).expect("record unpriced");

        // Rollup-only usage must be covered too: the merged path rebuilds the
        // row from `usage_daily_rollups`, which carries no detail row.
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, request_count, success_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, avg_latency_ms
                ) VALUES (
                    '2026-05-18', 'claude', 'provider-alpha', 'rollup-only-unpriced-model',
                    1, 1, 10, 5, 0, 0, '0.000000', 100
                )",
                [],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert rollup");

        let model_rows = model_stats(&db, None, None, Some(&GatewayUsageToolFilter::from(GatewayUsageTool::from(GatewayCliKey::Claude))), true)
            .expect("model stats");
        let by_model = model_rows
            .iter()
            .map(|item| (item.model.as_str(), item))
            .collect::<BTreeMap<_, _>>();
        let priced_row = by_model
            .get("anthropic/claude-sonnet-4-5")
            .unwrap_or_else(|| panic!("priced row missing; got {:?}", by_model.keys()));
        let unpriced_row = by_model
            .get("unpriced-test-model-9")
            .unwrap_or_else(|| panic!("unpriced row missing; got {:?}", by_model.keys()));
        let rollup_row = by_model
            .get("rollup-only-unpriced-model")
            .unwrap_or_else(|| panic!("rollup row missing; got {:?}", by_model.keys()));

        assert!(
            priced_row.has_pricing,
            "a model the pricing matcher resolves must report pricing"
        );
        assert!(!unpriced_row.has_pricing);
        assert!(!rollup_row.has_pricing);
    }

    /// Published presets that must stay unpriced on purpose.
    ///
    /// Image-generation models have no per-token price and the pricing table has
    /// never carried one; anything else published must be priceable, otherwise
    /// native session rows for it silently cost `0` with
    /// `cost_source = "unavailable"` (issue #390).
    const UNPRICED_PRESET_MODEL_IDS: &[&str] = &["gemini-2.5-flash-image"];

    #[test]
    fn every_published_preset_model_resolves_to_model_pricing() {
        let db = test_db();
        let preset_ids = crate::coding::preset_models::bundled_preset_model_ids();
        assert!(
            !preset_ids.is_empty(),
            "bundled preset ids must parse from resources/preset_models.json"
        );

        db.with_conn(|conn| {
            for model_id in &preset_ids {
                if UNPRICED_PRESET_MODEL_IDS.contains(&model_id.as_str()) {
                    continue;
                }
                assert!(
                    session_model_has_pricing(conn, model_id),
                    "published preset {model_id} has no model_pricing row; add it to \
                     tauri/resources/model_pricing_v2.json or, if it can never be priced, \
                     declare it in UNPRICED_PRESET_MODEL_IDS"
                );
            }
            Ok(())
        })
        .expect("preset pricing coverage assertions");
    }

    #[test]
    fn unpriced_preset_exclusions_stay_image_only_and_still_unpriced() {
        // The exemption list is a deliberate, reviewable decision: keep it to
        // image-generation presets so a real model can never be laundered into it.
        assert_eq!(UNPRICED_PRESET_MODEL_IDS.len(), 1);
        assert_eq!(UNPRICED_PRESET_MODEL_IDS[0], "gemini-2.5-flash-image");

        let db = test_db();
        let preset_ids = crate::coding::preset_models::bundled_preset_model_ids();
        db.with_conn(|conn| {
            for model_id in UNPRICED_PRESET_MODEL_IDS {
                assert!(
                    preset_ids.iter().any(|id| id == model_id),
                    "{model_id} is exempt but is no longer a published preset; drop the exemption"
                );
                assert!(
                    model_id.contains("-image"),
                    "{model_id}: only image-generation presets may be exempt"
                );
                assert!(
                    !session_model_has_pricing(conn, model_id),
                    "{model_id} is priced now; drop the exemption"
                );
            }
            // `codex-auto-review` is a Codex catalog placeholder: the gateway
            // rewrites auto-review requests to the channel's own review/default
            // model, so a price row for it would fabricate a bill. It is not a
            // preset, so the coverage test above cannot see it.
            assert!(
                !session_model_has_pricing(conn, "codex-auto-review"),
                "codex-auto-review is a rewritten placeholder id and must stay unpriced"
            );
            Ok(())
        })
        .expect("unpriced exclusion assertions");
    }

    #[test]
    fn claude_1h_cache_writes_are_billed_at_1_6x_five_minute_rate() {
        // 5m cache write = $6.25/M (1.25x of $5/M input); 1h cache write = $10/M (2x input = 1.6x of 5m)
        let pricing = ModelPricing {
            input_cost_per_million: Decimal::from_str("5").unwrap(),
            output_cost_per_million: Decimal::from_str("25").unwrap(),
            cache_read_cost_per_million: Decimal::from_str("0.50").unwrap(),
            cache_creation_cost_per_million: Decimal::from_str("6.25").unwrap(),
            context_tiers: Vec::new(),
        };
        let costs = calculate_cost_with_1h(2, 1, 0, 1000, 600, &pricing.base_pricing_rates());
        // 400 * 6.25 / 1M + 600 * 10 / 1M = 0.0025 + 0.006 = 0.0085
        assert_eq!(
            costs.cache_creation_cost_usd,
            Decimal::from_str("0.0085").unwrap()
        );
    }

    fn upsert_tiered_pricing(
        db: &SqliteDbState,
        model_id: &str,
        context_tiers: Vec<ModelPricingContextTier>,
    ) {
        crate::coding::proxy_gateway::pricing::upsert_model_pricing(
            db,
            crate::coding::proxy_gateway::types::ModelPricing {
                model_id: model_id.to_string(),
                display_name: model_id.to_string(),
                input_cost_per_million: "10".to_string(),
                output_cost_per_million: "20".to_string(),
                cache_read_cost_per_million: "2".to_string(),
                cache_creation_cost_per_million: "5".to_string(),
                context_tiers,
            },
        )
        .expect("upsert tiered pricing");
    }

    fn tiered_model() -> Vec<ModelPricingContextTier> {
        vec![ModelPricingContextTier {
            over_tokens: 1000,
            input_cost_per_million: Some("30".to_string()),
            output_cost_per_million: Some("40".to_string()),
            cache_read_cost_per_million: Some("6".to_string()),
            cache_creation_cost_per_million: Some("15".to_string()),
        }]
    }

    fn record_tiered_request(
        db: &SqliteDbState,
        trace_id: &str,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_creation_tokens: u64,
    ) {
        let mut detail = make_detail(trace_id, "provider-alpha", 200, input_tokens, output_tokens);
        detail.summary.requested_model = Some("tier-priced-model".to_string());
        detail.summary.upstream_model_id = Some("tier-priced-model".to_string());
        detail.summary.cache_read_tokens = Some(cache_read_tokens);
        detail.summary.cache_creation_tokens = Some(cache_creation_tokens);
        record_request_summary(db, &ProxyGatewaySettings::default(), &detail)
            .expect("record tiered request");
    }

    #[test]
    fn record_request_summary_switches_price_by_prompt_context_tier() {
        let db = test_db();
        upsert_tiered_pricing(&db, "tier-priced-model", tiered_model());

        // prompt = 1000 (strictly greater than is required): base tier.
        record_tiered_request(&db, "trace-tier-base", 1000, 100, 0, 0);
        // prompt = 1 + 500 + 500 = 1001, output excluded from threshold: tier hit.
        record_tiered_request(&db, "trace-tier-hit", 1, 100, 500, 500);
        // Large output alone must not trigger the tier.
        record_tiered_request(&db, "trace-tier-large-output", 500, 100_000, 0, 0);

        let rows = db
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT request_id, total_cost_usd, pricing_model, pricing_tier
                         FROM proxy_request_logs ORDER BY request_id",
                    )
                    .map_err(|error| error.to_string())?;
                let mapped = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    })
                    .map_err(|error| error.to_string())?;
                mapped.collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())
            })
            .expect("query request rows");
        let by_id = rows
            .iter()
            .map(|row| (row.0.as_str(), row))
            .collect::<BTreeMap<_, _>>();

        let base = by_id["trace-tier-base"];
        assert_eq!(base.1, "0.012000");
        assert_eq!(base.2.as_deref(), Some("tier-priced-model"));
        assert_eq!(base.3, None);

        let hit = by_id["trace-tier-hit"];
        assert_eq!(hit.1, "0.014530");
        assert_eq!(hit.2.as_deref(), Some("tier-priced-model"));
        assert_eq!(hit.3.as_deref(), Some("1000"));

        let large_output = by_id["trace-tier-large-output"];
        assert_eq!(large_output.1, "2.005000");
        assert_eq!(large_output.3, None);

        // Request list exposes pricing_tier; the summary fallback detail also
        // restores pricing_model and pricing_tier.
        let logs =
            request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true).expect("logs");
        let list_by_id = logs
            .data
            .iter()
            .map(|item| (item.trace_id.as_str(), item))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(list_by_id["trace-tier-hit"].pricing_tier.as_deref(), Some("1000"));
        assert_eq!(list_by_id["trace-tier-base"].pricing_tier, None);

        let detail = request_log_detail_from_summary(&db, "trace-tier-hit")
            .expect("detail lookup")
            .expect("detail exists");
        assert_eq!(detail.summary.pricing_model.as_deref(), Some("tier-priced-model"));
        assert_eq!(detail.summary.pricing_tier.as_deref(), Some("1000"));
    }

    #[test]
    fn context_tier_inherits_base_prices_and_stacks_multipliers() {
        let db = test_db();
        upsert_tiered_pricing(
            &db,
            "tier-priced-model",
            vec![ModelPricingContextTier {
                over_tokens: 1000,
                input_cost_per_million: Some("30".to_string()),
                output_cost_per_million: None,
                cache_read_cost_per_million: None,
                cache_creation_cost_per_million: None,
            }],
        );

        // 1h cache write uses the inherited base 5m rate × 1.6:
        // input 1001×30 + output 10×20 + cache creation (800×5 + 200×8)/1e6
        let mut detail = make_detail("trace-tier-inherit", "provider-alpha", 200, 1001, 10);
        detail.summary.requested_model = Some("tier-priced-model".to_string());
        detail.summary.upstream_model_id = Some("tier-priced-model".to_string());
        detail.summary.cache_creation_tokens = Some(1000);
        detail.summary.cache_creation_1h_tokens = Some(200);
        detail.summary.cost_multiplier = Some("2".to_string());
        detail.summary.service_tier_multiplier = Some("1.5".to_string());
        record_request_summary(&db, &ProxyGatewaySettings::default(), &detail)
            .expect("record inherited tier");

        let (cost, tier): (String, Option<String>) = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT total_cost_usd, pricing_tier FROM proxy_request_logs WHERE request_id = ?1",
                    ["trace-tier-inherit"],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|error| error.to_string())
            })
            .expect("read row");
        // base cost = (1001*30 + 10*20 + (800*5 + 200*8)) / 1e6 = 0.035830
        // × 2 × 1.5 = 0.107490
        assert_eq!(cost, "0.107490");
        assert_eq!(tier.as_deref(), Some("1000"));
    }

    #[test]
    fn rollup_and_prune_preserves_pricing_model_and_tier_dimensions() {
        let db = test_db();
        upsert_tiered_pricing(&db, "tier-priced-model", tiered_model());
        let settings = ProxyGatewaySettings::default();
        let old_time = Utc::now() - Duration::days(400);
        let record = |trace_id: &str, input_tokens: u64| {
            let mut detail = make_detail(trace_id, "provider-alpha", 200, input_tokens, 100);
            detail.summary.requested_model = Some("tier-priced-model".to_string());
            detail.summary.upstream_model_id = Some("tier-priced-model".to_string());
            detail.summary.ended_at = old_time;
            detail.summary.started_at = old_time - Duration::milliseconds(1200);
            record_request_summary(&db, &settings, &detail).expect("record old request");
        };
        record("trace-rollup-base", 1000);
        record("trace-rollup-tier", 1001);
        let before = usage_summary(&db, None, None, None, true).expect("summary before rollup");

        db.with_conn(|conn| rollup_and_prune(conn, 30)).expect("rollup");

        let rollup_rows = db
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT pricing_model, pricing_tier, request_count, total_cost_usd
                         FROM usage_daily_rollups
                         WHERE model = 'tier-priced-model'
                         ORDER BY pricing_tier",
                    )
                    .map_err(|error| error.to_string())?;
                let mapped = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    })
                    .map_err(|error| error.to_string())?;
                mapped.collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())
            })
            .expect("query rollups");
        assert_eq!(rollup_rows.len(), 2);
        assert_eq!(rollup_rows[0].0, "tier-priced-model");
        assert_eq!(rollup_rows[0].1, "");
        assert_eq!(rollup_rows[0].2, 1);
        assert_eq!(rollup_rows[1].0, "tier-priced-model");
        assert_eq!(rollup_rows[1].1, "1000");
        assert_eq!(rollup_rows[1].2, 1);

        let after = usage_summary(&db, None, None, None, true).expect("summary after rollup");
        assert_eq!(after.total_requests, before.total_requests);
        assert_eq!(after.total_cost_usd, before.total_cost_usd);
    }

    #[test]
    fn model_stats_pricing_includes_context_tiers() {
        let db = test_db();
        upsert_tiered_pricing(&db, "tier-priced-model", tiered_model());
        record_tiered_request(&db, "trace-tier-stats", 1001, 100, 0, 0);

        let stats = model_stats(&db, None, None, None, true).expect("model stats");
        let row = stats
            .iter()
            .find(|item| item.model == "tier-priced-model")
            .expect("tier model stats");
        let pricing = row.pricing.as_ref().expect("pricing dto");
        assert_eq!(pricing.context_tiers.len(), 1);
        assert_eq!(pricing.context_tiers[0].over_tokens, 1000);
        assert_eq!(
            pricing.context_tiers[0].input_cost_per_million.as_deref(),
            Some("30")
        );
    }

    #[test]
    fn truncate_error_message_for_db_caps_multibyte_text_at_4096_chars() {
        let short = "短错误信息";
        assert_eq!(truncate_error_message_for_db(short), short);

        let long = "错".repeat(5000);
        let truncated = truncate_error_message_for_db(&long);
        assert_eq!(truncated.chars().count(), MAX_DB_ERROR_MESSAGE_CHARS + 3);
        assert!(truncated.ends_with("..."));
    }

    fn insert_usage_rollup(
        db: &SqliteDbState,
        date: &str,
        app_type: &str,
        provider_id: &str,
        model: &str,
        project_path: &str,
        request_count: u64,
        input_tokens: u64,
        output_tokens: u64,
        cost: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, project_path,
                    request_count, success_count, input_tokens, output_tokens,
                    cache_read_tokens, cache_creation_tokens, total_cost_usd,
                    avg_latency_ms, latency_sample_count
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, 0, 0, ?9, 0, ?6)",
                params![
                    date,
                    app_type,
                    provider_id,
                    model,
                    project_path,
                    request_count as i64,
                    input_tokens as i64,
                    output_tokens as i64,
                    cost,
                ],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert usage rollup");
    }

    /// The usage filter accepts a built-in spelling and one exact agent key, and
    /// rejects anything that could not be an `app_type`.
    #[test]
    fn usage_tool_filter_serializes_built_in_and_agent_keys() {
        let built_in: GatewayUsageToolFilter = serde_json::from_value(json!("claude")).unwrap();
        assert_eq!(
            built_in,
            GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Claude)
        );
        assert_eq!(serde_json::to_value(&built_in).unwrap(), json!("claude"));

        let agent: GatewayUsageToolFilter = serde_json::from_value(json!("agent:aider")).unwrap();
        assert_eq!(agent, GatewayUsageToolFilter::Agent("aider".to_string()));
        assert_eq!(agent.as_app_type(), "agent:aider");
        assert_eq!(agent.agent_id(), Some("aider"));
        assert_eq!(serde_json::to_value(&agent).unwrap(), json!("agent:aider"));

        let plugin: GatewayUsageToolFilter = serde_json::from_value(json!("plugin")).unwrap();
        assert_eq!(plugin, GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Plugin));
        assert_eq!(plugin.as_app_type(), "plugin");
        assert_eq!(serde_json::to_value(&plugin).unwrap(), json!("plugin"));
        assert_eq!(
            cli_key_from_app_type("plugin"),
            Some(GatewayUsageTool::Plugin)
        );
        assert_eq!(app_type_filter_values(GatewayUsageTool::Plugin), vec!["plugin"]);
        assert_eq!(
            normalized_usage_app_type("plugin").as_deref(),
            Some("plugin")
        );

        assert!(serde_json::from_value::<GatewayUsageToolFilter>(json!("agent:../bad")).is_err());
        assert!(serde_json::from_value::<GatewayUsageToolFilter>(json!("agent:")).is_err());
        assert!(serde_json::from_value::<GatewayUsageToolFilter>(json!("not-a-tool")).is_err());
    }

    /// Two plugin agents must never be folded together: each filter selects only
    /// its own detail and rollup rows, and the DTOs keep the exact `app_type`.
    #[test]
    fn plugin_agent_usage_stays_separate_in_summaries_and_filters() {
        let db = test_db();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        let alpha_filter = GatewayUsageToolFilter::Agent("alpha".to_string());
        let beta_filter = GatewayUsageToolFilter::Agent("beta".to_string());

        let mut alpha = make_detail("trace-alpha", "provider-alpha", 200, 10, 5);
        alpha.summary.app_type_override = Some("agent:alpha".to_string());
        record_request_summary(&db, &settings, &alpha).expect("record alpha");
        let mut beta = make_detail("trace-beta", "provider-beta", 200, 4, 2);
        beta.summary.app_type_override = Some("agent:beta".to_string());
        record_request_summary(&db, &settings, &beta).expect("record beta");

        insert_usage_rollup(
            &db,
            "2026-05-18",
            "agent:alpha",
            "provider-alpha",
            "alpha-rollup-model",
            "",
            2,
            20,
            10,
            "0.100000",
        );
        insert_usage_rollup(
            &db,
            "2026-05-18",
            "agent:beta",
            "provider-beta",
            "beta-rollup-model",
            "",
            1,
            6,
            3,
            "0.050000",
        );

        let by_cli = usage_summary_by_cli(&db, None, None, true).expect("summary by cli");
        let agent_rows = by_cli
            .iter()
            .filter(|row| row.cli_key == GatewayUsageTool::Agent)
            .collect::<Vec<_>>();
        assert_eq!(agent_rows.len(), 2, "each plugin gets its own row");
        let alpha_row = agent_rows
            .iter()
            .find(|row| row.app_type.as_deref() == Some("agent:alpha"))
            .expect("alpha summary row");
        assert_eq!(alpha_row.summary.total_requests, 3);
        assert_eq!(alpha_row.summary.total_tokens, 45);
        let beta_row = agent_rows
            .iter()
            .find(|row| row.app_type.as_deref() == Some("agent:beta"))
            .expect("beta summary row");
        assert_eq!(beta_row.summary.total_requests, 2);
        assert_eq!(beta_row.summary.total_tokens, 15);

        let alpha_summary = usage_summary(&db, None, None, Some(&alpha_filter), true)
            .expect("alpha usage summary");
        assert_eq!(alpha_summary.total_requests, 3);
        assert_eq!(alpha_summary.total_tokens, 45);

        let alpha_providers = provider_stats(&db, None, None, Some(&alpha_filter), true)
            .expect("alpha provider stats");
        assert_eq!(alpha_providers.len(), 1);
        assert_eq!(alpha_providers[0].provider_id, "provider-alpha");
        assert_eq!(alpha_providers[0].app_type.as_deref(), Some("agent:alpha"));
        assert_eq!(alpha_providers[0].request_count, 3);

        let beta_providers = provider_stats(&db, None, None, Some(&beta_filter), true)
            .expect("beta provider stats");
        assert_eq!(beta_providers.len(), 1);
        assert_eq!(beta_providers[0].provider_id, "provider-beta");
        assert_eq!(beta_providers[0].app_type.as_deref(), Some("agent:beta"));
        assert_eq!(beta_providers[0].request_count, 2);

        let alpha_models =
            model_stats(&db, None, None, Some(&alpha_filter), true).expect("alpha model stats");
        assert!(!alpha_models.is_empty());
        assert!(alpha_models
            .iter()
            .all(|row| row.app_type.as_deref() == Some("agent:alpha")));
        assert!(alpha_models
            .iter()
            .any(|row| row.model == "alpha-rollup-model"));
        assert!(alpha_models
            .iter()
            .all(|row| row.model != "beta-rollup-model"));

        let filters = GatewayRequestLogFilters {
            cli_key: Some(alpha_filter.clone()),
            ..Default::default()
        };
        let logs = request_logs(&db, &filters, 0, 100, true).expect("alpha request logs");
        assert_eq!(logs.total, 1);
        assert_eq!(logs.data[0].trace_id, "trace-alpha");
        assert_eq!(logs.data[0].app_type.as_deref(), Some("agent:alpha"));

        let all_logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 100, true)
            .expect("unfiltered request logs");
        assert!(all_logs
            .data
            .iter()
            .any(|row| row.app_type.as_deref() == Some("agent:beta")));
    }

    /// Project stats normalize the exact tool key and honor the agent filter in
    /// both the live rows and the archived rollups.
    #[test]
    fn project_stats_keeps_exact_agent_keys_and_filters_one_plugin() {
        let db = test_db();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        for (trace_id, app_type, project) in [
            ("trace-alpha-project", "agent:alpha", "/work/alpha"),
            ("trace-beta-project", "agent:beta", "/work/beta"),
            ("trace-claude-project", "claude", "/work/alpha"),
        ] {
            let mut detail = make_detail(trace_id, "provider-alpha", 200, 10, 5);
            if app_type != "claude" {
                detail.summary.app_type_override = Some(app_type.to_string());
            }
            record_request_summary(&db, &settings, &detail).expect("record project row");
            set_request_data_source(&db, trace_id, "session");
            db.with_conn(|conn| {
                conn.execute(
                    "UPDATE proxy_request_logs SET project_path = ?1 WHERE request_id = ?2",
                    params![project, trace_id],
                )
                .map(|_| ())
                .map_err(|error| error.to_string())
            })
            .expect("attach project path");
        }
        insert_usage_rollup(
            &db,
            "2026-05-18",
            "agent:alpha",
            "session",
            "alpha-model",
            "/work/alpha",
            2,
            20,
            10,
            "0.100000",
        );

        let all = project_stats(&db, None, None, None, true).expect("project stats");
        let alpha_project = all
            .iter()
            .find(|row| row.project_path == "/work/alpha")
            .expect("alpha project");
        assert_eq!(
            alpha_project.app_types,
            vec!["agent:alpha".to_string(), "claude".to_string()]
        );
        let beta_project = all
            .iter()
            .find(|row| row.project_path == "/work/beta")
            .expect("beta project");
        assert_eq!(beta_project.app_types, vec!["agent:beta".to_string()]);

        let alpha_filter = GatewayUsageToolFilter::Agent("alpha".to_string());
        let filtered = project_stats(&db, None, None, Some(&alpha_filter), true)
            .expect("filtered project stats");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].project_path, "/work/alpha");
        assert_eq!(filtered[0].app_types, vec!["agent:alpha".to_string()]);
        assert_eq!(filtered[0].request_count, 3);
    }

    fn test_agent_manifest(
        home: &std::path::Path,
        id: &str,
        name: serde_json::Value,
        usage_group: Option<&str>,
    ) -> crate::plugins::agent_rt::AgentManifest {
        let root = home.join(format!("package-{id}"));
        std::fs::create_dir_all(&root).unwrap();
        let entry = root.join("agent.js");
        std::fs::write(&entry, "export const agent = {}").unwrap();
        let mut value = json!({
            "id": id,
            "name": name,
            "config": "~/.demo/config.json",
        });
        if let Some(group) = usage_group {
            value["gateway"] = json!({ "usageGroup": group });
        }
        crate::plugins::agent_rt::manifest_from_agent_value(
            &root,
            &entry,
            &value,
            home,
            crate::plugins::agent_rt::AgentSource::Plugin("test-package".to_string()),
            "1.0.0".to_string(),
        )
        .expect("agent manifest")
    }

    /// Installed agents come first with manifest names; ids that only remain in
    /// history follow with their raw id. `usageGroup`-only agents are skipped and
    /// session-only history is hidden when the session toggle is off.
    #[test]
    fn dynamic_usage_tools_list_installed_and_historical_agents() {
        let db = test_db();
        let settings = ProxyGatewaySettings {
            log_retention_days: 0,
            ..Default::default()
        };
        let home = tempfile::tempdir().expect("temp home");

        let alpha_manifest = test_agent_manifest(
            home.path(),
            "alpha",
            json!({ "zh": "阿尔法", "en": "Alpha Tool" }),
            None,
        );
        let antigravity_manifest = test_agent_manifest(
            home.path(),
            "antigravity_app",
            json!("Antigravity App"),
            Some("antigravity"),
        );
        let gamma_manifest = test_agent_manifest(
            home.path(),
            "gamma",
            json!("Gamma Tool"),
            None,
        );

        let mut alpha_usage = make_detail("trace-installed-alpha", "provider-alpha", 200, 10, 5);
        alpha_usage.summary.app_type_override = Some("agent:alpha".to_string());
        record_request_summary(&db, &settings, &alpha_usage).expect("record alpha usage");

        let mut historical = make_detail("trace-legacy-cli", "provider-legacy", 200, 3, 2);
        historical.summary.app_type_override = Some("agent:legacy-cli".to_string());
        record_request_summary(&db, &settings, &historical).expect("record legacy usage");

        let mut session_only = make_detail("trace-session-only", "provider-session", 200, 1, 1);
        session_only.summary.app_type_override = Some("agent:session-only".to_string());
        record_request_summary(&db, &settings, &session_only).expect("record session usage");
        set_request_data_source(&db, "trace-session-only", "session");

        insert_usage_rollup(
            &db,
            "2026-05-18",
            "agent:rollup-only",
            "provider-rollup",
            "rollup-model",
            "",
            1,
            8,
            4,
            "0.010000",
        );
        insert_usage_rollup(
            &db,
            "2026-05-18",
            "agent:rollup-session",
            "session",
            "rollup-session-model",
            "",
            1,
            2,
            1,
            "0.001000",
        );

        let agents = vec![
            alpha_manifest,
            antigravity_manifest,
            gamma_manifest,
        ];
        let tools = list_dynamic_usage_tools(&db, &agents, false).expect("dynamic usage tools");
        let keys = tools.iter().map(|tool| tool.key.as_str()).collect::<Vec<_>>();
        assert_eq!(
            keys,
            vec![
                "agent:alpha",
                "agent:gamma",
                "agent:legacy-cli",
                "agent:rollup-only",
            ],
            "installed agents first, then history-only ids in sorted order"
        );

        let alpha = &tools[0];
        assert!(alpha.installed);
        assert!(alpha.has_usage);
        assert_eq!(alpha.name, "Alpha Tool");
        assert_eq!(alpha.zh_name.as_deref(), Some("阿尔法"));
        assert_eq!(alpha.en_name.as_deref(), Some("Alpha Tool"));

        let gamma = &tools[1];
        assert!(gamma.installed);
        assert!(!gamma.has_usage);
        assert_eq!(gamma.name, "Gamma Tool");

        let legacy = &tools[2];
        assert!(!legacy.installed);
        assert!(legacy.has_usage);
        assert_eq!(legacy.name, "legacy-cli");
        assert_eq!(legacy.zh_name, None);
        assert_eq!(legacy.en_name, None);

        let with_sessions =
            list_dynamic_usage_tools(&db, &agents, true).expect("dynamic usage tools with sessions");
        let with_session_keys = with_sessions
            .iter()
            .map(|tool| tool.key.as_str())
            .collect::<Vec<_>>();
        assert!(with_session_keys.contains(&"agent:session-only"));
        assert!(with_session_keys.contains(&"agent:rollup-session"));
        assert!(
            !keys.contains(&"agent:session-only"),
            "session-only history must stay hidden when sessions are disabled"
        );
        assert!(
            !keys.contains(&"agent:rollup-session"),
            "session-only rollups must stay hidden when sessions are disabled"
        );
    }

    fn plugin_provider_row_with_models(
        id: &str,
        name: &str,
        models: &[(&str, &str, &str)],
    ) -> PluginProviderRow {
        PluginProviderRow {
            id: id.to_string(),
            name: name.to_string(),
            models: models
                .iter()
                .map(|(model_id, api_id, model_name)| {
                    crate::plugins::gateway_bridge::PluginModelInfo {
                        id: (*model_id).to_string(),
                        api_id: (*api_id).to_string(),
                        name: (*model_name).to_string(),
                        ..Default::default()
                    }
                })
                .collect(),
            ..Default::default()
        }
    }

    fn put_custom_channel_with_models(
        db: &SqliteDbState,
        channel_id: &str,
        name: &str,
        models: &[(&str, &str, &str)],
    ) {
        let now = Utc::now().to_rfc3339();
        let models = models
            .iter()
            .map(|(id, api_id, model_name)| {
                json!({
                    "id": id,
                    "apiId": api_id,
                    "name": model_name,
                })
            })
            .collect::<Vec<_>>();
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::PluginEntity(crate::db::schema::PluginEntityKind::CustomChannel),
                channel_id,
                &json!({
                    "id": channel_id,
                    "name": name,
                    "protocol": "openai-chat",
                    "baseUrl": "https://relay.example.test/v1",
                    "apiKey": "sk-test-placeholder",
                    "enabled": true,
                    "models": models,
                    "createdAt": now,
                    "updatedAt": now,
                }),
            )
            .map(|_| ())
        })
        .expect("insert custom channel");
    }

    fn delete_plugin_entity(
        db: &SqliteDbState,
        kind: crate::db::schema::PluginEntityKind,
        id: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "DELETE FROM plugin_entity WHERE kind = ?1 AND id = ?2",
                params![kind.as_str(), id],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("delete plugin entity");
    }

    fn put_model_route(db: &SqliteDbState, id: &str, model_id: &str, display_name: &str) {
        let now = Utc::now().to_rfc3339();
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::PluginEntity(crate::db::schema::PluginEntityKind::ModelRoute),
                id,
                &json!({
                    "id": id,
                    "modelId": model_id,
                    "displayName": display_name,
                    "enabled": true,
                    "createdAt": now,
                    "updatedAt": now,
                }),
            )
            .map(|_| ())
        })
        .expect("insert model route");
    }

    #[test]
    fn display_names_resolve_live_catalog_then_snapshot_then_none() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        put_custom_channel_with_models(
            &db,
            "channel-live",
            "Live Channel",
            &[("public-model", "vendor-model", "Live Model Alias")],
        );

        let mut detail = make_detail("trace-live", "channel-live", 200, 10, 20);
        detail.summary.provider_name = Some("Snapshot Provider Name".to_string());
        detail.summary.requested_model = Some("public-model".to_string());
        detail.summary.upstream_model_id = Some("vendor-model".to_string());
        detail.summary.upstream_model_name = Some("Snapshot Model Alias".to_string());
        record_request_summary(&db, &settings, &detail).expect("record live alias row");

        let stored = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT upstream_model_name, provider_name
                     FROM proxy_request_logs
                     WHERE request_id = 'trace-live'",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                        ))
                    },
                )
                .map_err(|error| error.to_string())
            })
            .expect("stored display columns");
        assert_eq!(stored.0.as_deref(), Some("Snapshot Model Alias"));
        assert_eq!(stored.1.as_deref(), Some("Snapshot Provider Name"));

        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("live catalog wins over snapshot");
        let item = logs
            .data
            .iter()
            .find(|item| item.trace_id == "trace-live")
            .expect("live row");
        assert_eq!(item.provider_name.as_deref(), Some("Live Channel"));
        assert_eq!(item.upstream_model_name.as_deref(), Some("Live Model Alias"));
        assert_eq!(item.upstream_model_id, "vendor-model");

        // Directory drops the model: the stored upstream alias is the fallback.
        put_custom_channel_with_models(&db, "channel-live", "Live Channel", &[]);
        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("snapshot fallback without model alias");
        let item = logs
            .data
            .iter()
            .find(|item| item.trace_id == "trace-live")
            .expect("live row");
        assert_eq!(item.provider_name.as_deref(), Some("Live Channel"));
        assert_eq!(
            item.upstream_model_name.as_deref(),
            Some("Snapshot Model Alias")
        );

        // Directory drops the channel: both names fall back to the snapshot.
        delete_plugin_entity(
            &db,
            crate::db::schema::PluginEntityKind::CustomChannel,
            "channel-live",
        );
        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("snapshot fallback without channel");
        let item = logs
            .data
            .iter()
            .find(|item| item.trace_id == "trace-live")
            .expect("live row");
        assert_eq!(item.provider_name.as_deref(), Some("Snapshot Provider Name"));
        assert_eq!(
            item.upstream_model_name.as_deref(),
            Some("Snapshot Model Alias")
        );

        // Legacy rows without a snapshot still recover names from the directory.
        let mut legacy = make_detail("trace-legacy", "channel-live", 200, 10, 20);
        legacy.summary.provider_name = None;
        legacy.summary.requested_model = Some("public-model".to_string());
        legacy.summary.upstream_model_id = Some("vendor-model".to_string());
        legacy.summary.upstream_model_name = None;
        record_request_summary(&db, &settings, &legacy).expect("record legacy row");
        put_custom_channel_with_models(
            &db,
            "channel-live",
            "Live Channel",
            &[("public-model", "vendor-model", "Live Model Alias")],
        );
        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("legacy row resolves from directory");
        let item = logs
            .data
            .iter()
            .find(|item| item.trace_id == "trace-legacy")
            .expect("legacy row");
        assert_eq!(item.provider_name.as_deref(), Some("Live Channel"));
        assert_eq!(item.upstream_model_name.as_deref(), Some("Live Model Alias"));

        // Names identical to their raw ids are treated as missing.
        let mut raw = make_detail("trace-raw", "native-provider", 200, 10, 20);
        raw.summary.provider_name = Some("native-provider".to_string());
        raw.summary.requested_model = Some("raw-model".to_string());
        raw.summary.upstream_model_id = Some("raw-model".to_string());
        raw.summary.upstream_model_name = Some("raw-model".to_string());
        record_request_summary(&db, &settings, &raw).expect("record raw row");
        let logs = request_logs(&db, &GatewayRequestLogFilters::default(), 0, 10, true)
            .expect("raw row");
        let item = logs
            .data
            .iter()
            .find(|item| item.trace_id == "trace-raw")
            .expect("raw row");
        assert_eq!(item.provider_name, None);
        assert_eq!(item.upstream_model_name, None);
    }

    #[test]
    fn request_logs_search_matches_aliases_route_names_and_provider_rows() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        put_custom_channel_with_models(
            &db,
            "channel-alias",
            "Alias Channel",
            &[("public-alias-model", "vendor-alias-model", "Friendly Alias Name")],
        );
        put_model_route(&db, "route-friendly", "routed-model-id", "Routed Friendly Name");

        let mut channel_detail = make_detail("trace-channel-alias", "channel-alias", 200, 1, 2);
        channel_detail.summary.provider_name = None;
        channel_detail.summary.requested_model = Some("public-alias-model".to_string());
        channel_detail.summary.upstream_model_id = Some("vendor-alias-model".to_string());
        channel_detail.summary.upstream_model_name = None;
        record_request_summary(&db, &settings, &channel_detail).expect("record channel alias");

        let mut routed_detail = make_detail("trace-routed", "provider-beta", 200, 1, 2);
        routed_detail.summary.requested_model = Some("routed-model-id".to_string());
        routed_detail.summary.upstream_model_id = Some("some-upstream".to_string());
        routed_detail.summary.upstream_model_name = None;
        record_request_summary(&db, &settings, &routed_detail).expect("record routed");

        let mut snapshot_detail = make_detail("trace-snapshot-alias", "provider-gamma", 200, 1, 2);
        snapshot_detail.summary.requested_model = Some("other-requested".to_string());
        snapshot_detail.summary.upstream_model_id = Some("other-upstream".to_string());
        snapshot_detail.summary.upstream_model_name = Some("Stored Alias Only".to_string());
        record_request_summary(&db, &settings, &snapshot_detail).expect("record snapshot alias");

        let mut provider_detail = make_detail("trace-provider-snapshot", "native-gamma", 200, 1, 2);
        provider_detail.summary.provider_name = Some("Stored Provider Filter Name".to_string());
        record_request_summary(&db, &settings, &provider_detail)
            .expect("record provider snapshot");

        let mut plugin_detail = make_detail("trace-plugin-row", "plugin-row-id", 200, 1, 2);
        plugin_detail.summary.provider_name = None;
        record_request_summary(&db, &settings, &plugin_detail).expect("record plugin row detail");
        let plugin_rows =
            vec![plugin_provider_row_with_models("plugin-row-id", "Plugin Row Channel", &[])];

        let by_alias = request_logs_with_plugin_rows(
            &db,
            &GatewayRequestLogFilters {
                model: Some("Friendly Alias".to_string()),
                ..Default::default()
            },
            0,
            10,
            true,
            &plugin_rows,
        )
        .expect("filter by channel model alias");
        assert_eq!(by_alias.data.len(), 1);
        assert_eq!(by_alias.data[0].trace_id, "trace-channel-alias");

        let by_route = request_logs_with_plugin_rows(
            &db,
            &GatewayRequestLogFilters {
                model: Some("routed friendly".to_string()),
                ..Default::default()
            },
            0,
            10,
            true,
            &plugin_rows,
        )
        .expect("filter by model route display name");
        assert_eq!(by_route.data.len(), 1);
        assert_eq!(by_route.data[0].trace_id, "trace-routed");

        let by_snapshot = request_logs_with_plugin_rows(
            &db,
            &GatewayRequestLogFilters {
                model: Some("Stored Alias Only".to_string()),
                ..Default::default()
            },
            0,
            10,
            true,
            &plugin_rows,
        )
        .expect("filter by stored upstream alias");
        assert_eq!(by_snapshot.data.len(), 1);
        assert_eq!(by_snapshot.data[0].trace_id, "trace-snapshot-alias");

        let by_provider_snapshot = request_logs_with_plugin_rows(
            &db,
            &GatewayRequestLogFilters {
                provider_name: Some("stored provider filter".to_string()),
                ..Default::default()
            },
            0,
            10,
            true,
            &plugin_rows,
        )
        .expect("filter by stored provider name");
        assert_eq!(by_provider_snapshot.data.len(), 1);
        assert_eq!(
            by_provider_snapshot.data[0].trace_id,
            "trace-provider-snapshot"
        );

        let by_plugin_row = request_logs_with_plugin_rows(
            &db,
            &GatewayRequestLogFilters {
                provider_name: Some("plugin row".to_string()),
                ..Default::default()
            },
            0,
            10,
            true,
            &plugin_rows,
        )
        .expect("filter by plugin provider row name");
        assert_eq!(by_plugin_row.data.len(), 1);
        assert_eq!(by_plugin_row.data[0].trace_id, "trace-plugin-row");
        assert_eq!(
            by_plugin_row.data[0].provider_name.as_deref(),
            Some("Plugin Row Channel")
        );
    }

    #[test]
    fn model_stats_requested_merges_channels_and_rollups_into_breakdown() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        put_custom_channel_with_models(
            &db,
            "channel-one",
            "Channel One",
            &[("public-requested-model", "vendor-one", "Vendor One Name")],
        );
        put_custom_channel_with_models(
            &db,
            "channel-two",
            "Channel Two",
            &[("public-requested-model", "vendor-two", "Vendor Two Name")],
        );

        let mut detail_one = make_detail("trace-req-detail-one", "channel-one", 200, 10, 20);
        detail_one.summary.provider_name = None;
        detail_one.summary.requested_model = Some("public-requested-model".to_string());
        detail_one.summary.upstream_model_id = Some("vendor-one".to_string());
        detail_one.summary.upstream_model_name = None;
        record_request_summary(&db, &settings, &detail_one).expect("record detail one");

        let mut detail_two = make_detail("trace-req-detail-two", "channel-two", 200, 5, 10);
        detail_two.summary.provider_name = None;
        detail_two.summary.requested_model = Some("public-requested-model".to_string());
        detail_two.summary.upstream_model_id = Some("vendor-two".to_string());
        detail_two.summary.upstream_model_name = None;
        record_request_summary(&db, &settings, &detail_two).expect("record detail two");

        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_daily_rollups (
                    date, app_type, provider_id, model, request_model, request_count, success_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, avg_latency_ms, latency_sample_count
                ) VALUES (
                    '2026-05-18', 'claude', 'channel-two', 'vendor-two', 'public-requested-model',
                    2, 2, 100, 50, 0, 0, '0.100000', 200, 2
                )",
                [],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert requested rollup");

        put_model_route(&db, "route-friendly", "routed-req-model", "Friendly Routed Model");
        let mut routed_detail = make_detail("trace-routed-req", "channel-one", 200, 1, 2);
        routed_detail.summary.provider_name = None;
        routed_detail.summary.requested_model = Some("routed-req-model".to_string());
        routed_detail.summary.upstream_model_id = Some("vendor-one".to_string());
        routed_detail.summary.upstream_model_name = None;
        record_request_summary(&db, &settings, &routed_detail).expect("record routed detail");

        let mut single_upstream =
            make_detail("trace-single-upstream", "channel-one", 200, 1, 2);
        single_upstream.summary.provider_name = None;
        single_upstream.summary.requested_model = Some("single-alias-req".to_string());
        single_upstream.summary.upstream_model_id = Some("vendor-one".to_string());
        single_upstream.summary.upstream_model_name = None;
        record_request_summary(&db, &settings, &single_upstream)
            .expect("record single upstream detail");

        let rows = model_stats_with_options(
            &db,
            None,
            None,
            None,
            true,
            GatewayModelStatsGroupBy::Requested,
            &[],
        )
        .expect("requested model stats");
        let by_requested = rows
            .iter()
            .map(|row| (row.model.as_str(), row))
            .collect::<BTreeMap<_, _>>();

        let group = by_requested
            .get("public-requested-model")
            .unwrap_or_else(|| panic!("requested group missing; got {:?}", by_requested.keys()));
        assert_eq!(group.request_count, 4);
        assert_eq!(group.total_tokens, 30 + 15 + 150);
        assert_eq!(group.model_display_name, None);
        assert_eq!(group.upstream_breakdown.len(), 2);
        assert_eq!(group.upstream_breakdown[0].provider_id, "channel-two");
        assert_eq!(group.upstream_breakdown[0].provider_name.as_deref(), Some("Channel Two"));
        assert_eq!(group.upstream_breakdown[0].upstream_model_id, "vendor-two");
        assert_eq!(
            group.upstream_breakdown[0].upstream_model_name.as_deref(),
            Some("Vendor Two Name")
        );
        assert_eq!(group.upstream_breakdown[0].request_count, 3);
        assert_eq!(group.upstream_breakdown[0].total_tokens, 15 + 150);
        assert_eq!(group.upstream_breakdown[0].total_cost_usd, "0.100000");
        assert_eq!(group.upstream_breakdown[1].provider_id, "channel-one");
        assert_eq!(group.upstream_breakdown[1].provider_name.as_deref(), Some("Channel One"));
        assert_eq!(group.upstream_breakdown[1].upstream_model_id, "vendor-one");
        assert_eq!(
            group.upstream_breakdown[1].upstream_model_name.as_deref(),
            Some("Vendor One Name")
        );
        assert_eq!(group.upstream_breakdown[1].request_count, 1);
        assert_eq!(group.upstream_breakdown[1].total_tokens, 30);

        let routed = by_requested
            .get("routed-req-model")
            .unwrap_or_else(|| panic!("routed group missing; got {:?}", by_requested.keys()));
        assert_eq!(
            routed.model_display_name.as_deref(),
            Some("Friendly Routed Model")
        );
        assert_eq!(routed.upstream_breakdown.len(), 1);
        assert_eq!(
            routed.upstream_breakdown[0].upstream_model_name.as_deref(),
            Some("Vendor One Name")
        );

        let single = by_requested
            .get("single-alias-req")
            .unwrap_or_else(|| panic!("single group missing; got {:?}", by_requested.keys()));
        assert_eq!(single.model_display_name.as_deref(), Some("Vendor One Name"));
    }

    #[test]
    fn model_stats_upstream_reports_display_name_and_pricing_fallback() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        insert_model_pricing(&db, "public-model-x", "2", "8");

        let mut detail = make_detail("trace-upstream-x", "plugin-channel-x", 200, 100, 50);
        detail.summary.provider_name = None;
        detail.summary.requested_model = Some("public-model-x".to_string());
        detail.summary.upstream_model_id = Some("vendor-x".to_string());
        detail.summary.upstream_model_name = Some("Snapshot Vendor Name".to_string());
        record_request_summary(&db, &settings, &detail).expect("record upstream alias detail");

        let plugin_rows = vec![plugin_provider_row_with_models(
            "plugin-channel-x",
            "Plugin Channel Display",
            &[("public-model-x", "vendor-x", "Vendor X Friendly Name")],
        )];

        let rows = model_stats_with_options(
            &db,
            None,
            None,
            None,
            true,
            GatewayModelStatsGroupBy::Upstream,
            &plugin_rows,
        )
        .expect("upstream model stats");
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.model, "vendor-x");
        assert_eq!(row.model_display_name.as_deref(), Some("Vendor X Friendly Name"));
        assert!(row.has_pricing);
        let pricing = row.pricing.as_ref().expect("pricing fallback DTO");
        assert_eq!(pricing.input_cost_per_million, "2");
        assert_eq!(pricing.output_cost_per_million, "8");

        let snapshot_rows = model_stats_with_options(
            &db,
            None,
            None,
            None,
            true,
            GatewayModelStatsGroupBy::Upstream,
            &[],
        )
        .expect("upstream stats snapshot fallback");
        assert_eq!(snapshot_rows.len(), 1);
        assert_eq!(
            snapshot_rows[0].model_display_name.as_deref(),
            Some("Snapshot Vendor Name")
        );
        assert!(snapshot_rows[0].has_pricing);
    }

    #[test]
    fn provider_stats_resolves_plugin_channel_and_snapshot_fallback() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        let mut detail = make_detail("trace-plugin-provider", "plugin-alpha", 200, 10, 20);
        detail.summary.provider_name = Some("Plugin Snapshot Name".to_string());
        record_request_summary(&db, &settings, &detail).expect("record plugin provider detail");

        let plugin_rows = vec![plugin_provider_row_with_models(
            "plugin-alpha",
            "Plugin Live Name",
            &[],
        )];
        let live = provider_stats_with_plugin_rows(&db, None, None, None, true, &plugin_rows)
            .expect("provider stats with plugin rows");
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].provider_name.as_deref(), Some("Plugin Live Name"));

        let fallback = provider_stats(&db, None, None, None, true)
            .expect("provider stats without plugin rows");
        assert_eq!(fallback.len(), 1);
        assert_eq!(
            fallback[0].provider_name.as_deref(),
            Some("Plugin Snapshot Name")
        );
    }

    #[test]
    fn detail_summary_and_overlay_resolve_live_aliases_and_snapshots() {
        let db = test_db();
        let settings = ProxyGatewaySettings::default();
        put_custom_channel_with_models(
            &db,
            "channel-hist",
            "History Channel",
            &[("hist-public", "hist-vendor", "History Model Alias")],
        );

        let mut detail = make_detail("trace-hist", "channel-hist", 200, 10, 20);
        detail.summary.provider_name = None;
        detail.summary.requested_model = Some("hist-public".to_string());
        detail.summary.upstream_model_id = Some("hist-vendor".to_string());
        detail.summary.upstream_model_name = None;
        record_request_summary(&db, &settings, &detail).expect("record historical detail");

        let fallback = request_log_detail_from_summary(&db, "trace-hist")
            .expect("summary detail")
            .expect("detail exists");
        assert_eq!(
            fallback.summary.provider_name.as_deref(),
            Some("History Channel")
        );
        assert_eq!(
            fallback.summary.upstream_model_name.as_deref(),
            Some("History Model Alias")
        );

        let mut native = make_detail("trace-snap", "native-snap", 200, 10, 20);
        native.summary.provider_name = Some("Native Snapshot Provider".to_string());
        native.summary.requested_model = Some("snap-requested".to_string());
        native.summary.upstream_model_id = Some("snap-upstream".to_string());
        native.summary.upstream_model_name = Some("Snap Upstream Alias".to_string());
        record_request_summary(&db, &settings, &native).expect("record snapshot detail");
        let snapshot_detail = request_log_detail_from_summary(&db, "trace-snap")
            .expect("snapshot detail")
            .expect("snapshot exists");
        assert_eq!(
            snapshot_detail.summary.provider_name.as_deref(),
            Some("Native Snapshot Provider")
        );
        assert_eq!(
            snapshot_detail.summary.upstream_model_name.as_deref(),
            Some("Snap Upstream Alias")
        );

        let now = Utc::now();
        let mut historical = make_detail("unused", "channel-hist", 200, 10, 20);
        historical.summary.trace_id = "trace-hist".to_string();
        historical.summary.provider_name = Some("Old JSONL Name".to_string());
        historical.summary.requested_model = Some("hist-public".to_string());
        historical.summary.upstream_model_id = Some("hist-vendor".to_string());
        historical.summary.upstream_model_name = None;
        historical.provider_attempts.push(GatewayProviderAttempt {
            provider_id: Some("channel-hist".to_string()),
            provider_name: None,
            upstream_model_id: Some("hist-vendor".to_string()),
            upstream_model_name: None,
            status_code: Some(200),
            success: true,
            error_category: None,
            error_message: None,
            attempt_count: 1,
            total_attempt_count: 1,
            started_at: Some(now),
            duration_ms: Some(12),
            retry_wait_ms: None,
            sticky_hit: None,
        });
        overlay_request_log_display_names(&db, "trace-hist", &mut historical, &[])
            .expect("overlay historical detail");
        assert_eq!(
            historical.summary.provider_name.as_deref(),
            Some("History Channel")
        );
        assert_eq!(
            historical.summary.upstream_model_name.as_deref(),
            Some("History Model Alias")
        );
        assert_eq!(
            historical.provider_attempts[0].provider_name.as_deref(),
            Some("History Channel")
        );
        assert_eq!(
            historical.provider_attempts[0].upstream_model_name.as_deref(),
            Some("History Model Alias")
        );

        let mut native_history = make_detail("unused-snap", "native-snap", 200, 10, 20);
        native_history.summary.trace_id = "trace-snap".to_string();
        native_history.summary.provider_name = None;
        native_history.summary.requested_model = Some("snap-requested".to_string());
        native_history.summary.upstream_model_id = Some("snap-upstream".to_string());
        native_history.summary.upstream_model_name = None;
        native_history.provider_attempts.push(GatewayProviderAttempt {
            provider_id: Some("native-snap".to_string()),
            provider_name: None,
            upstream_model_id: Some("snap-upstream".to_string()),
            upstream_model_name: None,
            status_code: Some(200),
            success: true,
            error_category: None,
            error_message: None,
            attempt_count: 1,
            total_attempt_count: 1,
            started_at: Some(now),
            duration_ms: Some(12),
            retry_wait_ms: None,
            sticky_hit: None,
        });
        overlay_request_log_display_names(&db, "trace-snap", &mut native_history, &[])
            .expect("overlay native snapshot detail");
        assert_eq!(
            native_history.summary.provider_name.as_deref(),
            Some("Native Snapshot Provider")
        );
        assert_eq!(
            native_history.summary.upstream_model_name.as_deref(),
            Some("Snap Upstream Alias")
        );
        assert_eq!(
            native_history.provider_attempts[0].provider_name.as_deref(),
            Some("Native Snapshot Provider")
        );
        assert_eq!(
            native_history.provider_attempts[0].upstream_model_name.as_deref(),
            Some("Snap Upstream Alias")
        );
    }

}
