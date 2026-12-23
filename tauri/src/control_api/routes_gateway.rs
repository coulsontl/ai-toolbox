//! `/v1/gateway/*` routes. Start/stop keep the backend's takeover preflight;
//! restart reuses the dedicated hot-restart path.

use std::collections::HashMap;
use std::str::FromStr;

use hyper::Method;
use rust_decimal::Decimal;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::redact::redact_value;
use super::routes::{
    approve_write, body_bool, body_optional_string, body_string, merge_settings_patch,
    merge_settings_patch_after_approval,
};
use super::ServerContext;
use crate::coding::proxy_gateway::commands as gateway_commands;
#[cfg(test)]
use crate::coding::proxy_gateway::types::GatewayUsageTool;
use crate::coding::proxy_gateway::types::{
    GatewayCliKey, GatewayRequestLogFilters, GatewaySessionDedupeDiagnosticInput,
    GatewayUsageToolFilter, ModelPricing, ModelPricingContextTier,
};
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::db::SqliteDbState;

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: Value,
) -> ApiResult<Value> {
    let tail = segments.get(1).map(String::as_str).unwrap_or_default();
    // Pricing is method-agnostic at this level: `pricing_routes` answers 405
    // for a known pricing path with an unsupported method and 404 for an
    // unknown path, so `PATCH` and friends must reach it instead of falling
    // into the top-level 404.
    if is_pricing_tail(tail) {
        return pricing_routes(context, method, segments, query, &body).await;
    }
    match (method, tail) {
        (&Method::GET, "settings") if is_exact_settings_path(segments) => {
            let settings = gateway_commands::proxy_gateway_get_settings(sqlite_state(context))
                .await
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(settings)?))
        }
        (&Method::PUT, "settings") if is_exact_settings_path(segments) => {
            save_gateway_settings(context, &body).await
        }
        (&Method::GET, "status") => {
            let status = gateway_commands::proxy_gateway_status(gateway_state(context))
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        (&Method::GET, "clis") => {
            let statuses = gateway_commands::proxy_gateway_cli_statuses(
                gateway_state(context),
                sqlite_state(context),
                context.app.clone(),
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(statuses)?))
        }
        (&Method::POST, "start") => {
            approve_write(
                context,
                RiskLevel::L2,
                "gateway.start",
                "Start the local proxy gateway",
                None,
                false,
            )
            .await?;
            let status = gateway_commands::proxy_gateway_start(
                gateway_state(context),
                sqlite_state(context),
                sqlite_state(context),
                context.app.clone(),
                None,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        (&Method::POST, "stop") => {
            approve_write(
                context,
                RiskLevel::L2,
                "gateway.stop",
                "Stop the local proxy gateway (rejected while any CLI is taken over)",
                None,
                false,
            )
            .await?;
            let status = gateway_commands::proxy_gateway_stop(
                gateway_state(context),
                sqlite_state(context),
                sqlite_state(context),
                context.app.clone(),
            )
            .await
            .map_err(gateway_stop_error)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        (&Method::POST, "restart") => {
            approve_write(
                context,
                RiskLevel::L1,
                "gateway.restart",
                "Restart the local proxy gateway runtime",
                None,
                false,
            )
            .await?;
            let status =
                gateway_commands::proxy_gateway_restart(context.app.clone())
                    .await
                    .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        (&Method::GET, "logs") => {
            let page = query
                .get("page")
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(0);
            let page_size = query
                .get("pageSize")
                .or_else(|| query.get("limit"))
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(20)
                .min(200);
            let mut filters = GatewayRequestLogFilters::default();
            filters.data_source = query.get("dataSource").cloned();
            filters.provider_name = query.get("providerName").cloned();
            filters.model = query.get("model").cloned();
            filters.status_code = query.get("statusCode").and_then(|value| value.parse().ok());
            if let Some(cli_key) = query.get("cliKey") {
                filters.cli_key = Some(gateway_usage_tool_filter(cli_key)?);
            }
            filters.only_failed = query
                .get("onlyFailed")
                .and_then(|value| value.parse::<bool>().ok());
            let logs = gateway_commands::proxy_gateway_request_logs(
                context.app.clone(),
                sqlite_state(context),
                Some(filters),
                Some(page),
                Some(page_size),
                None,
            )
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(logs)?))
        }
        // L0 read-only: explains the proxy <-> native session dedupe for the
        // most recent session rows. No write approval, no body text.
        (&Method::GET, "dedupe-diagnose") => {
            let input = parse_dedupe_diagnose_query(query)?;
            let report = gateway_commands::proxy_gateway_diagnose_session_dedupe(
                sqlite_state(context),
                Some(input),
            )
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(report)?))
        }
        (&Method::GET, "health") => {
            let items = gateway_commands::proxy_gateway_model_health_entries(
                context.app.clone(),
                gateway_state(context),
                sqlite_state(context),
                sqlite_state(context),
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(items)?))
        }
        (&Method::POST, "health" | "reset") => {
            if segments.get(2).map(String::as_str) != Some("reset") && tail != "reset" {
                return Err(ApiError::not_found("Unknown gateway health route"));
            }
            approve_write(
                context,
                RiskLevel::L1,
                "gateway.health.reset",
                "Clear model health cooldowns",
                None,
                false,
            )
            .await?;
            let result = gateway_commands::proxy_gateway_reset_model_health(
                &context.app,
                gateway_state(context).inner(),
            )
            .map_err(ApiError::from)?;
            Ok(redacted(result))
        }
        (&Method::POST, "takeover") => {
            let action = segments.get(2).map(String::as_str).unwrap_or_default();
            match action {
                "engage" => engage(context, body).await,
                "restore" => restore(context, body).await,
                "switch" => switch_primary(context, body).await,
                _ => Err(ApiError::not_found("Unknown gateway takeover route")),
            }
        }
        _ => Err(ApiError::not_found(format!(
            "Unknown gateway route '/{}'",
            segments.join("/")
        ))),
    }
}

async fn engage(context: &ServerContext, body: Value) -> ApiResult<Value> {
    let cli_key = normalize_cli_key(&body_string(&body, "cliKey")?)?;
    let mode = body_optional_string(&body, "mode").unwrap_or_else(|| "single".to_string());
    approve_write(
        context,
        RiskLevel::L2,
        "gateway.takeover.engage",
        format!("Take over '{cli_key}' through the local proxy gateway ({mode})"),
        Some(cli_key.clone()),
        false,
    )
    .await?;

    match mode.as_str() {
        "single" => {
            let provider_id = body_string(&body, "providerId")?;
            let status = gateway_commands::proxy_gateway_engage_single(
                gateway_state(context),
                sqlite_state(context),
                context.app.clone(),
                cli_key.parse_gateway_cli()?,
                provider_id,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        "failover" => {
            let status = gateway_commands::proxy_gateway_engage_failover(
                gateway_state(context),
                sqlite_state(context),
                context.app.clone(),
                cli_key.parse_gateway_cli()?,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        "aggregate" => {
            let gateway_cli = cli_key.parse_gateway_cli()?;
            // Missing fields fall back to the saved aggregate draft/manifest.
            // An omitted sub-flag must not silently reset the user's aliases,
            // naming mode, exposure selection or `[agents]` defaults.
            let existing = gateway_commands::proxy_gateway_aggregate_draft(
                context.app.clone(),
                gateway_cli,
            )
            .await
            .ok()
            .flatten();

            let provider_ids: Vec<String> = match body.get("providerIds").and_then(Value::as_array)
            {
                Some(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                None => existing
                    .as_ref()
                    .map(|draft| draft.provider_ids.clone())
                    .unwrap_or_default(),
            };
            if provider_ids.is_empty() {
                return Err(ApiError::bad_request(
                    "Aggregate mode requires at least one 'providerIds' entry",
                ));
            }
            let separator = body_optional_string(&body, "separator").or_else(|| {
                existing
                    .as_ref()
                    .map(|draft| draft.separator.clone())
            });
            let aliases = match body.get("aliases") {
                Some(value) => Some(
                    serde_json::from_value(value.clone()).map_err(|error| {
                        ApiError::bad_request(format!("Invalid aliases: {error}"))
                    })?,
                ),
                None => existing.as_ref().map(|draft| draft.aliases.clone()),
            };
            let naming = match body.get("naming") {
                Some(value) => serde_json::from_value(value.clone()).map(Some).map_err(
                    |error| ApiError::bad_request(format!("Invalid naming mode: {error}")),
                )?,
                None => existing.as_ref().map(|draft| draft.naming),
            };
            let cross_site_failover = body_bool(&body, "crossSiteFailover")
                .or_else(|| existing.as_ref().map(|draft| draft.cross_site_failover));
            let subagent_exposed_models = match body.get("subagentExposedModels") {
                Some(value) => Some(
                    serde_json::from_value::<Vec<String>>(value.clone()).map_err(|error| {
                        ApiError::bad_request(format!("Invalid subagentExposedModels: {error}"))
                    })?,
                ),
                None => existing
                    .as_ref()
                    .map(|draft| draft.subagent_exposed_models.clone()),
            };
            let subagent_model = body_optional_string(&body, "subagentModel").or_else(|| {
                existing
                    .as_ref()
                    .and_then(|draft| draft.subagent.as_ref())
                    .and_then(|subagent| subagent.model.clone())
            });
            let subagent_reasoning_effort =
                body_optional_string(&body, "subagentReasoningEffort").or_else(|| {
                    existing
                        .as_ref()
                        .and_then(|draft| draft.subagent.as_ref())
                        .and_then(|subagent| subagent.reasoning_effort.clone())
                });
            let status = gateway_commands::proxy_gateway_engage_aggregate(
                gateway_state(context),
                sqlite_state(context),
                context.app.clone(),
                gateway_cli,
                provider_ids,
                separator,
                aliases,
                naming,
                cross_site_failover,
                subagent_exposed_models,
                subagent_model,
                subagent_reasoning_effort,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        other => Err(ApiError::bad_request(format!(
            "Unknown takeover mode '{other}'; use single, failover or aggregate"
        ))),
    }
}

async fn restore(context: &ServerContext, body: Value) -> ApiResult<Value> {
    let cli_key = normalize_cli_key(&body_string(&body, "cliKey")?)?;
    approve_write(
        context,
        RiskLevel::L2,
        "gateway.takeover.restore",
        format!("Restore '{cli_key}' to direct CLI configuration"),
        Some(cli_key.clone()),
        false,
    )
    .await?;
    let status = gateway_commands::proxy_gateway_restore_cli_direct(
        gateway_state(context),
        sqlite_state(context),
        context.app.clone(),
        cli_key.parse_gateway_cli()?,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(status)?))
}

/// Switch the primary provider of a CLI that is already managed by the
/// gateway. Reuses the desktop orchestration (restore -> apply -> re-engage)
/// so failover and aggregate manifests keep their configuration.
async fn switch_primary(context: &ServerContext, body: Value) -> ApiResult<Value> {
    let cli_key = normalize_cli_key(&body_string(&body, "cliKey")?)?;
    let provider_id = body_string(&body, "providerId")?;
    approve_write(
        context,
        RiskLevel::L2,
        "gateway.takeover.switch",
        format!("Switch the gateway-managed provider of '{cli_key}' to '{provider_id}'"),
        Some(cli_key.clone()),
        false,
    )
    .await?;
    let status = gateway_commands::proxy_gateway_switch_primary_provider(
        context.app.clone(),
        cli_key.parse_gateway_cli()?,
        provider_id,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(status)?))
}

// ---- Global model pricing ---------------------------------------------------
//
// The `model_pricing` table is the single price source shared by gateway
// statistics, request details, session usage, model routes and the coding
// CLIs. These routes only adapt it to the control plane: reads call
// `get_model_pricing_list` / the model router's shared resolver, writes call
// the existing gateway commands after `approve_write`.

async fn pricing_routes(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    let leaf = segments.get(2).map(String::as_str);
    match (method, segments.len(), leaf) {
        (&Method::GET, 2, _) => pricing_list(context, query),
        (&Method::PUT, 2, _) => pricing_upsert(context, body).await,
        (&Method::DELETE, 2, _) => {
            let model_id = delete_model_pricing_target(query, None)?;
            pricing_delete(context, model_id).await
        }
        (&Method::GET, 3, Some("resolve")) => pricing_resolve(context, query),
        (&Method::POST, 3, Some("sync")) => pricing_sync(context).await,
        // `resolve` and `sync` are reserved sub-paths; deleting a model with
        // either name must use `?model=<id>` so the two forms cannot collide.
        (&Method::DELETE, 3, Some(id)) if !matches!(id, "resolve" | "sync") => {
            let model_id = delete_model_pricing_target(query, Some(id))?;
            pricing_delete(context, model_id).await
        }
        _ => Err(pricing_route_error(method, segments)),
    }
}

fn pricing_list(context: &ServerContext, query: &HashMap<String, String>) -> ApiResult<Value> {
    let items = gateway_commands::get_model_pricing_list(sqlite_state(context))
        .map_err(ApiError::from)?;
    let items = filter_model_pricing(items, query.get("query").map(String::as_str));
    Ok(redacted(serde_json::to_value(items)?))
}

/// Same matching as the desktop pricing modal's `filterModelPricing`: trim,
/// lowercase, and match `model_id` / `display_name` by substring. Price fields
/// stay out of the haystack so a one-digit query cannot match nearly every row.
fn filter_model_pricing(items: Vec<ModelPricing>, query: Option<&str>) -> Vec<ModelPricing> {
    let Some(keyword) = query.map(str::trim).filter(|value| !value.is_empty()) else {
        return items;
    };
    let keyword = keyword.to_lowercase();
    items
        .into_iter()
        .filter(|pricing| {
            pricing.model_id.to_lowercase().contains(&keyword)
                || pricing.display_name.to_lowercase().contains(&keyword)
        })
        .collect()
}

fn pricing_resolve(context: &ServerContext, query: &HashMap<String, String>) -> ApiResult<Value> {
    let model = query
        .get("model")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::bad_request("'model' query parameter is required"))?
        .to_string();
    // Reuse the model router's resolver: it already normalizes each price to a
    // finite non-negative f64 and reports the matched row and match kind. One
    // lookup also yields the row's context tiers.
    let db = sqlite_state(context);
    let (lookup, context_tiers) =
        crate::plugins::model_router::resolve_model_route_cost_with_tiers(db.inner(), &model)
            .map_err(ApiError::from)?
            .ok_or_else(|| ApiError::not_found(format!("No model pricing matched '{model}'")))?;
    let mut payload = json!({
        "modelId": model,
        "matchedModelId": lookup.matched_model_id,
        "matchKind": lookup.match_kind,
        "input": lookup.input,
        "output": lookup.output,
        "cacheRead": lookup.cache_read,
        "cacheWrite": lookup.cache_write,
    });
    if !context_tiers.is_empty() {
        payload["contextTiers"] = serde_json::to_value(context_tiers)?;
    }
    Ok(redacted(payload))
}

async fn pricing_upsert(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    // Parse before approval so a typo is a 400 without a desktop dialog.
    let pricing = parse_model_pricing_input(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "gateway.pricing.upsert",
        format!("Upsert model pricing '{}'", pricing.model_id),
        Some(pricing.model_id.clone()),
        false,
    )
    .await?;
    let saved = gateway_commands::upsert_model_pricing(sqlite_state(context), pricing)
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

async fn pricing_delete(context: &ServerContext, model_id: String) -> ApiResult<Value> {
    // The row must exist before the L2 dialog: a typo should not look like a
    // successful high-risk deletion.
    let items = gateway_commands::get_model_pricing_list(sqlite_state(context))
        .map_err(ApiError::from)?;
    if !items.iter().any(|row| row.model_id == model_id) {
        return Err(ApiError::not_found(format!(
            "Model pricing '{model_id}' was not found"
        )));
    }
    approve_write(
        context,
        RiskLevel::L2,
        "gateway.pricing.delete",
        format!("Delete model pricing '{model_id}'"),
        Some(model_id.clone()),
        false,
    )
    .await?;
    // The desktop dialog may stay open for a while; re-check existence after
    // approval so a concurrent delete is reported as 404 instead of a
    // "deleted": true for a row this request never removed.
    let items = gateway_commands::get_model_pricing_list(sqlite_state(context))
        .map_err(ApiError::from)?;
    if !items.iter().any(|row| row.model_id == model_id) {
        return Err(ApiError::not_found(format!(
            "Model pricing '{model_id}' was not found"
        )));
    }
    gateway_commands::delete_model_pricing(sqlite_state(context), model_id.clone())
        .map_err(ApiError::from)?;
    Ok(redacted(json!({ "deleted": true, "model_id": model_id })))
}

async fn pricing_sync(context: &ServerContext) -> ApiResult<Value> {
    approve_write(
        context,
        RiskLevel::L1,
        "gateway.pricing.sync",
        "Sync official model pricing list (insert missing rows only)".to_string(),
        None,
        false,
    )
    .await?;
    let result = gateway_commands::fetch_remote_model_pricing(sqlite_state(context))
        .await
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

/// Accepts the stored snake_case names plus the camelCase / short spellings a
/// form or Agent may send. Unknown keys are rejected so a typo cannot be
/// silently ignored (the upsert would otherwise save defaults).
fn parse_model_pricing_input(body: &Value) -> ApiResult<ModelPricing> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    const ALLOWED_KEYS: &[&str] = &[
        "model_id",
        "modelId",
        "display_name",
        "displayName",
        "input",
        "input_cost_per_million",
        "output",
        "output_cost_per_million",
        "cache_read",
        "cacheRead",
        "cache_read_cost_per_million",
        "cache_creation",
        "cacheCreation",
        "cache_write",
        "cacheWrite",
        "cache_creation_cost_per_million",
        "context_tiers",
        "contextTiers",
    ];
    if let Some(unknown) = object
        .keys()
        .find(|key| !ALLOWED_KEYS.contains(&key.as_str()))
    {
        return Err(ApiError::bad_request(format!(
            "Unknown model pricing field '{unknown}'"
        )));
    }

    let model_id = required_pricing_string(object, &["model_id", "modelId"], "model_id")?;
    let display_name = match pricing_field(object, &["display_name", "displayName"]) {
        Some((key, value)) => {
            let text = value.as_str().ok_or_else(|| {
                ApiError::bad_request(format!("'{key}' must be a string"))
            })?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                model_id.clone()
            } else {
                trimmed.to_string()
            }
        }
        None => model_id.clone(),
    };
    Ok(ModelPricing {
        model_id,
        display_name,
        input_cost_per_million: required_pricing_price(
            object,
            &["input_cost_per_million", "input"],
            "input",
        )?,
        output_cost_per_million: required_pricing_price(
            object,
            &["output_cost_per_million", "output"],
            "output",
        )?,
        cache_read_cost_per_million: optional_pricing_price(
            object,
            &["cache_read_cost_per_million", "cache_read", "cacheRead"],
        )?,
        cache_creation_cost_per_million: optional_pricing_price(
            object,
            &[
                "cache_creation_cost_per_million",
                "cache_creation",
                "cache_write",
                "cacheWrite",
                "cacheCreation",
            ],
        )?,
        context_tiers: match pricing_field(object, &["context_tiers", "contextTiers"]) {
            Some((key, value)) => parse_pricing_context_tiers(key, value)?,
            None => Vec::new(),
        },
    })
}

fn parse_pricing_context_tiers(key: &str, value: &Value) -> ApiResult<Vec<ModelPricingContextTier>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let entries = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' must be an array")))?;
    let mut tiers = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let object = entry.as_object().ok_or_else(|| {
            ApiError::bad_request(format!("'{key}[{index}]' must be a JSON object"))
        })?;
        const ALLOWED_TIER_KEYS: &[&str] = &[
            "over_tokens",
            "overTokens",
            "input",
            "input_cost_per_million",
            "inputCostPerMillion",
            "output",
            "output_cost_per_million",
            "outputCostPerMillion",
            "cache_read",
            "cacheRead",
            "cache_read_cost_per_million",
            "cacheReadCostPerMillion",
            "cache_creation",
            "cacheCreation",
            "cache_write",
            "cacheWrite",
            "cache_creation_cost_per_million",
            "cacheCreationCostPerMillion",
        ];
        if let Some(unknown) = object
            .keys()
            .find(|tier_key| !ALLOWED_TIER_KEYS.contains(&tier_key.as_str()))
        {
            return Err(ApiError::bad_request(format!(
                "Unknown context_tiers field '{unknown}' in '{key}[{index}]'"
            )));
        }
        let (over_key, over_value) =
            pricing_field(object, &["over_tokens", "overTokens"]).ok_or_else(|| {
                ApiError::bad_request(format!(
                    "'{key}[{index}].over_tokens' is required"
                ))
            })?;
        let over_tokens = parse_tier_over_tokens(over_key, over_value)?;
        tiers.push(ModelPricingContextTier {
            over_tokens,
            input_cost_per_million: optional_tier_price(
                object,
                &["input_cost_per_million", "inputCostPerMillion", "input"],
            )?,
            output_cost_per_million: optional_tier_price(
                object,
                &["output_cost_per_million", "outputCostPerMillion", "output"],
            )?,
            cache_read_cost_per_million: optional_tier_price(
                object,
                &[
                    "cache_read_cost_per_million",
                    "cacheReadCostPerMillion",
                    "cache_read",
                    "cacheRead",
                ],
            )?,
            cache_creation_cost_per_million: optional_tier_price(
                object,
                &[
                    "cache_creation_cost_per_million",
                    "cacheCreationCostPerMillion",
                    "cache_creation",
                    "cacheCreation",
                    "cache_write",
                    "cacheWrite",
                ],
            )?,
        });
    }
    crate::coding::proxy_gateway::pricing::normalize_context_tiers(tiers)
        .map_err(ApiError::bad_request)
}

fn parse_tier_over_tokens(key: &str, value: &Value) -> ApiResult<u64> {
    match value {
        Value::Number(number) => number.as_u64().ok_or_else(|| {
            ApiError::bad_request(format!("'{key}' must be a positive integer"))
        }),
        Value::String(raw) => raw
            .trim()
            .parse::<u64>()
            .map_err(|_| ApiError::bad_request(format!("'{key}' must be a positive integer"))),
        _ => Err(ApiError::bad_request(format!(
            "'{key}' must be a number or an integer string"
        ))),
    }
}

fn optional_tier_price(
    object: &Map<String, Value>,
    keys: &[&str],
) -> ApiResult<Option<String>> {
    match pricing_field(object, keys) {
        None => Ok(None),
        Some((_, Value::Null)) => Ok(None),
        Some((key, Value::String(raw))) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            normalize_pricing_decimal(trimmed).map(Some).ok_or_else(|| {
                ApiError::bad_request(format!(
                    "'{key}' must be a non-negative decimal number"
                ))
            })
        }
        Some((key, value)) => pricing_price_value(key, value).map(Some),
    }
}

fn pricing_field<'a, 'k>(
    object: &'a Map<String, Value>,
    keys: &'k [&'k str],
) -> Option<(&'k str, &'a Value)> {
    keys.iter()
        .find_map(|key| object.get(*key).map(|value| (*key, value)))
}

fn required_pricing_string(
    object: &Map<String, Value>,
    keys: &[&str],
    label: &str,
) -> ApiResult<String> {
    let (key, value) =
        pricing_field(object, keys).ok_or_else(|| ApiError::bad_request(format!("'{label}' is required")))?;
    let text = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' must be a string")))?
        .trim();
    if text.is_empty() {
        return Err(ApiError::bad_request(format!(
            "'{key}' must not be empty"
        )));
    }
    Ok(text.to_string())
}

fn required_pricing_price(
    object: &Map<String, Value>,
    keys: &[&str],
    label: &str,
) -> ApiResult<String> {
    let (key, value) =
        pricing_field(object, keys).ok_or_else(|| ApiError::bad_request(format!("'{label}' is required")))?;
    pricing_price_value(key, value)
}

fn optional_pricing_price(object: &Map<String, Value>, keys: &[&str]) -> ApiResult<String> {
    match pricing_field(object, keys) {
        Some((key, value)) => pricing_price_value(key, value),
        None => Ok("0".to_string()),
    }
}

/// Prices are stored as non-negative decimal strings (per million tokens).
/// JSON numbers and numeric strings are both accepted; the backend
/// (`pricing::normalize_model_pricing`) remains the final validator.
fn pricing_price_value(key: &str, value: &Value) -> ApiResult<String> {
    match value {
        Value::String(raw) => normalize_pricing_decimal(raw).ok_or_else(|| {
            ApiError::bad_request(format!(
                "'{key}' must be a non-negative decimal number"
            ))
        }),
        Value::Number(number) => {
            let parsed = number
                .as_f64()
                .filter(|price| price.is_finite() && *price >= 0.0)
                .ok_or_else(|| {
                    ApiError::bad_request(format!(
                        "'{key}' must be a non-negative decimal number"
                    ))
                })?;
            let text = if parsed == 0.0 {
                "0".to_string()
            } else {
                format!("{parsed}")
            };
            // A finite `f64` can still be far beyond `Decimal`'s range; reject
            // it here rather than letting the upsert fail as a 500 later.
            normalize_pricing_decimal(&text).ok_or_else(|| {
                ApiError::bad_request(format!(
                    "'{key}' is outside the supported decimal range"
                ))
            })
        }
        _ => Err(ApiError::bad_request(format!(
            "'{key}' must be a number or a decimal string"
        ))),
    }
}

/// Plain non-negative decimals only: no minus sign, no exponent, no
/// `NaN`/`inf`, and at least one digit on each side of the point.
///
/// A leading `+` is dropped, so `+1.5` is stored as `1.5`. The value must also
/// fit `Decimal`; that turns an overlong digit string into an immediate 400
/// instead of a 500 from `upsert_model_pricing`.
fn normalize_pricing_decimal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let body = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if body.is_empty() || body.starts_with('.') || body.ends_with('.') {
        return None;
    }
    let mut dot_seen = false;
    let mut digit_count = 0;
    for character in body.chars() {
        match character {
            '.' if !dot_seen => dot_seen = true,
            '0'..='9' => digit_count += 1,
            _ => return None,
        }
    }
    if digit_count == 0 {
        return None;
    }
    let parsed = Decimal::from_str(body).ok()?;
    (parsed >= Decimal::ZERO).then(|| body.to_string())
}

/// Both delete forms are supported: `?model=<id>` and `/<id>`. When neither is
/// given, or the two disagree, the request is rejected before approval.
fn delete_model_pricing_target(
    query: &HashMap<String, String>,
    path_id: Option<&str>,
) -> ApiResult<String> {
    let query_id = query
        .get("model")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty());
    let path_id = path_id.map(str::trim).filter(|value| !value.is_empty());
    match (query_id, path_id) {
        (Some(query_id), Some(path_id)) if query_id != path_id => Err(ApiError::bad_request(
            format!("Path model '{path_id}' does not match query model '{query_id}'"),
        )),
        (Some(query_id), _) => Ok(query_id.to_string()),
        (None, Some(path_id)) => Ok(path_id.to_string()),
        (None, None) => Err(ApiError::bad_request("'model' query parameter is required")),
    }
}

/// Whether `dispatch` should hand this tail to `pricing_routes` without
/// looking at the method first.
fn is_pricing_tail(tail: &str) -> bool {
    tail == "pricing"
}

fn is_known_pricing_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["gateway", "pricing"] | ["gateway", "pricing", _]
    )
}

fn pricing_route_error(method: &Method, segments: &[String]) -> ApiError {
    if is_known_pricing_path(segments) {
        ApiError::new(
            405,
            "method_not_allowed",
            format!(
                "Method {method} is not allowed on '/{}'",
                segments.join("/")
            ),
        )
    } else {
        ApiError::not_found(format!(
            "Unknown gateway pricing path '/{}'",
            segments.join("/")
        ))
    }
}

/// `aitoolbox gateway logs --cli claudecode` uses the coding-tab spelling; usage
/// statistics and the log filter use the gateway tool spelling. A plugin agent
/// passes its exact `agent:<id>` key through unchanged.
fn gateway_usage_tool_filter(cli_key: &str) -> ApiResult<GatewayUsageToolFilter> {
    let canonical = match cli_key {
        "claudecode" | "claude_code" => "claude",
        "claudedesktop" | "claude_desktop" => "claude_desktop",
        "geminicli" | "gemini_cli" => "gemini",
        other => other,
    };
    serde_json::from_value::<GatewayUsageToolFilter>(Value::String(canonical.to_string()))
        .map_err(|_| ApiError::bad_request(format!("Unknown gateway usage tool '{cli_key}'")))
}

/// Query parameters of the L0 dedupe diagnostic: an optional CLI filter and a
/// `limit` clamped to `1..=100` (default 20). A non-numeric `limit` is a 400,
/// never a silent default.
fn parse_dedupe_diagnose_query(
    query: &HashMap<String, String>,
) -> ApiResult<GatewaySessionDedupeDiagnosticInput> {
    let cli_key = match query.get("cliKey") {
        Some(raw) => Some(gateway_usage_tool_filter(raw)?),
        None => None,
    };
    let limit = match query.get("limit") {
        Some(raw) => Some(
            raw.trim()
                .parse::<u32>()
                .map_err(|_| ApiError::bad_request("'limit' must be an integer"))?
                .clamp(1, 100),
        ),
        None => None,
    };
    Ok(GatewaySessionDedupeDiagnosticInput { cli_key, limit })
}

fn normalize_cli_key(raw: &str) -> ApiResult<String> {
    super::routes_cli::normalize_cli_key(raw)
        .map(str::to_string)
        .ok_or_else(|| ApiError::bad_request(format!("Unknown CLI key '{raw}'")))
}

trait ParseGatewayCli {
    fn parse_gateway_cli(&self) -> ApiResult<GatewayCliKey>;
}

impl ParseGatewayCli for String {
    fn parse_gateway_cli(&self) -> ApiResult<GatewayCliKey> {
        let canonical = match self.as_str() {
            "claudecode" => "claude",
            "claudedesktop" => "claude_desktop",
            "geminicli" => "gemini",
            other => other,
        };
        serde_json::from_value(Value::String(canonical.to_string()))
            .map_err(|_| ApiError::bad_request(format!("'{}' cannot be taken over", self)))
    }
}

/// `ProxyGatewaySettings` is a full object on the Tauri command, so the partial
/// JSON patch is merged into a raw read first. The body may only name real
/// top-level fields the backend can save, and `***`/null keep stored values
/// through the same credential-preserving merge the provider PATCH routes use.
async fn save_gateway_settings(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    // Validate the patch before prompting so unknown top-level fields, wrong
    // types and an empty object are a 400 without a desktop dialog.
    let current = gateway_commands::proxy_gateway_get_settings(sqlite_state(context))
        .await
        .map_err(ApiError::from)?;
    merge_settings_patch(&current, body, "gateway settings")?;
    approve_write(
        context,
        RiskLevel::L1,
        "gateway.settings.update",
        "Update the local proxy gateway settings",
        None,
        false,
    )
    .await?;
    // Re-read after the approval wait and re-apply the same patch; the
    // pre-approval snapshot must not be saved or concurrent writes during the
    // dialog are silently rolled back.
    let merged = merge_settings_patch_after_approval(
        async {
            gateway_commands::proxy_gateway_get_settings(sqlite_state(context))
                .await
                .map_err(ApiError::from)
        },
        body,
        "gateway settings",
    )
    .await?;
    let saved = gateway_commands::proxy_gateway_update_settings(
        gateway_state(context),
        sqlite_state(context),
        context.app.clone(),
        merged,
    )
    .await
    .map_err(gateway_settings_error)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

/// `/v1/gateway/settings` is matched exactly: `/v1/gateway/settings/extra` is
/// not a variant of the settings route and must 404. The other gateway routes
/// keep their existing tail-based semantics.
fn is_exact_settings_path(segments: &[String]) -> bool {
    segments.len() == 2 && segments.get(1).map(String::as_str) == Some("settings")
}

/// `validate_settings` and the retry-expression parser report fixable input
/// errors as plain strings; keep them a 400 instead of the blanket 500.
fn gateway_settings_error(message: String) -> ApiError {
    if message.starts_with("Gateway ") || message.starts_with("Retryable status code") {
        ApiError::bad_request(message)
    } else {
        ApiError::from(message)
    }
}

/// `gateway.stop` refuses while a CLI is still taken over. That is a normal
/// precondition conflict, not an internal failure, so it gets its own code.
fn gateway_stop_error(error: String) -> ApiError {
    if error.contains("Restore gateway-taken-over CLIs") {
        ApiError::conflict(error)
    } else {
        ApiError::from(error)
    }
}

fn gateway_state(context: &ServerContext) -> crate::host::State<'_, ProxyGatewayState> {
    context.app.state::<ProxyGatewayState>()
}

fn sqlite_state(context: &ServerContext) -> crate::host::State<'_, SqliteDbState> {
    context.app.state::<SqliteDbState>()
}

#[allow(dead_code)]
fn redacted(value: Value) -> Value {
    let mut value = value;
    redact_value(&mut value);
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::proxy_gateway::types::ProxyGatewaySettings;
    use serde_json::json;

    #[test]
    fn gateway_settings_patch_merges_known_fields_and_keeps_the_rest() {
        let current = ProxyGatewaySettings::default();
        let merged = merge_settings_patch(
            &current,
            &json!({
                "listen_port": 38000,
                "request_log_enabled": false,
                "app_configs": {"codex": {"max_retry_count": 3}}
            }),
            "gateway settings",
        )
        .unwrap();
        assert_eq!(merged.listen_port, 38000);
        assert!(!merged.request_log_enabled);
        assert_eq!(
            merged.app_configs[&GatewayCliKey::Codex].max_retry_count,
            Some(3)
        );
        // Omitted fields keep their stored values.
        assert_eq!(
            merged.streaming_idle_timeout_secs,
            current.streaming_idle_timeout_secs
        );
        assert_eq!(merged.enabled_cli_keys, current.enabled_cli_keys);
    }

    #[test]
    fn gateway_settings_patch_rejects_unknown_or_invalid_fields() {
        let current = ProxyGatewaySettings::default();

        let unknown = merge_settings_patch(
            &current,
            &json!({"unknown_setting": true}),
            "gateway settings",
        )
        .unwrap_err();
        assert_eq!(unknown.status, 400);
        assert!(unknown.message.contains("Unknown gateway settings field"));

        let wrong_type =
            merge_settings_patch(&current, &json!({"listen_port": "8080"}), "gateway settings")
                .unwrap_err();
        assert_eq!(wrong_type.status, 400);

        let empty = merge_settings_patch(&current, &json!({}), "gateway settings").unwrap_err();
        assert_eq!(empty.status, 400);
    }

    #[test]
    fn gateway_settings_route_requires_an_exact_path() {
        let exact = vec!["gateway".to_string(), "settings".to_string()];
        assert!(is_exact_settings_path(&exact));

        let with_extra = vec![
            "gateway".to_string(),
            "settings".to_string(),
            "extra".to_string(),
        ];
        assert!(!is_exact_settings_path(&with_extra));
        assert!(!is_exact_settings_path(&["gateway".to_string()]));
    }

    #[test]
    fn gateway_settings_validation_errors_are_bad_requests() {
        let error = gateway_settings_error("Gateway listen port must be 1024 or higher".to_string());
        assert_eq!(error.status, 400);
        let error = gateway_settings_error(
            "Retryable status code range is inverted: 599-500".to_string(),
        );
        assert_eq!(error.status, 400);
        let error = gateway_settings_error("database is locked".to_string());
        assert_eq!(error.status, 500);
    }

    #[test]
    fn gateway_stop_precondition_is_a_conflict_not_an_internal_error() {
        let error = gateway_stop_error(
            "Restore gateway-taken-over CLIs to direct mode before stopping the gateway".to_string(),
        );
        assert_eq!(error.status, 409);
        assert_eq!(error.code, "conflict");
        assert_eq!(gateway_stop_error("disk full".to_string()).status, 500);
    }

    #[test]
    fn gateway_logs_cli_keys_map_to_the_usage_tool_spelling() {
        assert_eq!(
            gateway_usage_tool_filter("claudecode").unwrap(),
            GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Claude)
        );
        assert_eq!(
            gateway_usage_tool_filter("claudedesktop").unwrap(),
            GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::ClaudeDesktop)
        );
        assert_eq!(
            gateway_usage_tool_filter("geminicli").unwrap(),
            GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Gemini)
        );
        assert_eq!(
            gateway_usage_tool_filter("codex").unwrap(),
            GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Codex)
        );
        assert_eq!(
            gateway_usage_tool_filter("plugin").unwrap(),
            GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Plugin)
        );
        assert_eq!(gateway_usage_tool_filter("not-a-cli").unwrap_err().status, 400);
    }

    #[test]
    fn gateway_logs_accept_exact_plugin_agent_keys_only() {
        assert_eq!(
            gateway_usage_tool_filter("agent:alpha").unwrap(),
            GatewayUsageToolFilter::Agent("alpha".to_string())
        );
        assert_eq!(
            gateway_usage_tool_filter("agent:../x").unwrap_err().status,
            400
        );
        assert_eq!(gateway_usage_tool_filter("agent:").unwrap_err().status, 400);
    }

    fn dedupe_query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn dedupe_diagnose_query_accepts_the_cli_filter_and_clamps_limit() {
        let input = parse_dedupe_diagnose_query(&dedupe_query(&[
            ("cliKey", "claudecode"),
            ("limit", "50"),
        ]))
        .unwrap();
        assert_eq!(
            input.cli_key,
            Some(GatewayUsageToolFilter::BuiltIn(GatewayUsageTool::Claude))
        );
        assert_eq!(input.limit, Some(50));

        let agent = parse_dedupe_diagnose_query(&dedupe_query(&[("cliKey", "agent:alpha")]))
            .unwrap();
        assert_eq!(
            agent.cli_key,
            Some(GatewayUsageToolFilter::Agent("alpha".to_string()))
        );
        assert_eq!(agent.limit, None, "the command applies the default 20");

        let clamped_low =
            parse_dedupe_diagnose_query(&dedupe_query(&[("limit", "0")])).unwrap();
        assert_eq!(clamped_low.limit, Some(1));
        let clamped_high =
            parse_dedupe_diagnose_query(&dedupe_query(&[("limit", "1000")])).unwrap();
        assert_eq!(clamped_high.limit, Some(100));
    }

    #[test]
    fn dedupe_diagnose_query_rejects_unknown_cli_and_non_numeric_limit() {
        let unknown = parse_dedupe_diagnose_query(&dedupe_query(&[("cliKey", "not-a-cli")]))
            .unwrap_err();
        assert_eq!(unknown.status, 400);

        let malformed_agent =
            parse_dedupe_diagnose_query(&dedupe_query(&[("cliKey", "agent:../x")]))
                .unwrap_err();
        assert_eq!(malformed_agent.status, 400);

        let bad_limit =
            parse_dedupe_diagnose_query(&dedupe_query(&[("limit", "twenty")])).unwrap_err();
        assert_eq!(bad_limit.status, 400);
        let negative_limit =
            parse_dedupe_diagnose_query(&dedupe_query(&[("limit", "-5")])).unwrap_err();
        assert_eq!(negative_limit.status, 400);
    }

    fn pricing_row(model_id: &str, display_name: &str) -> ModelPricing {
        ModelPricing {
            model_id: model_id.to_string(),
            display_name: display_name.to_string(),
            input_cost_per_million: "1".to_string(),
            output_cost_per_million: "2".to_string(),
            cache_read_cost_per_million: "0".to_string(),
            cache_creation_cost_per_million: "0".to_string(),
            context_tiers: Vec::new(),
        }
    }

    #[test]
    fn pricing_input_accepts_snake_case_strings_and_numbers() {
        let pricing = parse_model_pricing_input(&json!({
            "model_id": " demo-model ",
            "display_name": " Demo ",
            "input_cost_per_million": "1.25",
            "output_cost_per_million": 2.5,
            "cache_read_cost_per_million": "0.125",
            "cache_creation_cost_per_million": 0,
        }))
        .unwrap();
        assert_eq!(pricing.model_id, "demo-model");
        assert_eq!(pricing.display_name, "Demo");
        assert_eq!(pricing.input_cost_per_million, "1.25");
        assert_eq!(pricing.output_cost_per_million, "2.5");
        assert_eq!(pricing.cache_read_cost_per_million, "0.125");
        assert_eq!(pricing.cache_creation_cost_per_million, "0");
    }

    #[test]
    fn pricing_input_accepts_camel_case_and_short_aliases() {
        let pricing = parse_model_pricing_input(&json!({
            "modelId": "demo",
            "displayName": "  ",
            "input": "1",
            "output": 2,
            "cacheRead": "0.1",
            "cacheWrite": "0.2",
        }))
        .unwrap();
        assert_eq!(pricing.model_id, "demo");
        // A blank display name falls back to the model id; the backend rejects
        // an empty name, so this must be filled here rather than at the dialog.
        assert_eq!(pricing.display_name, "demo");
        assert_eq!(pricing.output_cost_per_million, "2");
        assert_eq!(pricing.cache_read_cost_per_million, "0.1");
        assert_eq!(pricing.cache_creation_cost_per_million, "0.2");

        let pricing = parse_model_pricing_input(&json!({
            "modelId": "demo",
            "input": 1,
            "output": 2,
        }))
        .unwrap();
        assert_eq!(pricing.cache_read_cost_per_million, "0");
        assert_eq!(pricing.cache_creation_cost_per_million, "0");
    }

    #[test]
    fn pricing_input_rejects_unknown_fields_and_invalid_prices() {
        let unknown = parse_model_pricing_input(&json!({
            "model_id": "m",
            "input": "1",
            "output": "2",
            "input_cost": "1",
        }))
        .unwrap_err();
        assert_eq!(unknown.status, 400);
        assert!(unknown.message.contains("Unknown model pricing field"));

        for body in [
            json!({"input": "1", "output": "2"}),
            json!({"model_id": "  ", "input": "1", "output": "2"}),
            json!({"model_id": "m", "output": "2"}),
            json!({"model_id": "m", "input": "1"}),
            json!({"model_id": "m", "input": "-1", "output": "2"}),
            json!({"model_id": "m", "input": -1, "output": 2}),
            json!({"model_id": "m", "input": "1e3", "output": "2"}),
            json!({"model_id": "m", "input": "abc", "output": "2"}),
            json!({"model_id": "m", "input": ".5", "output": "2"}),
            json!({"model_id": "m", "input": "1", "output": "2", "cacheRead": "-0.1"}),
            json!({"model_id": "m", "input": "1", "output": "2", "cache_write": true}),
            json!({"model_id": 42, "input": "1", "output": "2"}),
            json!([]),
        ] {
            let error = parse_model_pricing_input(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body} must be rejected");
        }
    }

    #[test]
    fn pricing_input_accepts_context_tiers_with_aliases_and_normalizes_order() {
        let pricing = parse_model_pricing_input(&json!({
            "model_id": "demo",
            "input": "1",
            "output": "2",
            "contextTiers": [
                {
                    "overTokens": 200000,
                    "input": 10,
                    "outputCostPerMillion": "37.5",
                    "cacheRead": "",
                    "cacheWrite": null
                },
                {
                    "over_tokens": "100000",
                    "input_cost_per_million": "5",
                    "cache_creation_cost_per_million": "1.25"
                }
            ]
        }))
        .unwrap();
        assert_eq!(pricing.context_tiers.len(), 2);
        assert_eq!(pricing.context_tiers[0].over_tokens, 100_000);
        assert_eq!(pricing.context_tiers[0].input_cost_per_million.as_deref(), Some("5"));
        assert_eq!(
            pricing.context_tiers[0].cache_creation_cost_per_million.as_deref(),
            Some("1.25")
        );
        assert_eq!(pricing.context_tiers[1].over_tokens, 200_000);
        assert_eq!(pricing.context_tiers[1].input_cost_per_million.as_deref(), Some("10"));
        assert_eq!(pricing.context_tiers[1].output_cost_per_million.as_deref(), Some("37.5"));
        assert_eq!(pricing.context_tiers[1].cache_read_cost_per_million, None);
        assert_eq!(pricing.context_tiers[1].cache_creation_cost_per_million, None);

        let empty = parse_model_pricing_input(&json!({
            "model_id": "demo",
            "input": "1",
            "output": "2",
            "context_tiers": []
        }))
        .unwrap();
        assert!(empty.context_tiers.is_empty());
    }

    #[test]
    fn pricing_input_rejects_invalid_context_tiers() {
        for body in [
            json!({"model_id":"m","input":"1","output":"2","context_tiers":"not-an-array"}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[1]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":1000,"input":"1","typo":"x"}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"input":"1"}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":0,"input":"1"}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":-1,"input":"1"}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":1.5,"input":"1"}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":1000,"input":""}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":1000,"input":null}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":1000,"input":"-1"}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":1000,"input":"abc"}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[{"over_tokens":1000,"input":true}]}),
            json!({"model_id":"m","input":"1","output":"2","context_tiers":[
                {"over_tokens":1000,"input":"1"},
                {"over_tokens":1000,"input":"2"}
            ]}),
        ] {
            let error = parse_model_pricing_input(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body} must be rejected");
        }
    }

    #[test]
    fn pricing_input_normalizes_leading_plus_and_rejects_overflowing_digits() {
        let pricing = parse_model_pricing_input(&json!({
            "model_id": "demo",
            "input": "+1.5",
            "output": "+2",
        }))
        .unwrap();
        assert_eq!(pricing.input_cost_per_million, "1.5");
        assert_eq!(pricing.output_cost_per_million, "2");

        // A 400-digit number is unparseable as a `Decimal`; rejecting it here
        // keeps the error a 400 instead of an upsert 500.
        let huge = format!("1{}", "0".repeat(400));
        let error = parse_model_pricing_input(&json!({
            "model_id": "demo",
            "input": huge,
            "output": "2",
        }))
        .unwrap_err();
        assert_eq!(error.status, 400);
    }

    #[test]
    fn pricing_dispatch_forwards_any_method_to_the_pricing_router() {
        // `dispatch` selects the pricing router by tail only; the router then
        // answers 405 for a known pricing path with an unsupported method.
        assert!(is_pricing_tail("pricing"));
        assert!(!is_pricing_tail("pricing-extra"));
        assert!(!is_pricing_tail("settings"));

        let parts = |items: &[&str]| items.iter().map(|item| item.to_string()).collect::<Vec<_>>();
        let error = pricing_route_error(&Method::PATCH, &parts(&["gateway", "pricing"]));
        assert_eq!(error.status, 405);
        assert_eq!(error.code, "method_not_allowed");
    }

    #[test]
    fn pricing_list_filters_model_or_display_name_case_insensitively() {
        let rows = vec![
            pricing_row("GPT-5", "Flagship"),
            pricing_row("claude-x", "Claude X"),
        ];
        assert_eq!(filter_model_pricing(rows.clone(), Some("  ")).len(), 2);
        assert_eq!(filter_model_pricing(rows.clone(), None).len(), 2);

        let filtered = filter_model_pricing(rows.clone(), Some("gpt"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].model_id, "GPT-5");

        let filtered = filter_model_pricing(rows, Some("claude"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].display_name, "Claude X");
    }

    #[test]
    fn pricing_delete_target_accepts_either_form_but_rejects_conflicts() {
        let query = |value: &str| {
            let mut map = HashMap::new();
            map.insert("model".to_string(), value.to_string());
            map
        };

        assert_eq!(
            delete_model_pricing_target(&query(" gpt-5 "), None).unwrap(),
            "gpt-5"
        );
        assert_eq!(
            delete_model_pricing_target(&HashMap::new(), Some(" gpt-5 ")).unwrap(),
            "gpt-5"
        );
        assert_eq!(
            delete_model_pricing_target(&query("gpt-5"), Some("gpt-5")).unwrap(),
            "gpt-5"
        );
        let empty_query = HashMap::new();
        assert_eq!(
            delete_model_pricing_target(&empty_query, Some("gpt-5")).unwrap(),
            "gpt-5"
        );

        for (query, path) in [
            (query("gpt-5"), Some("gpt-4")),
            (HashMap::new(), None),
            (query("  "), None),
            (query(""), Some(" ")),
        ] {
            let error = delete_model_pricing_target(&query, path).unwrap_err();
            assert_eq!(error.status, 400);
        }
    }

    #[test]
    fn pricing_paths_are_exact_and_report_405_for_known_leaves() {
        let parts = |items: &[&str]| items.iter().map(|item| item.to_string()).collect::<Vec<_>>();

        for parts_value in [
            vec!["gateway", "pricing"],
            vec!["gateway", "pricing", "resolve"],
            vec!["gateway", "pricing", "sync"],
            vec!["gateway", "pricing", "gpt-5"],
        ] {
            assert!(is_known_pricing_path(&parts(&parts_value)));
            assert_eq!(
                pricing_route_error(&Method::PATCH, &parts(&parts_value)).status,
                405
            );
        }

        for parts_value in [
            vec!["gateway", "pricing", "a", "b"],
            vec!["gateway", "pricing", "resolve", "extra"],
            vec!["gateway"],
        ] {
            assert!(!is_known_pricing_path(&parts(&parts_value)));
            assert_eq!(
                pricing_route_error(&Method::PATCH, &parts(&parts_value)).status,
                404
            );
        }
    }
}
