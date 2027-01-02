//! `/v1/plugins/*` routes. Every mutation goes through the same Tauri command
//! the desktop page uses, so installs, runtime reloads and event broadcasts
//! keep a single implementation.

use std::collections::HashMap;

use hyper::Method;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::redact::mask_secret_header_overrides;
use super::routes::{
    approve_write, body_bool, body_optional_string, body_string, redacted, reject_unknown_fields,
};
use super::ServerContext;
use crate::coding::proxy_gateway::types::{
    CustomBodyOverride, CustomHeaderOverride, CustomTransformOptions,
};
use crate::plugins::credential_schedule::normalize_schedule_strategy;
use crate::plugins::custom_channels;
use crate::plugins::installer;
use crate::plugins::store;
use crate::settings::proxy_pool::{normalize_proxy_selection, ProxySelection};
use crate::plugins::test_runs::{self, ListTestRunsFilter};
use crate::plugins::types::{
    PluginPagePolicyPatch, PluginSettings, HOST_IDLE_SLEEP_MINUTES_MAX, HOST_IDLE_SLEEP_MINUTES_MIN,
    READER_IDLE_TIMEOUT_SECS_MAX, READER_IDLE_TIMEOUT_SECS_MIN, READER_JOB_TIMEOUT_SECS_MAX,
    READER_JOB_TIMEOUT_SECS_MIN, READER_MAX_FILE_SIZE_MB_MAX, READER_MAX_FILE_SIZE_MB_MIN,
};
use crate::plugins::{commands as plugin_commands, PluginManagerState};

/// Read-only collection routes that would otherwise parse as a plugin id
/// (`GET /v1/plugins/tools` vs `GET /v1/plugins/<id>`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CollectionRoute {
    Tools,
    Actions,
    Panels,
    Hooks,
}

/// `GET /v1/plugins/{tools,actions,panels,hooks}` are collection routes.
/// `providers`, `accounts`, `logs`, `middleware`, `settings`, `pages`, `bun`
/// and `host` keep their own arms below; everything else at depth 2 is a
/// plugin id.
fn collection_route(method: &Method, segments: &[String]) -> Option<CollectionRoute> {
    if method != &Method::GET || segments.len() != 2 {
        return None;
    }
    match segments.get(1).map(String::as_str) {
        Some("tools") => Some(CollectionRoute::Tools),
        Some("actions") => Some(CollectionRoute::Actions),
        Some("panels") => Some(CollectionRoute::Panels),
        Some("hooks") => Some(CollectionRoute::Hooks),
        _ => None,
    }
}

/// `POST /v1/plugins/tools/sync-mcp` exactly; no extra path segments.
fn is_tools_sync_route(method: &Method, segments: &[String]) -> bool {
    method == &Method::POST
        && segments.len() == 3
        && segments.get(1).map(String::as_str) == Some("tools")
        && segments.get(2).map(String::as_str) == Some("sync-mcp")
}

/// `PUT /v1/plugins/order` exactly; no extra path segments.
fn is_reorder_route(method: &Method, segments: &[String]) -> bool {
    method == &Method::PUT
        && segments.len() == 2
        && segments.get(1).map(String::as_str) == Some("order")
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: Value,
) -> ApiResult<Value> {
    // Reserved namespaces (`personas`, `persona-settings`, `model-routes`,
    // `model-router`, `custom-channels`, `readers`, `tasks`, `api-keys`,
    // `checkin`, `search`, `rate-limits`) must be dispatched before every
    // plugin `:id` arm; otherwise `GET /v1/plugins/api-keys` would be read as a
    // plugin id.
    if super::routes_plugins_personas::is_persona_route(segments) {
        return super::routes_plugins_personas::dispatch(context, method, segments, &body).await;
    }
    if super::routes_plugins_routing::is_routing_route(segments) {
        return super::routes_plugins_routing::dispatch(context, method, segments, query, &body)
            .await;
    }
    if super::routes_plugins_readers::is_reader_route(segments) {
        return super::routes_plugins_readers::dispatch(context, method, segments, query, &body)
            .await;
    }
    if super::routes_plugins_tasks::is_task_route(segments) {
        return super::routes_plugins_tasks::dispatch(context, method, segments, query, &body)
            .await;
    }
    if super::routes_plugins_api_keys::is_api_key_route(segments) {
        return super::routes_plugins_api_keys::dispatch(context, method, segments, query, &body)
            .await;
    }
    if super::routes_plugins_checkin::is_checkin_route(segments) {
        return super::routes_plugins_checkin::dispatch(context, method, segments, query, &body)
            .await;
    }
    if super::routes_plugins_search::is_search_route(segments) {
        return super::routes_plugins_search::dispatch(context, method, segments, &body).await;
    }
    if super::routes_plugins_rate_limits::is_rate_limit_route(segments) {
        return super::routes_plugins_rate_limits::dispatch(context, method, segments, &body).await;
    }
    // `channel-sort` / `page-sort` are fixed collection routes: they must be
    // intercepted before the plugin `:id` arms so `DELETE` is a 405 instead of
    // falling into the uninstall branch.
    if let Some(route) = sort_route(segments) {
        if method != &Method::PUT {
            return Err(sort_route_method_error(method, segments));
        }
        return match route {
            PluginSortRoute::Channel => set_channel_sort(context, &body).await,
            PluginSortRoute::Page => set_page_sort(context, &body).await,
        };
    }
    if let Some(route) = collection_route(method, segments) {
        return list_collection(context, route).await;
    }
    let tail = segments.get(1).map(String::as_str).unwrap_or_default();
    match (method, tail) {
        (&Method::GET, "") => {
            let records = plugin_commands::plugins_list_installed(manager_state(context))
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(records)?))
        }
        (&Method::POST, "install") => install(context, body).await,
        (&Method::POST, "reload") => reload(context, body).await,
        (&Method::POST, "update") if segments.len() == 2 => update(context, &body).await,
        (&Method::POST, "tools") if is_tools_sync_route(method, segments) => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.tools.sync_mcp",
                "Sync plugin tools MCP server into MCP manager",
                None,
                false,
            )
            .await?;
            let server_id = plugin_commands::plugins_sync_tools_mcp_server(
                context.app.clone(),
                manager_state(context),
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(json!({ "mcpServerId": server_id })))
        }
        (&Method::GET, "test-runs") if segments.len() == 2 => list_test_runs(context, query),
        // `test-runs` is a reserved read-only namespace. Without this arm a
        // `DELETE /v1/plugins/test-runs` would fall through to the generic
        // plugin `:id` uninstall flow and raise an approval prompt.
        (_, "test-runs") if segments.len() == 2 => Err(ApiError::not_found(
            "Unknown plugin route '/plugins/test-runs' (only GET is supported)",
        )),
        (&Method::GET, "market") if is_market_collection_route(segments) => {
            list_market_listings(context, query).await
        }
        // `market` is a reserved read-only namespace. Without this arm a
        // `DELETE /v1/plugins/market` would fall through to the generic plugin
        // `:id` uninstall flow and raise an approval prompt.
        (_, "market") if is_market_collection_route(segments) => {
            Err(market_route_method_error())
        }
        (&Method::GET, "providers") if is_provider_listing(segments) => {
            let listing = plugin_commands::plugins_list_providers(manager_state(context))
                .await
                .map_err(ApiError::from)?;
            Ok(provider_listing_response(listing))
        }
        // Global refresh route: `aitoolbox plugin refresh-models` posts here.
        (&Method::POST, "providers")
            if segments.get(2).map(String::as_str) == Some("refresh-models") =>
        {
            refresh_models(context, None).await
        }
        (&Method::GET, "accounts") => {
            let accounts = plugin_commands::plugins_list_accounts(manager_state(context))
                .await
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(accounts)?))
        }
        (&Method::PUT, "accounts") if is_accounts_action_route(segments, "proxy") => {
            set_account_proxy(context, &body).await
        }
        (&Method::PUT, "accounts") if is_accounts_action_route(segments, "enabled") => {
            set_account_enabled(context, &body).await
        }
        (&Method::GET, "logs") => {
            let limit = query
                .get("limit")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(200)
                .min(2_000);
            let logs = plugin_commands::plugins_runtime_logs(manager_state(context), Some(limit))
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(logs)?))
        }
        (&Method::DELETE, "logs") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.logs.clear",
                "Clear the plugin runtime log buffer",
                None,
                false,
            )
            .await?;
            plugin_commands::plugins_clear_runtime_logs(manager_state(context))
                .map_err(ApiError::from)?;
            Ok(json!({"ok": true}))
        }
        (&Method::GET, "middleware") => {
            let states = plugin_commands::plugins_middleware_states(manager_state(context))
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(states)?))
        }
        (&Method::GET, "settings") => {
            let settings = plugin_commands::plugins_get_settings(manager_state(context))
                .map_err(ApiError::from)?;
            plugin_settings_response(settings)
        }
        (&Method::PUT, "settings") => save_settings(context, &body).await,
        (&Method::PUT, "order") if is_reorder_route(method, segments) => {
            reorder(context, body).await
        }
        (&Method::GET, "pages") => {
            let pages = plugin_commands::plugins_list_pages(manager_state(context))
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(pages)?))
        }
        (&Method::GET, "bun") => {
            let status = plugin_commands::plugins_bun_status(manager_state(context))
                .await
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        (&Method::POST, "bun") if segments.get(2).map(String::as_str) == Some("ensure") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.bun.ensure",
                "Download or verify the managed Bun runtime",
                None,
                false,
            )
            .await?;
            let status = plugin_commands::plugins_bun_ensure(manager_state(context))
                .await
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        // A probe only runs `bun --version` on the given path; nothing is
        // written, so it stays L0 like other read-only routes.
        (&Method::POST, "bun") if segments.get(2).map(String::as_str) == Some("probe") => {
            let path = body_string(&body, "path")?;
            let probe = plugin_commands::plugins_bun_probe_path(manager_state(context), path)
                .await
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(probe)?))
        }
        (&Method::GET, "host") => {
            let status = plugin_commands::plugins_host_status(manager_state(context))
                .await
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        (&Method::POST, "host") if segments.get(2).map(String::as_str) == Some("restart") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.host.restart",
                "Restart the plugin Bun host",
                None,
                false,
            )
            .await?;
            let status = plugin_commands::plugins_host_restart(manager_state(context))
                .await
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(status)?))
        }
        _ => dispatch_nested(context, method, segments, query, body).await,
    }
}

/// `GET /v1/plugins/test-runs` — read-only JSONL test traces.
fn list_test_runs(context: &ServerContext, query: &HashMap<String, String>) -> ApiResult<Value> {
    let success = match query.get("success").map(|value| value.trim()) {
        None | Some("") => None,
        Some("true") | Some("1") => Some(true),
        Some("false") | Some("0") => Some(false),
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "success must be true or false, got '{other}'"
            )))
        }
    };
    let limit = query
        .get("limit")
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| ApiError::bad_request("limit must be a positive integer"))
        })
        .transpose()?;
    let filter = ListTestRunsFilter {
        kind: query.get("kind").cloned(),
        target: query.get("target").cloned(),
        model: query.get("model").cloned(),
        success,
        limit,
    };
    let runs = test_runs::plugins_list_test_runs(manager_state(context), Some(filter))
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(runs)?))
}

fn is_market_collection_route(segments: &[String]) -> bool {
    segments.len() == 2
        && segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("market")
}

fn market_route_method_error() -> ApiError {
    ApiError::not_found("Unknown plugin route '/plugins/market' (only GET is supported)")
}

const MARKET_LISTINGS_QUERY_PARAMS: [&str; 3] = ["marketId", "search", "kind"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MarketListingsQuery {
    market_id: Option<String>,
    search: Option<String>,
    kind: Option<String>,
}

/// `GET /v1/plugins/market` — read-only merged market listings, including the
/// official built-in plugins. Reuses the desktop command so filtering, npm
/// metadata enrichment and built-in injection stay in one place.
async fn list_market_listings(
    context: &ServerContext,
    query: &HashMap<String, String>,
) -> ApiResult<Value> {
    let filter = parse_market_listings_query(query)?;
    market_listings_payload(manager_state(context), filter).await
}

async fn market_listings_payload(
    manager: crate::host::State<'_, PluginManagerState>,
    filter: MarketListingsQuery,
) -> ApiResult<Value> {
    let listings = plugin_commands::plugins_market_listings(
        manager,
        filter.search,
        filter.kind,
        filter.market_id,
        Some(false),
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(json!({ "listings": listings })))
}

fn parse_market_listings_query(query: &HashMap<String, String>) -> ApiResult<MarketListingsQuery> {
    for key in query.keys() {
        if !MARKET_LISTINGS_QUERY_PARAMS.contains(&key.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown market query parameter '{key}'; only marketId, search and kind are accepted"
            )));
        }
    }
    Ok(MarketListingsQuery {
        market_id: optional_market_query_param(query, "marketId")?,
        search: optional_market_query_param(query, "search")?,
        kind: optional_market_query_param(query, "kind")?,
    })
}

fn optional_market_query_param(
    query: &HashMap<String, String>,
    key: &str,
) -> ApiResult<Option<String>> {
    match query.get(key) {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request(format!(
                    "'{key}' must not be empty"
                )));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

/// Read-only plugin diagnostics. Each route calls the Tauri command the
/// desktop page uses; no listing logic lives here.
async fn list_collection(context: &ServerContext, route: CollectionRoute) -> ApiResult<Value> {
    match route {
        CollectionRoute::Tools => {
            let summary =
                plugin_commands::plugins_list_tools(context.app.clone(), manager_state(context))
                    .await
                    .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(summary)?))
        }
        CollectionRoute::Actions => {
            let actions = plugin_commands::plugins_list_actions(manager_state(context))
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(actions)?))
        }
        CollectionRoute::Panels => {
            let panels = plugin_commands::plugins_list_panels(manager_state(context))
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(panels)?))
        }
        CollectionRoute::Hooks => {
            let states = plugin_commands::plugins_gateway_hook_states(manager_state(context))
                .await
                .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(states)?))
        }
    }
}

async fn dispatch_nested(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: Value,
) -> ApiResult<Value> {
    let tail = segments.get(1).map(String::as_str).unwrap_or_default();
    let second = segments.get(2).map(String::as_str).unwrap_or_default();
    let third = segments.get(3).map(String::as_str).unwrap_or_default();

    match (method, tail, second, third) {
        // /plugins/providers/:provider/options
        (&Method::GET, "providers", provider, "options") => {
            let options = store::list_provider_options(manager_state(context).db())
                .map_err(ApiError::from)?
                .into_iter()
                .find(|option| option.provider_id == provider)
                .map(|option| option.options)
                .unwrap_or_else(|| json!({}));
            Ok(redacted(json!({
                "provider": provider,
                "options": options,
            })))
        }
        (&Method::PUT, "providers", provider, "options") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.provider.options",
                format!("Update plugin provider options for '{provider}'"),
                Some(provider.to_string()),
                false,
            )
            .await?;
            let options = body
                .get("options")
                .cloned()
                .ok_or_else(|| ApiError::bad_request("'options' is required"))?;
            let saved = plugin_commands::plugins_set_provider_option(
                manager_state(context),
                provider.to_string(),
                options,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(saved)?))
        }
        // /plugins/providers/:provider/auto-checkin
        (&Method::PUT, "providers", provider, "auto-checkin") => {
            let enabled = required_bool(&body, "enabled")?;
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.provider.auto_checkin",
                format!("Set plugin provider '{provider}' auto check-in to {enabled}"),
                Some(provider.to_string()),
                false,
            )
            .await?;
            let saved = plugin_commands::plugins_set_provider_auto_checkin(
                manager_state(context),
                provider.to_string(),
                enabled,
            )
            .map_err(ApiError::from)?;
            Ok(json!({ "provider": provider, "autoCheckin": saved }))
        }
        // /plugins/providers/:provider/tags
        (&Method::PUT, "providers", provider, "tags") => {
            let tags = required_provider_tags(&body)?;
            crate::plugins::types::normalize_channel_tags(&tags)
                .map_err(ApiError::bad_request)?;
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.provider.tags",
                format!("Set plugin provider '{provider}' tags"),
                Some(provider.to_string()),
                false,
            )
            .await?;
            let saved = plugin_commands::plugins_set_provider_tags(
                manager_state(context),
                provider.to_string(),
                tags,
            )
            .map_err(ApiError::from)?;
            Ok(json!({ "provider": provider, "tags": saved }))
        }
        // /plugins/providers/:provider/account-strategy
        (&Method::PUT, "providers", provider, "account-strategy")
            if is_provider_action_route(segments, "account-strategy") =>
        {
            set_provider_account_strategy(context, provider, &body).await
        }
        // /plugins/providers/:provider/proxy
        (&Method::PUT, "providers", provider, "proxy")
            if is_provider_action_route(segments, "proxy") =>
        {
            set_provider_proxy(context, provider, &body).await
        }
        // /plugins/providers/:provider/overrides
        (&Method::PUT, "providers", provider, "overrides")
            if is_provider_action_route(segments, "overrides") =>
        {
            set_provider_overrides(context, provider, &body).await
        }
        // /plugins/providers/:provider/transform-options
        (&Method::PUT, "providers", provider, "transform-options")
            if is_provider_action_route(segments, "transform-options") =>
        {
            set_provider_transform_options(context, provider, &body).await
        }
        // /plugins/providers/:provider/accounts/order
        (&Method::PUT, "providers", provider, "accounts")
            if is_provider_accounts_order_route(segments) =>
        {
            reorder_provider_accounts(context, provider, &body).await
        }
        // /plugins/providers/:provider/refresh-models
        (&Method::POST, "providers", provider, "refresh-models") => {
            refresh_models(context, Some(provider)).await
        }
        // /plugins/providers/:provider/link-cli
        (&Method::POST, "providers", provider, "link-cli") => {
            // Parse and validate before asking the user: an approval summary
            // built from the path alone can be spoofed by a body that names a
            // different provider than the URL.
            let input: crate::plugins::cli_integration::AddPluginProviderToCliInput =
                serde_json::from_value(body).map_err(|error| {
                    ApiError::bad_request(format!("Invalid link-cli payload: {error}"))
                })?;
            validate_link_cli(provider, &input)?;
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.provider.link_cli",
                format!(
                    "Add plugin provider '{}' from '{}' to '{}'",
                    input.provider_id, input.plugin_spec, input.cli_key
                ),
                Some(provider.to_string()),
                false,
            )
            .await?;
            let result = crate::plugins::cli_integration::plugins_add_provider_to_cli(
                context.app.clone(),
                context.app.state::<crate::db::SqliteDbState>(),
                manager_state(context),
                context
                    .app
                    .state::<crate::coding::proxy_gateway::ProxyGatewayState>(),
                input,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(result)?))
        }
        // /plugins/accounts/check|usage|checkin
        (&Method::POST, "accounts", "check", "") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.account.check",
                "Check plugin account status",
                body.get("provider")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                false,
            )
            .await?;
            account_call(context, body, AccountCall::Check).await
        }
        (&Method::POST, "accounts", "usage", "") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.account.usage",
                "Fetch plugin account usage",
                body.get("provider")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                false,
            )
            .await?;
            account_call(context, body, AccountCall::Usage).await
        }
        (&Method::POST, "accounts", "checkin", "") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.account.checkin",
                "Run a plugin account check-in",
                body.get("provider")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                false,
            )
            .await?;
            account_call(context, body, AccountCall::Checkin).await
        }
        // /plugins/:id/enable|disable|options
        (&Method::POST, id, "enable", "") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.enable",
                format!("Enable plugin '{id}'"),
                Some(id.to_string()),
                false,
            )
            .await?;
            let record = plugin_commands::plugins_set_enabled(
                context.app.clone(),
                manager_state(context),
                id.to_string(),
                true,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(record)?))
        }
        (&Method::POST, id, "disable", "") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.disable",
                format!("Disable plugin '{id}'"),
                Some(id.to_string()),
                false,
            )
            .await?;
            let record = plugin_commands::plugins_set_enabled(
                context.app.clone(),
                manager_state(context),
                id.to_string(),
                false,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(record)?))
        }
        (&Method::GET, id, "options", "") => {
            let manager = manager_state(context);
            let record = store::get_installed_plugin(manager.db(), id)
                .map_err(ApiError::from)?
                .ok_or_else(|| ApiError::not_found(format!("Plugin '{id}' is not installed")))?;
            Ok(redacted(record.options))
        }
        (&Method::PUT, id, "options", "") => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.options",
                format!("Update plugin options for '{id}'"),
                Some(id.to_string()),
                false,
            )
            .await?;
            let options = body
                .get("options")
                .cloned()
                .ok_or_else(|| ApiError::bad_request("'options' is required"))?;
            let record = plugin_commands::plugins_set_options(
                manager_state(context),
                context.app.clone(),
                id.to_string(),
                options,
            )
            .await
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(record)?))
        }
        (&Method::GET, id, "page-policy", "") => get_page_policy(context, id),
        (&Method::PUT, id, "page-policy", "") => save_page_policy(context, id, &body).await,
        (_, _id, "page-policy", "") if is_page_policy_path(segments) => {
            Err(page_policy_method_error(method, segments))
        }
        // /plugins/:id
        (&Method::GET, id, "", "") => {
            let manager = manager_state(context);
            let record = store::get_installed_plugin(manager.db(), id)
                .map_err(ApiError::from)?
                .ok_or_else(|| ApiError::not_found(format!("Plugin '{id}' is not installed")))?;
            Ok(redacted(serde_json::to_value(record)?))
        }
        (&Method::DELETE, id, "", "") => {
            approve_write(
                context,
                RiskLevel::L2,
                "plugin.uninstall",
                format!("Uninstall plugin '{id}'"),
                Some(id.to_string()),
                false,
            )
            .await?;
            let purge_data = purge_data_requested(query, &body);
            plugin_commands::plugins_uninstall(
                context.app.clone(),
                manager_state(context),
                id.to_string(),
                Some(purge_data),
            )
            .await
            .map_err(ApiError::from)?;
            Ok(json!({"ok": true, "id": id, "purgeData": purge_data}))
        }
        _ => Err(ApiError::not_found(format!(
            "Unknown plugin route '/{}'",
            segments.join("/")
        ))),
    }
}

/// Read one plugin's page CSP / sandbox policy view.
fn get_page_policy(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let manager = manager_state(context);
    store::get_installed_plugin(manager.db(), id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Plugin '{id}' is not installed")))?;
    let view = plugin_commands::plugins_get_page_policy(manager, id.to_string())
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(view)?))
}

fn is_page_policy_path(segments: &[String]) -> bool {
    segments.len() == 3 && segments.get(2).map(String::as_str) == Some("page-policy")
}

fn page_policy_method_error(method: &Method, segments: &[String]) -> ApiError {
    ApiError::new(
        405,
        "method_not_allowed",
        format!(
            "Method {method} is not allowed on '/{}'",
            segments.join("/")
        ),
    )
}

fn parse_page_policy_patch(body: &Value) -> ApiResult<PluginPagePolicyPatch> {
    let object = require_object(body)?;
    reject_unknown_fields(
        object,
        &["allowExternalCsp", "allowSameOrigin"],
        "plugin page policy",
    )?;
    let allow_external_csp = match object.get("allowExternalCsp") {
        None => None,
        Some(value) => Some(
            value
                .as_bool()
                .ok_or_else(|| ApiError::bad_request("'allowExternalCsp' must be a boolean"))?,
        ),
    };
    let allow_same_origin = match object.get("allowSameOrigin") {
        None => None,
        Some(value) => Some(
            value
                .as_bool()
                .ok_or_else(|| ApiError::bad_request("'allowSameOrigin' must be a boolean"))?,
        ),
    };
    if allow_external_csp.is_none() && allow_same_origin.is_none() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'allowExternalCsp' or 'allowSameOrigin'",
        ));
    }
    Ok(PluginPagePolicyPatch {
        allow_external_csp,
        allow_same_origin,
    })
}

async fn save_page_policy(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let patch = parse_page_policy_patch(body)?;
    let manager = manager_state(context);
    store::get_installed_plugin(manager.db(), id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Plugin '{id}' is not installed")))?;
    let (isolated_origin, isolated_origin_reason) = manager.page_server().is_isolated_origin();
    if patch.allow_same_origin == Some(true) && !isolated_origin {
        return Err(ApiError::bad_request(
            isolated_origin_reason.unwrap_or_else(|| {
                "Same-origin plugin pages require an isolated plugin origin".to_string()
            }),
        ));
    }
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.page_policy.save",
        format!("Update page policy for plugin '{id}'"),
        Some(id.to_string()),
        false,
    )
    .await?;
    let view = plugin_commands::plugins_save_page_policy(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
        patch,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(view)?))
}

/// Partial update: read the stored settings first so a form that only knows
/// one field (the CLI's `plugin settings`) cannot clear the others. The front
/// end's settings form always sends the full object, so both styles work.
async fn save_settings(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let mut settings =
        plugin_commands::plugins_get_settings(manager_state(context)).map_err(ApiError::from)?;
    if !apply_settings_patch(&mut settings, body)? {
        return Err(ApiError::bad_request(
            "Provide at least one of 'bunManualPath', 'npmRegistry', 'followAppProxy', 'providerAutoCheckin', 'autoUpdateEnabled', 'autoUpdateIntervalHours', 'readerRuntimes', 'readerMaxFileSizeMb', 'readerJobTimeoutSecs', 'readerIdleTimeoutSecs', 'hostIdleSleepEnabled' or 'hostIdleSleepMinutes'",
        ));
    }
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.settings",
        "Update the global plugin settings",
        None,
        false,
    )
    .await?;
    // The timestamp is backend-owned. store::save_plugin_settings also
    // preserves the DB value; clearing here documents that the control plane
    // never accepts a caller-supplied check time.
    settings.last_auto_update_check_at = None;
    let saved = plugin_commands::plugins_save_settings(manager_state(context), settings)
        .map_err(ApiError::from)?;
    plugin_settings_response(saved)
}

/// Response boundary for a provider listing (`GET /v1/plugins/providers` and
/// `refresh_models`): mask credential-shaped `headerOverrides` rows on every
/// provider row before the generic redaction pass.
fn provider_listing_response(mut listing: Value) -> Value {
    if let Some(rows) = listing.as_array_mut() {
        for row in rows {
            if let Some(header_overrides) = row.get_mut("headerOverrides") {
                mask_secret_header_overrides(header_overrides);
            }
        }
    }
    redacted(listing)
}

/// Response boundary for `PluginSettings` (`GET`/`PUT /v1/plugins/settings`):
/// mask credential-shaped values inside the per-provider
/// `providerHeaderOverrides` map before the generic redaction pass.
fn plugin_settings_response(settings: PluginSettings) -> ApiResult<Value> {
    let mut value = serde_json::to_value(settings)?;
    if let Some(map) = value
        .get_mut("providerHeaderOverrides")
        .and_then(Value::as_object_mut)
    {
        for header_overrides in map.values_mut() {
            mask_secret_header_overrides(header_overrides);
        }
    }
    Ok(redacted(value))
}

/// Overlays the supplied camelCase fields onto `settings`; returns whether the
/// body actually carried any of them. Unknown keys are ignored so a newer CLI
/// that sends an extra field still succeeds against an older app.
fn apply_settings_patch(settings: &mut PluginSettings, body: &Value) -> ApiResult<bool> {
    let body = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    let mut changed = false;
    if let Some(value) = body.get("bunManualPath") {
        settings.bun_manual_path = value
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'bunManualPath' must be a string"))?
            .to_string();
        changed = true;
    }
    if let Some(value) = body.get("npmRegistry") {
        settings.npm_registry = value
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'npmRegistry' must be a string"))?
            .to_string();
        changed = true;
    }
    if let Some(value) = body.get("followAppProxy") {
        settings.follow_app_proxy = value
            .as_bool()
            .ok_or_else(|| ApiError::bad_request("'followAppProxy' must be a boolean"))?;
        changed = true;
    }
    if let Some(value) = body.get("autoUpdateEnabled") {
        settings.auto_update_enabled = value
            .as_bool()
            .ok_or_else(|| ApiError::bad_request("'autoUpdateEnabled' must be a boolean"))?;
        changed = true;
    }
    if let Some(value) = body.get("autoUpdateIntervalHours") {
        let hours = value.as_u64().ok_or_else(|| {
            ApiError::bad_request("'autoUpdateIntervalHours' must be a non-negative integer")
        })?;
        if hours > u32::MAX as u64 {
            return Err(ApiError::bad_request(
                "'autoUpdateIntervalHours' is too large",
            ));
        }
        // store::save_plugin_settings clamps to 1..=720.
        settings.auto_update_interval_hours = hours as u32;
        changed = true;
    }
    if let Some(value) = body.get("providerAutoCheckin") {
        settings.provider_auto_checkin = serde_json::from_value(value.clone()).map_err(|_| {
            ApiError::bad_request("'providerAutoCheckin' must be an object of providerId -> bool")
        })?;
        changed = true;
    }
    if let Some(value) = body.get("readerRuntimes") {
        apply_reader_runtimes_patch(&mut settings.reader_runtimes, value)?;
        changed = true;
    }
    // Reader limits are validated strictly instead of being silently clamped:
    // an agent that passes a typo or an unsupported value must see a 400, not
    // a saved setting that differs from its request.
    if let Some(value) = body.get("readerMaxFileSizeMb") {
        let mb = value.as_u64().ok_or_else(|| {
            ApiError::bad_request("'readerMaxFileSizeMb' must be a non-negative integer")
        })?;
        if mb != 0 && !(READER_MAX_FILE_SIZE_MB_MIN..=READER_MAX_FILE_SIZE_MB_MAX).contains(&mb) {
            return Err(ApiError::bad_request(format!(
                "'readerMaxFileSizeMb' must be 0 (unlimited) or between {READER_MAX_FILE_SIZE_MB_MIN} and {READER_MAX_FILE_SIZE_MB_MAX}"
            )));
        }
        settings.reader_max_file_size_mb = mb;
        changed = true;
    }
    if let Some(value) = body.get("readerJobTimeoutSecs") {
        let secs = value.as_u64().ok_or_else(|| {
            ApiError::bad_request("'readerJobTimeoutSecs' must be a non-negative integer")
        })?;
        if secs != 0 && !(READER_JOB_TIMEOUT_SECS_MIN..=READER_JOB_TIMEOUT_SECS_MAX).contains(&secs)
        {
            return Err(ApiError::bad_request(format!(
                "'readerJobTimeoutSecs' must be 0 (unlimited) or between {READER_JOB_TIMEOUT_SECS_MIN} and {READER_JOB_TIMEOUT_SECS_MAX}"
            )));
        }
        settings.reader_job_timeout_secs = secs;
        changed = true;
    }
    if let Some(value) = body.get("readerIdleTimeoutSecs") {
        let secs = value.as_u64().ok_or_else(|| {
            ApiError::bad_request("'readerIdleTimeoutSecs' must be a non-negative integer")
        })?;
        if !(READER_IDLE_TIMEOUT_SECS_MIN..=READER_IDLE_TIMEOUT_SECS_MAX).contains(&secs) {
            return Err(ApiError::bad_request(format!(
                "'readerIdleTimeoutSecs' must be between {READER_IDLE_TIMEOUT_SECS_MIN} and {READER_IDLE_TIMEOUT_SECS_MAX}"
            )));
        }
        settings.reader_idle_timeout_secs = secs;
        changed = true;
    }
    if let Some(value) = body.get("hostIdleSleepEnabled") {
        settings.host_idle_sleep_enabled = value
            .as_bool()
            .ok_or_else(|| ApiError::bad_request("'hostIdleSleepEnabled' must be a boolean"))?;
        changed = true;
    }
    if let Some(value) = body.get("hostIdleSleepMinutes") {
        let minutes = value.as_u64().ok_or_else(|| {
            ApiError::bad_request("'hostIdleSleepMinutes' must be a non-negative integer")
        })?;
        if !(HOST_IDLE_SLEEP_MINUTES_MIN..=HOST_IDLE_SLEEP_MINUTES_MAX).contains(&minutes) {
            return Err(ApiError::bad_request(format!(
                "'hostIdleSleepMinutes' must be between {HOST_IDLE_SLEEP_MINUTES_MIN} and {HOST_IDLE_SLEEP_MINUTES_MAX}"
            )));
        }
        settings.host_idle_sleep_minutes = minutes;
        changed = true;
    }
    Ok(changed)
}

/// Merge one `readerRuntimes` object into the stored map: a non-empty string
/// sets the executable path, while `null` or an empty string clears it. An
/// empty object is still an explicit patch (it changes nothing but counts as
/// a supplied field).
fn apply_reader_runtimes_patch(
    runtimes: &mut HashMap<String, String>,
    value: &Value,
) -> ApiResult<()> {
    let object = value.as_object().ok_or_else(|| {
        ApiError::bad_request("'readerRuntimes' must be an object of runtime -> path")
    })?;
    for (runtime, path) in object {
        if !matches!(runtime.as_str(), "node" | "bun" | "binary") {
            return Err(ApiError::bad_request(format!(
                "Unknown reader runtime '{runtime}'; expected 'node', 'bun' or 'binary'"
            )));
        }
        match path {
            Value::Null => {
                runtimes.remove(runtime);
            }
            Value::String(text) => {
                let text = text.trim();
                if text.is_empty() {
                    runtimes.remove(runtime);
                } else {
                    runtimes.insert(runtime.clone(), text.to_string());
                }
            }
            _ => {
                return Err(ApiError::bad_request(format!(
                    "'readerRuntimes.{runtime}' must be a string or null"
                )))
            }
        }
    }
    Ok(())
}

/// `GET /v1/plugins/providers` is a collection route. The guard keeps it from
/// swallowing `GET /providers/:provider/options` (and any future nested GET),
/// which must reach `dispatch_nested` and return that provider's data.
fn is_provider_listing(segments: &[String]) -> bool {
    segments.len() == 2
}

fn required_bool(body: &Value, key: &str) -> ApiResult<bool> {
    body.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' must be a boolean")))
}

fn required_provider_tags(body: &Value) -> ApiResult<Vec<String>> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    for key in object.keys() {
        if key != "tags" {
            return Err(ApiError::bad_request(format!(
                "Unknown field '{key}'; only 'tags' is accepted"
            )));
        }
    }
    let items = object
        .get("tags")
        .ok_or_else(|| ApiError::bad_request("'tags' is required"))?
        .as_array()
        .ok_or_else(|| ApiError::bad_request("'tags' must be an array of strings"))?;
    let mut tags = Vec::with_capacity(items.len());
    for item in items {
        let tag = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'tags' must be an array of strings"))?;
        tags.push(tag.to_string());
    }
    Ok(tags)
}

/// `aitoolbox plugin remove --purge-data` sends a query parameter; older callers
/// send a JSON body. Query wins when both are present.
fn purge_data_requested(query: &HashMap<String, String>, body: &Value) -> bool {
    query
        .get("purgeData")
        .map(|value| matches!(value.as_str(), "1" | "true" | "yes"))
        .or_else(|| body_bool(body, "purgeData"))
        .unwrap_or(false)
}

/// Validates the body before the approval summary is built: a summary from the
/// path alone could describe one provider while the body adds another.
fn validate_link_cli(
    provider: &str,
    input: &crate::plugins::cli_integration::AddPluginProviderToCliInput,
) -> ApiResult<()> {
    if input.provider_id.trim().is_empty() {
        return Err(ApiError::bad_request("'providerId' is required"));
    }
    if input.provider_id != provider {
        return Err(ApiError::bad_request(format!(
            "Path provider '{provider}' does not match body providerId '{}'",
            input.provider_id
        )));
    }
    if input.plugin_spec.trim().is_empty() {
        return Err(ApiError::bad_request("'pluginSpec' is required"));
    }
    if input.cli_key.trim().is_empty() {
        return Err(ApiError::bad_request("'cliKey' is required"));
    }
    Ok(())
}

/// `PUT /v1/plugins/order`: persist the user's middleware order and refresh the
/// runtimes. The store drops unknown/duplicate ids and keeps unlisted plugins
/// behind the listed ones, so the route only validates the payload shape.
async fn reorder(context: &ServerContext, body: Value) -> ApiResult<Value> {
    let plugin_ids = parse_plugin_order(&body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.reorder",
        "Reorder installed plugins and middleware execution order",
        None,
        false,
    )
    .await?;
    let records = plugin_commands::plugins_reorder_plugins(
        manager_state(context),
        context.app.clone(),
        plugin_ids,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(records)?))
}

/// `{ "pluginIds": ["id1", "id2", ...] }` with at least one non-empty string.
/// Duplicates and ids that are not installed are handled by the store, not here.
fn parse_plugin_order(body: &Value) -> ApiResult<Vec<String>> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    let ids = object
        .get("pluginIds")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_request("'pluginIds' must be a non-empty array of strings"))?;
    if ids.is_empty() {
        return Err(ApiError::bad_request(
            "'pluginIds' must be a non-empty array of strings",
        ));
    }
    let mut plugin_ids = Vec::with_capacity(ids.len());
    for id in ids {
        let id = id.as_str().ok_or_else(|| {
            ApiError::bad_request("'pluginIds' must be a non-empty array of strings")
        })?;
        if id.trim().is_empty() {
            return Err(ApiError::bad_request(
                "'pluginIds' entries must not be empty",
            ));
        }
        plugin_ids.push(id.to_string());
    }
    Ok(plugin_ids)
}

async fn refresh_models(context: &ServerContext, provider: Option<&str>) -> ApiResult<Value> {
    let summary = match provider {
        Some(provider) => format!("Refresh models for plugin provider '{provider}'"),
        None => "Refresh models for every plugin provider".to_string(),
    };
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.provider.refresh_models",
        summary,
        provider.map(str::to_string),
        false,
    )
    .await?;
    let listing = plugin_commands::plugins_refresh_provider_models(manager_state(context))
        .await
        .map_err(ApiError::from)?;
    Ok(provider_listing_response(listing))
}

async fn install(context: &ServerContext, body: Value) -> ApiResult<Value> {
    let spec = super::routes::body_string(&body, "spec")?;
    let market_id = body_optional_string(&body, "marketId");
    let source = installer::parse_source(&spec).map_err(ApiError::bad_request)?;
    let risk = match source {
        installer::PluginSource::Local { .. } => RiskLevel::L1,
        _ => RiskLevel::L2,
    };
    approve_write(
        context,
        risk,
        "plugin.install",
        format!("Install plugin from '{spec}'"),
        Some(spec.clone()),
        false,
    )
    .await?;
    let record = plugin_commands::plugins_install(
        context.app.clone(),
        manager_state(context),
        spec,
        market_id,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(record)?))
}

async fn reload(context: &ServerContext, body: Value) -> ApiResult<Value> {
    let id = body_optional_string(&body, "id");
    let local_reload = id
        .as_deref()
        .and_then(|id| {
            store::get_installed_plugin(manager_state(context).db(), id)
                .ok()
                .flatten()
        })
        .map(|record| record.source_type == "local")
        .unwrap_or(false);
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.reload",
        match &id {
            Some(id) => format!("Reload plugin '{id}' and its runtimes"),
            None => "Reload all plugins and runtimes".to_string(),
        },
        id.clone(),
        local_reload,
    )
    .await?;
    let records = crate::plugins::commands::reload_plugins(
        &manager_state(context).inner().clone(),
        &context.app,
        id.as_deref(),
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(records)?))
}

/// `POST /v1/plugins/update`: L0 check-only, or L2 apply.
async fn update(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let (id, check_only) = parse_update_request(body)?;
    if let Some(id) = &id {
        ensure_plugin_exists(context, id)?;
    }

    if check_only {
        // L0: no approval and no persisted last-check timestamp.
        let manager = manager_state(context);
        let summary = plugin_commands::plugins_check_updates(manager, id, Some(false))
            .await
            .map_err(ApiError::from)?;
        return Ok(redacted(serde_json::to_value(summary)?));
    }

    let action_summary = match &id {
        Some(id) => format!("Update plugin '{id}' to its latest package"),
        None => "Update every installed plugin that has a newer npm or GitHub version".to_string(),
    };
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.update",
        action_summary,
        id.clone(),
        false,
    )
    .await?;
    // The approval can take a while; the plugin may have been removed meanwhile.
    if let Some(id) = &id {
        ensure_plugin_exists(context, id)?;
    }

    let manager = manager_state(context);
    let summary = plugin_commands::update_plugins(manager.inner(), &context.app, id.as_deref())
        .await
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(summary)?))
}

fn ensure_plugin_exists(context: &ServerContext, id: &str) -> ApiResult<()> {
    let installed =
        store::get_installed_plugin(manager_state(context).db(), id).map_err(ApiError::from)?;
    if installed.is_none() {
        return Err(ApiError::not_found(format!(
            "Plugin '{id}' is not installed"
        )));
    }
    Ok(())
}

fn parse_update_request(body: &Value) -> ApiResult<(Option<String>, bool)> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    let id = match object.get("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if !id.trim().is_empty() => Some(id.clone()),
        Some(Value::String(_)) => {
            return Err(ApiError::bad_request("'id' must not be empty"));
        }
        Some(_) => {
            return Err(ApiError::bad_request("'id' must be a string"));
        }
    };
    let check_only = match object.get("checkOnly") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(ApiError::bad_request("'checkOnly' must be a boolean"));
        }
    };
    Ok((id, check_only))
}

enum AccountCall {
    Check,
    Usage,
    Checkin,
}

async fn account_call(context: &ServerContext, body: Value, call: AccountCall) -> ApiResult<Value> {
    let provider = super::routes::body_string(&body, "provider")?;
    let account = body_optional_string(&body, "account");
    let proxy = body_optional_string(&body, "proxy");
    let state = manager_state(context);
    let value = match call {
        AccountCall::Check => {
            plugin_commands::plugins_account_check(state, provider, account, proxy)
                .await
                .map_err(ApiError::from)?
        }
        AccountCall::Usage => {
            plugin_commands::plugins_account_usage(state, provider, account, proxy)
                .await
                .map_err(ApiError::from)?
        }
        AccountCall::Checkin => {
            plugin_commands::plugins_account_checkin(state, provider, account, proxy)
                .await
                .map_err(ApiError::from)?
        }
    };
    Ok(redacted(value))
}

// ---- Provider / account / list-sort routes ---------------------------------

const LIST_SORT_FIELDS: [&str; 2] = ["sortMode", "order"];
const LIST_SORT_MODES: [&str; 4] = ["default", "custom", "name_asc", "name_desc"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PluginSortRoute {
    Channel,
    Page,
}

/// `PUT /v1/plugins/{channel-sort,page-sort}` exactly; multi-segment paths
/// fall through to the normal 404 handling.
fn sort_route(segments: &[String]) -> Option<PluginSortRoute> {
    if segments.len() != 2 {
        return None;
    }
    match segments.get(1).map(String::as_str) {
        Some("channel-sort") => Some(PluginSortRoute::Channel),
        Some("page-sort") => Some(PluginSortRoute::Page),
        _ => None,
    }
}

fn sort_route_method_error(method: &Method, segments: &[String]) -> ApiError {
    ApiError::new(
        405,
        "method_not_allowed",
        format!(
            "Method {method} is not allowed on '/{}'",
            segments.join("/")
        ),
    )
}

fn is_accounts_action_route(segments: &[String], action: &str) -> bool {
    segments.len() == 3
        && segments.get(1).map(String::as_str) == Some("accounts")
        && segments.get(2).map(String::as_str) == Some(action)
}

fn is_provider_action_route(segments: &[String], action: &str) -> bool {
    segments.len() == 4
        && segments.get(1).map(String::as_str) == Some("providers")
        && segments.get(3).map(String::as_str) == Some(action)
}

fn is_provider_accounts_order_route(segments: &[String]) -> bool {
    segments.len() == 5
        && segments.get(1).map(String::as_str) == Some("providers")
        && segments.get(3).map(String::as_str) == Some("accounts")
        && segments.get(4).map(String::as_str) == Some("order")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ListSortPatch {
    sort_mode: Option<String>,
    order: Option<Vec<String>>,
}

fn parse_list_sort_body(body: &Value) -> ApiResult<ListSortPatch> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &LIST_SORT_FIELDS, "list sort")?;
    let sort_mode = match object.get("sortMode") {
        None => None,
        Some(Value::String(raw)) => {
            let mode = raw.trim().to_ascii_lowercase();
            if !LIST_SORT_MODES.contains(&mode.as_str()) {
                return Err(ApiError::bad_request(format!(
                    "Invalid 'sortMode' value '{raw}': expected default, custom, name_asc or name_desc"
                )));
            }
            Some(mode)
        }
        Some(_) => return Err(ApiError::bad_request("'sortMode' must be a string")),
    };
    let order = match object.get("order") {
        None => None,
        Some(Value::Array(items)) => {
            let mut order = Vec::with_capacity(items.len());
            for item in items {
                let raw = item.as_str().ok_or_else(|| {
                    ApiError::bad_request("'order' entries must be non-empty strings")
                })?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(ApiError::bad_request("'order' entries must not be empty"));
                }
                order.push(trimmed.to_string());
            }
            Some(order)
        }
        Some(_) => return Err(ApiError::bad_request("'order' must be an array of strings")),
    };
    if sort_mode.is_none() && order.is_none() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'sortMode' or 'order'",
        ));
    }
    Ok(ListSortPatch { sort_mode, order })
}

async fn set_channel_sort(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let patch = parse_list_sort_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.channel_sort",
        "Update plugin channel list sort settings",
        None,
        false,
    )
    .await?;
    let saved = plugin_commands::plugins_set_channel_sort(
        manager_state(context),
        patch.sort_mode,
        patch.order,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

async fn set_page_sort(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let patch = parse_list_sort_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.page_sort",
        "Update plugin page list sort settings",
        None,
        false,
    )
    .await?;
    let saved = plugin_commands::plugins_set_page_sort(
        context.app.clone(),
        manager_state(context),
        patch.sort_mode,
        patch.order,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

fn parse_account_strategy_body(body: &Value) -> ApiResult<String> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &["strategy"], "account strategy")?;
    let raw = match object.get("strategy") {
        Some(Value::String(value)) => value,
        _ => return Err(ApiError::bad_request("'strategy' must be a string")),
    };
    normalize_schedule_strategy(raw).map_err(ApiError::bad_request)
}

async fn set_provider_account_strategy(
    context: &ServerContext,
    raw_provider: &str,
    body: &Value,
) -> ApiResult<Value> {
    let provider = require_path_id(raw_provider, "provider")?;
    let strategy = parse_account_strategy_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.provider.account_strategy",
        format!("Set plugin provider '{provider}' account scheduling strategy to '{strategy}'"),
        Some(provider.to_string()),
        false,
    )
    .await?;
    let saved = plugin_commands::plugins_set_provider_account_strategy(
        manager_state(context),
        provider.to_string(),
        strategy,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({ "provider": provider, "strategy": saved })))
}

/// Parse `{ mode, proxyId? }` shared by the provider and account proxy routes.
fn parse_proxy_selection_fields(
    object: &Map<String, Value>,
) -> ApiResult<Option<ProxySelection>> {
    let raw_mode = match object.get("mode") {
        Some(Value::String(value)) => value,
        _ => {
            return Err(ApiError::bad_request(
                "'mode' must be a string: inherit, system, direct or profile",
            ))
        }
    };
    let mode = raw_mode.trim().to_ascii_lowercase();
    if !matches!(mode.as_str(), "inherit" | "system" | "direct" | "profile") {
        return Err(ApiError::bad_request(format!(
            "Invalid proxy selection mode '{raw_mode}': expected inherit, system, direct or profile"
        )));
    }
    let proxy_id = match object.get("proxyId") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.trim().to_string()),
        Some(_) => return Err(ApiError::bad_request("'proxyId' must be a string or null")),
    };
    if mode == "profile" {
        if proxy_id.as_deref().map(str::is_empty).unwrap_or(true) {
            return Err(ApiError::bad_request(
                "Proxy selection mode 'profile' requires a non-empty 'proxyId'",
            ));
        }
    } else if proxy_id.as_deref().is_some_and(|id| !id.is_empty()) {
        return Err(ApiError::bad_request(format!(
            "'proxyId' is only allowed when 'mode' is 'profile', got '{mode}'"
        )));
    }
    let selection = ProxySelection {
        mode,
        proxy_id: proxy_id.filter(|id| !id.is_empty()),
    };
    normalize_proxy_selection(Some(selection)).map_err(ApiError::bad_request)
}

fn parse_provider_proxy_body(body: &Value) -> ApiResult<Option<ProxySelection>> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &["mode", "proxyId"], "proxy selection")?;
    parse_proxy_selection_fields(object)
}

async fn set_provider_proxy(
    context: &ServerContext,
    raw_provider: &str,
    body: &Value,
) -> ApiResult<Value> {
    let provider = require_path_id(raw_provider, "provider")?;
    let normalized = parse_provider_proxy_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.provider.proxy",
        format!("Update plugin provider '{provider}' proxy selection"),
        Some(provider.to_string()),
        false,
    )
    .await?;
    plugin_commands::plugins_set_provider_proxy(
        manager_state(context),
        provider.to_string(),
        normalized.clone(),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({ "provider": provider, "proxy": normalized })))
}

/// Parsed `PUT /v1/plugins/providers/:provider/overrides` body. `None` means
/// the field was omitted and the stored half must be preserved.
#[derive(Debug, Default)]
struct ProviderOverridesPatch {
    header_overrides: Option<Vec<CustomHeaderOverride>>,
    body_overrides: Option<Vec<CustomBodyOverride>>,
}

fn header_overrides_contain_redacted(value: &Value) -> bool {
    value.as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            row.get("value")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains(super::redact::REDACTED))
        })
    })
}

fn parse_provider_overrides_body(body: &Value) -> ApiResult<ProviderOverridesPatch> {
    let object = require_object(body)?;
    reject_unknown_fields(
        object,
        &["headerOverrides", "bodyOverrides"],
        "provider overrides",
    )?;
    let header_overrides = match object.get("headerOverrides") {
        None => None,
        Some(raw @ Value::Array(_)) => {
            if header_overrides_contain_redacted(raw) {
                return Err(ApiError::bad_request(
                    "Credential fields must not contain the redaction placeholder '***'; omit the field to keep the stored value",
                ));
            }
            let parsed: Vec<CustomHeaderOverride> =
                serde_json::from_value(raw.clone()).map_err(|error| {
                    ApiError::bad_request(format!("Invalid 'headerOverrides': {error}"))
                })?;
            Some(custom_channels::normalize_header_overrides(parsed))
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "'headerOverrides' must be an array of objects",
            ))
        }
    };
    let body_overrides = match object.get("bodyOverrides") {
        None => None,
        Some(raw @ Value::Array(_)) => {
            let parsed: Vec<CustomBodyOverride> =
                serde_json::from_value(raw.clone()).map_err(|error| {
                    ApiError::bad_request(format!("Invalid 'bodyOverrides': {error}"))
                })?;
            Some(
                custom_channels::normalize_body_overrides(parsed)
                    .map_err(ApiError::bad_request)?,
            )
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "'bodyOverrides' must be an array of objects",
            ))
        }
    };
    if header_overrides.is_none() && body_overrides.is_none() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'headerOverrides' or 'bodyOverrides'",
        ));
    }
    Ok(ProviderOverridesPatch {
        header_overrides,
        body_overrides,
    })
}

fn merge_provider_overrides_patch(
    db: &crate::db::SqliteDbState,
    provider: &str,
    patch: &ProviderOverridesPatch,
) -> ApiResult<(Vec<CustomHeaderOverride>, Vec<CustomBodyOverride>)> {
    let current = if patch.header_overrides.is_none() || patch.body_overrides.is_none() {
        Some(store::get_provider_request_overlays(db, provider).map_err(ApiError::from)?)
    } else {
        None
    };
    let header_overrides = patch
        .header_overrides
        .clone()
        .or_else(|| {
            current
                .as_ref()
                .map(|overlays| overlays.header_overrides.clone())
        })
        .unwrap_or_default();
    let body_overrides = patch
        .body_overrides
        .clone()
        .or_else(|| {
            current
                .as_ref()
                .map(|overlays| overlays.body_overrides.clone())
        })
        .unwrap_or_default();
    Ok((header_overrides, body_overrides))
}

async fn set_provider_overrides(
    context: &ServerContext,
    raw_provider: &str,
    body: &Value,
) -> ApiResult<Value> {
    let provider = require_path_id(raw_provider, "provider")?;
    let patch = parse_provider_overrides_body(body)?;
    // Trial merge only feeds the approval summary; nothing from this snapshot
    // is written back. The prompt can stay open for a while, so the stored
    // half must be re-read after approval to avoid rolling back a concurrent
    // edit to the other half.
    let (trial_headers, trial_body) =
        merge_provider_overrides_patch(manager_state(context).db(), provider, &patch)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.provider.overrides",
        format!(
            "Update plugin provider '{provider}' request overrides ({} header, {} body)",
            trial_headers.len(),
            trial_body.len()
        ),
        Some(provider.to_string()),
        false,
    )
    .await?;
    let (header_overrides, body_overrides) =
        merge_provider_overrides_patch(manager_state(context).db(), provider, &patch)?;
    let saved = plugin_commands::plugins_set_provider_overrides(
        manager_state(context),
        provider.to_string(),
        header_overrides,
        body_overrides,
    )
    .map_err(ApiError::from)?;
    let mut header_overrides = serde_json::to_value(&saved.header_overrides)?;
    mask_secret_header_overrides(&mut header_overrides);
    let body_overrides = serde_json::to_value(&saved.body_overrides)?;
    Ok(redacted(json!({
        "provider": provider,
        "headerOverrides": header_overrides,
        "bodyOverrides": body_overrides,
    })))
}

const PROVIDER_TRANSFORM_OPTION_FIELDS: &[&str] = &[
    "forceArrayInstructions",
    "forceArrayInputs",
    "forceArrayStop",
    "replaceDeveloperRoleWithSystem",
    "reasoningEffortMapping",
];

fn parse_provider_transform_options_body(body: &Value) -> ApiResult<CustomTransformOptions> {
    let object = require_object(body)?;
    reject_unknown_fields(
        object,
        PROVIDER_TRANSFORM_OPTION_FIELDS,
        "transform options",
    )?;
    if let Some(Value::Array(rows)) = object.get("reasoningEffortMapping") {
        for row in rows {
            let row_object = row.as_object().ok_or_else(|| {
                ApiError::bad_request("'reasoningEffortMapping' entries must be objects")
            })?;
            for key in row_object.keys() {
                if key != "from" && key != "to" {
                    return Err(ApiError::bad_request(format!(
                        "Unknown reasoning effort mapping field '{key}'; only 'from' and 'to' are accepted"
                    )));
                }
            }
        }
    }
    let parsed: CustomTransformOptions = serde_json::from_value(body.clone())
        .map_err(|error| ApiError::bad_request(format!("Invalid transform options: {error}")))?;
    custom_channels::normalize_transform_options(parsed).map_err(ApiError::bad_request)
}

async fn set_provider_transform_options(
    context: &ServerContext,
    raw_provider: &str,
    body: &Value,
) -> ApiResult<Value> {
    let provider = require_path_id(raw_provider, "provider")?;
    let normalized = parse_provider_transform_options_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.provider.transform_options",
        format!("Update plugin provider '{provider}' request transform options"),
        Some(provider.to_string()),
        false,
    )
    .await?;
    let saved = plugin_commands::plugins_set_provider_transform_options(
        manager_state(context),
        provider.to_string(),
        normalized,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({
        "provider": provider,
        "transformOptions": saved,
    })))
}

fn parse_account_proxy_body(
    body: &Value,
) -> ApiResult<(String, String, Option<ProxySelection>)> {
    let object = require_object(body)?;
    reject_unknown_fields(
        object,
        &["provider", "account", "mode", "proxyId"],
        "account proxy",
    )?;
    let provider = required_trimmed_string(object, "provider")?;
    let account = required_trimmed_string(object, "account")?;
    let normalized = parse_proxy_selection_fields(object)?;
    Ok((provider, account, normalized))
}

async fn set_account_proxy(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let (provider, account, normalized) = parse_account_proxy_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.account.proxy",
        format!("Update plugin account '{provider} / {account}' proxy selection"),
        Some(provider.clone()),
        false,
    )
    .await?;
    plugin_commands::plugins_set_account_proxy(
        manager_state(context),
        provider.clone(),
        account.clone(),
        normalized.clone(),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({
        "provider": provider,
        "account": account,
        "proxy": normalized,
    })))
}

fn parse_account_order_body(body: &Value) -> ApiResult<(String, Vec<String>)> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &["pluginId", "accountKeys"], "account order")?;
    let plugin_id = required_trimmed_string(object, "pluginId")?;
    let items = match object.get("accountKeys") {
        Some(Value::Array(items)) => items,
        _ => {
            return Err(ApiError::bad_request(
                "'accountKeys' must be a non-empty array of strings",
            ))
        }
    };
    if items.is_empty() {
        return Err(ApiError::bad_request(
            "'accountKeys' must be a non-empty array of strings",
        ));
    }
    let mut account_keys = Vec::with_capacity(items.len());
    for item in items {
        let raw = item.as_str().ok_or_else(|| {
            ApiError::bad_request("'accountKeys' entries must be non-empty strings")
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ApiError::bad_request(
                "'accountKeys' entries must not be empty",
            ));
        }
        account_keys.push(trimmed.to_string());
    }
    Ok((plugin_id, account_keys))
}

async fn reorder_provider_accounts(
    context: &ServerContext,
    raw_provider: &str,
    body: &Value,
) -> ApiResult<Value> {
    let provider = require_path_id(raw_provider, "provider")?;
    let (plugin_id, account_keys) = parse_account_order_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.account.reorder",
        format!("Reorder accounts for plugin provider '{provider}'"),
        Some(provider.to_string()),
        false,
    )
    .await?;
    let accounts = plugin_commands::plugins_reorder_accounts(
        manager_state(context),
        provider.to_string(),
        plugin_id,
        account_keys,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(accounts)?))
}

#[derive(Debug)]
struct AccountEnabledPatch {
    account: String,
    plugin_id: String,
    enabled: bool,
    provider: Option<String>,
    display_name: Option<String>,
}

fn parse_account_enabled_body(body: &Value) -> ApiResult<AccountEnabledPatch> {
    let object = require_object(body)?;
    reject_unknown_fields(
        object,
        &["account", "pluginId", "enabled", "provider", "displayName"],
        "account enabled",
    )?;
    let account = required_trimmed_string(object, "account")?;
    let plugin_id = required_trimmed_string(object, "pluginId")?;
    let enabled = match object.get("enabled") {
        Some(Value::Bool(value)) => *value,
        _ => return Err(ApiError::bad_request("'enabled' must be a boolean")),
    };
    let provider = optional_nullable_string(object, "provider")?;
    let display_name = optional_nullable_string(object, "displayName")?;
    Ok(AccountEnabledPatch {
        account,
        plugin_id,
        enabled,
        provider,
        display_name,
    })
}

async fn set_account_enabled(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let patch = parse_account_enabled_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.account.enabled",
        format!(
            "{} plugin account '{}'",
            if patch.enabled { "Enable" } else { "Disable" },
            patch.account
        ),
        Some(patch.account.clone()),
        false,
    )
    .await?;
    let record = plugin_commands::plugins_account_set_enabled(
        manager_state(context),
        patch.account,
        patch.plugin_id,
        patch.provider,
        patch.display_name,
        patch.enabled,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(record)?))
}

fn require_path_id<'a>(raw: &'a str, label: &str) -> ApiResult<&'a str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!(
            "'{label}' must not be empty"
        )));
    }
    Ok(trimmed)
}

fn require_object(body: &Value) -> ApiResult<&Map<String, Value>> {
    body.as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))
}

fn required_trimmed_string(object: &Map<String, Value>, key: &str) -> ApiResult<String> {
    match object.get(key) {
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Err(ApiError::bad_request(format!(
                    "'{key}' must not be empty"
                )))
            } else {
                Ok(trimmed.to_string())
            }
        }
        Some(_) => Err(ApiError::bad_request(format!(
            "'{key}' must be a non-empty string"
        ))),
        None => Err(ApiError::bad_request(format!("'{key}' is required"))),
    }
}

fn optional_nullable_string(object: &Map<String, Value>, key: &str) -> ApiResult<Option<String>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(ApiError::bad_request(format!(
            "'{key}' must be a string or null"
        ))),
    }
}

fn manager_state(context: &ServerContext) -> crate::host::State<'_, PluginManagerState> {
    context.app.state::<PluginManagerState>()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "desktop")]
    use crate::db::SqliteDbState;
    use crate::plugins::cli_integration::AddPluginProviderToCliInput;
    use crate::plugins::gateway_bridge::PluginAccountStrategy;
    #[cfg(feature = "desktop")]
    use crate::plugins::PluginManager;

    fn link_input(provider_id: &str, plugin_spec: &str) -> AddPluginProviderToCliInput {
        AddPluginProviderToCliInput {
            cli_key: "codex".to_string(),
            plugin_spec: plugin_spec.to_string(),
            provider_id: provider_id.to_string(),
            display_name: Some("Demo".to_string()),
            account_strategy: PluginAccountStrategy::default(),
            account_key: None,
            model_ids: Vec::new(),
            api_key_id: None,
        }
    }

    #[test]
    fn purge_data_accepts_query_or_body_and_query_wins() {
        let mut query = HashMap::new();
        assert!(!purge_data_requested(&query, &json!({})));
        assert!(purge_data_requested(&query, &json!({"purgeData": true})));

        query.insert("purgeData".to_string(), "1".to_string());
        assert!(purge_data_requested(&query, &json!({"purgeData": false})));

        // An explicit false in the query beats a true body.
        query.insert("purgeData".to_string(), "false".to_string());
        assert!(!purge_data_requested(&query, &json!({"purgeData": true})));
    }

    #[test]
    fn settings_patch_only_touches_the_supplied_fields() {
        let mut settings = PluginSettings {
            bun_manual_path: "/opt/bun".to_string(),
            npm_registry: "https://registry.npmjs.org".to_string(),
            follow_app_proxy: true,
            provider_auto_checkin: HashMap::from([("demo".to_string(), true)]),
            ..PluginSettings::default()
        };

        let changed = apply_settings_patch(
            &mut settings,
            &json!({
                "npmRegistry": "https://registry.npmmirror.com",
                "followAppProxy": false,
            }),
        )
        .unwrap();
        assert!(changed);
        assert_eq!(settings.bun_manual_path, "/opt/bun");
        assert_eq!(settings.npm_registry, "https://registry.npmmirror.com");
        assert!(!settings.follow_app_proxy);
        // The provider-level map was not in the body and must survive.
        assert_eq!(settings.provider_auto_checkin.get("demo"), Some(&true));

        let changed = apply_settings_patch(
            &mut settings,
            &json!({"providerAutoCheckin": {"other": false}}),
        )
        .unwrap();
        assert!(changed);
        assert_eq!(settings.provider_auto_checkin.get("other"), Some(&false));
        assert_eq!(settings.provider_auto_checkin.len(), 1);

        let changed = apply_settings_patch(
            &mut settings,
            &json!({
                "autoUpdateEnabled": false,
                "autoUpdateIntervalHours": 12,
            }),
        )
        .unwrap();
        assert!(changed);
        assert!(!settings.auto_update_enabled);
        assert_eq!(settings.auto_update_interval_hours, 12);

        let changed = apply_settings_patch(&mut settings, &json!({"autoUpdateEnabled": true}))
            .unwrap();
        assert!(changed);
        assert!(settings.auto_update_enabled);
    }

    #[test]
    fn settings_patch_rejects_an_empty_or_mistyped_body() {
        let mut settings = PluginSettings::default();
        assert!(!apply_settings_patch(&mut settings, &json!({})).unwrap());
        assert!(!apply_settings_patch(&mut settings, &json!({"unknown": 1})).unwrap());

        for body in [
            json!({"followAppProxy": "yes"}),
            json!({"autoUpdateEnabled": "yes"}),
            json!({"autoUpdateIntervalHours": -1}),
            json!({"autoUpdateIntervalHours": 1.5}),
            json!({"autoUpdateIntervalHours": u64::MAX}),
            json!({"providerAutoCheckin": []}),
            json!({"readerRuntimes": []}),
            json!({"readerRuntimes": "node"}),
            json!({"readerRuntimes": {"deno": "/usr/bin/deno"}}),
            json!({"readerRuntimes": {"node": 1}}),
            json!({"readerRuntimes": {"node": true}}),
        ] {
            let error = apply_settings_patch(&mut settings, &body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn settings_patch_merges_reader_runtimes_and_clears_with_null_or_empty() {
        let mut settings = PluginSettings {
            reader_runtimes: HashMap::from([
                ("node".to_string(), "/usr/bin/node".to_string()),
                ("bun".to_string(), "/usr/bin/bun".to_string()),
                ("binary".to_string(), "/usr/local/bin/tool".to_string()),
            ]),
            ..PluginSettings::default()
        };

        let changed = apply_settings_patch(
            &mut settings,
            &json!({
                "readerRuntimes": {
                    "node": " C:\\Program Files\\nodejs\\node.exe ",
                    "bun": null,
                },
            }),
        )
        .unwrap();
        assert!(changed);
        assert_eq!(
            settings.reader_runtimes.get("node").map(String::as_str),
            Some("C:\\Program Files\\nodejs\\node.exe")
        );
        assert!(!settings.reader_runtimes.contains_key("bun"));
        // A runtime missing from the patch keeps its stored value.
        assert_eq!(
            settings.reader_runtimes.get("binary").map(String::as_str),
            Some("/usr/local/bin/tool")
        );

        // An empty string clears exactly like null.
        apply_settings_patch(&mut settings, &json!({"readerRuntimes": {"node": ""}})).unwrap();
        assert!(!settings.reader_runtimes.contains_key("node"));
        assert!(settings.reader_runtimes.contains_key("binary"));

        // An empty object is an explicit patch even though it changes nothing.
        assert!(apply_settings_patch(&mut settings, &json!({"readerRuntimes": {}})).unwrap());
        assert!(settings.reader_runtimes.contains_key("binary"));
    }

    #[test]
    fn settings_wire_shape_matches_the_cli_camel_case_fields() {
        let value = serde_json::to_value(PluginSettings::default()).unwrap();
        for key in [
            "bunManualPath",
            "npmRegistry",
            "followAppProxy",
            "providerAutoCheckin",
            "readerRuntimes",
            "readerMaxFileSizeMb",
            "readerJobTimeoutSecs",
            "readerIdleTimeoutSecs",
            "hostIdleSleepEnabled",
            "hostIdleSleepMinutes",
            "autoUpdateEnabled",
            "autoUpdateIntervalHours",
            "lastAutoUpdateCheckAt",
        ] {
            assert!(value.get(key).is_some(), "missing {key} in {value}");
        }
    }

    #[test]
    fn settings_patch_validates_reader_limits_strictly() {
        let mut settings = PluginSettings::default();

        let changed = apply_settings_patch(
            &mut settings,
            &json!({
                "readerMaxFileSizeMb": 0,
                "readerJobTimeoutSecs": 60,
                "readerIdleTimeoutSecs": 600,
            }),
        )
        .unwrap();
        assert!(changed);
        assert_eq!(settings.reader_max_file_size_mb, 0);
        assert_eq!(settings.reader_job_timeout_secs, 60);
        assert_eq!(settings.reader_idle_timeout_secs, 600);

        let changed = apply_settings_patch(
            &mut settings,
            &json!({
                "readerMaxFileSizeMb": 512,
                "readerJobTimeoutSecs": 0,
                "readerIdleTimeoutSecs": 10,
            }),
        )
        .unwrap();
        assert!(changed);
        assert_eq!(settings.reader_max_file_size_mb, 512);
        assert_eq!(settings.reader_job_timeout_secs, 0);
        assert_eq!(settings.reader_idle_timeout_secs, 10);

        // Out-of-range values, zero for the idle guard, and wrong types must
        // fail before any approval popup instead of being silently clamped.
        for body in [
            json!({"readerMaxFileSizeMb": 5}),
            json!({"readerMaxFileSizeMb": 5000}),
            json!({"readerMaxFileSizeMb": -1}),
            json!({"readerMaxFileSizeMb": 1.5}),
            json!({"readerMaxFileSizeMb": "256"}),
            json!({"readerJobTimeoutSecs": 10}),
            json!({"readerJobTimeoutSecs": 9000}),
            json!({"readerJobTimeoutSecs": -1}),
            json!({"readerJobTimeoutSecs": true}),
            json!({"readerIdleTimeoutSecs": 0}),
            json!({"readerIdleTimeoutSecs": 9}),
            json!({"readerIdleTimeoutSecs": 601}),
            json!({"readerIdleTimeoutSecs": null}),
        ] {
            let error = apply_settings_patch(&mut settings, &body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn settings_patch_maps_host_idle_sleep_fields() {
        let mut settings = PluginSettings::default();

        let changed = apply_settings_patch(
            &mut settings,
            &json!({
                "hostIdleSleepEnabled": true,
                "hostIdleSleepMinutes": 15,
            }),
        )
        .unwrap();
        assert!(changed);
        assert!(settings.host_idle_sleep_enabled);
        assert_eq!(settings.host_idle_sleep_minutes, 15);

        // A patch that only toggles the switch keeps the stored minutes.
        let changed =
            apply_settings_patch(&mut settings, &json!({"hostIdleSleepEnabled": false}))
                .unwrap();
        assert!(changed);
        assert!(!settings.host_idle_sleep_enabled);
        assert_eq!(settings.host_idle_sleep_minutes, 15);
    }

    #[test]
    fn settings_patch_validates_host_idle_sleep_minutes_strictly() {
        let mut settings = PluginSettings::default();

        for body in [
            json!({"hostIdleSleepEnabled": "yes"}),
            json!({"hostIdleSleepEnabled": 1}),
            json!({"hostIdleSleepEnabled": null}),
            json!({"hostIdleSleepMinutes": 0}),
            json!({"hostIdleSleepMinutes": 1441}),
            json!({"hostIdleSleepMinutes": -1}),
            json!({"hostIdleSleepMinutes": 1.5}),
            json!({"hostIdleSleepMinutes": "10"}),
            json!({"hostIdleSleepMinutes": null}),
        ] {
            let error = apply_settings_patch(&mut settings, &body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }

        // Both ends of the documented range pass.
        assert!(apply_settings_patch(&mut settings, &json!({"hostIdleSleepMinutes": 1})).unwrap());
        assert!(
            apply_settings_patch(&mut settings, &json!({"hostIdleSleepMinutes": 1440})).unwrap()
        );
        assert_eq!(settings.host_idle_sleep_minutes, 1440);
    }

    #[test]
    fn update_request_parsing_is_strict() {
        assert_eq!(parse_update_request(&json!({})).unwrap(), (None, false));
        assert_eq!(
            parse_update_request(&json!({"id": null, "checkOnly": null})).unwrap(),
            (None, false)
        );
        assert_eq!(
            parse_update_request(&json!({"id": "demo", "checkOnly": true})).unwrap(),
            (Some("demo".to_string()), true)
        );

        for body in [
            json!({"id": ""}),
            json!({"id": "   "}),
            json!({"id": 42}),
            json!({"checkOnly": "true"}),
            json!({"checkOnly": 1}),
        ] {
            let error = parse_update_request(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }

        let error = parse_update_request(&json!([])).unwrap_err();
        assert_eq!(error.status, 400);
    }

    #[test]
    fn provider_listing_does_not_swallow_nested_provider_routes() {
        let segments = |parts: &[&str]| {
            parts
                .iter()
                .map(|part| part.to_string())
                .collect::<Vec<_>>()
        };
        assert!(is_provider_listing(&segments(&["plugins", "providers"])));
        assert!(!is_provider_listing(&segments(&[
            "plugins",
            "providers",
            "demo",
            "options"
        ])));
        assert!(!is_provider_listing(&segments(&[
            "plugins",
            "providers",
            "demo",
            "auto-checkin"
        ])));
    }

    #[test]
    fn auto_checkin_body_must_carry_a_boolean() {
        assert!(required_bool(&json!({"enabled": true}), "enabled").unwrap());
        assert!(!required_bool(&json!({"enabled": false}), "enabled").unwrap());
        assert_eq!(
            required_bool(&json!({}), "enabled").unwrap_err().status,
            400
        );
        assert_eq!(
            required_bool(&json!({"enabled": "true"}), "enabled")
                .unwrap_err()
                .status,
            400
        );
    }

    #[test]
    fn provider_tags_body_is_strict_and_validated_before_approval() {
        assert_eq!(
            required_provider_tags(&json!({"tags": [" vip ", "fast"]})).unwrap(),
            vec![" vip ".to_string(), "fast".to_string()]
        );
        assert_eq!(
            crate::plugins::types::normalize_channel_tags(
                &required_provider_tags(&json!({"tags": [" vip ", "fast", "vip"]})).unwrap()
            )
            .unwrap(),
            vec!["vip".to_string(), "fast".to_string()]
        );
        assert_eq!(
            required_provider_tags(&json!({"tags": []})).unwrap(),
            Vec::<String>::new()
        );
        for body in [
            json!({}),
            json!([]),
            json!({"tags": null}),
            json!({"tags": "vip"}),
            json!({"tags": ["vip", 1]}),
            json!({"tags": ["vip"], "extra": true}),
        ] {
            let error = required_provider_tags(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
        let too_long = "x".repeat(crate::plugins::types::MAX_CHANNEL_TAG_CHARS + 1);
        let error = crate::plugins::types::normalize_channel_tags(&[too_long]).unwrap_err();
        assert!(error.contains("maximum"), "{error}");
        let too_many: Vec<String> = (0..=crate::plugins::types::MAX_CHANNEL_TAGS)
            .map(|index| format!("tag-{index}"))
            .collect();
        let error = crate::plugins::types::normalize_channel_tags(&too_many).unwrap_err();
        assert!(error.contains("Too many"), "{error}");
    }

    #[test]
    fn link_cli_requires_matching_provider_and_a_plugin_spec() {
        assert!(validate_link_cli("demo", &link_input("demo", "@acme/plugin")).is_ok());

        let mismatch = validate_link_cli("demo", &link_input("other", "@acme/plugin")).unwrap_err();
        assert_eq!(mismatch.status, 400);

        let empty_spec = validate_link_cli("demo", &link_input("demo", "   ")).unwrap_err();
        assert_eq!(empty_spec.status, 400);

        let mut missing_cli = link_input("demo", "@acme/plugin");
        missing_cli.cli_key = String::new();
        assert_eq!(
            validate_link_cli("demo", &missing_cli).unwrap_err().status,
            400
        );
    }

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn page_policy_patch_is_strict_and_requires_at_least_one_flag() {
        let patch = parse_page_policy_patch(&json!({
            "allowExternalCsp": true,
            "allowSameOrigin": false,
        }))
        .unwrap();
        assert_eq!(patch.allow_external_csp, Some(true));
        assert_eq!(patch.allow_same_origin, Some(false));

        let only_external =
            parse_page_policy_patch(&json!({ "allowExternalCsp": false })).unwrap();
        assert_eq!(only_external.allow_external_csp, Some(false));
        assert_eq!(only_external.allow_same_origin, None);

        let only_same = parse_page_policy_patch(&json!({ "allowSameOrigin": true })).unwrap();
        assert_eq!(only_same.allow_external_csp, None);
        assert_eq!(only_same.allow_same_origin, Some(true));

        for body in [
            json!([]),
            json!({}),
            json!({ "extra": true }),
            json!({ "allowExternalCsp": "yes" }),
            json!({ "allowSameOrigin": 1 }),
            json!({ "allowExternalCsp": null }),
            json!({ "allowExternalCsp": true, "extra": true }),
        ] {
            let error = parse_page_policy_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn page_policy_route_is_exact_and_rejects_other_methods_with_405() {
        let path = segments(&["plugins", "demo", "page-policy"]);
        assert!(is_page_policy_path(&path));
        for method in [Method::POST, Method::PATCH, Method::DELETE] {
            let error = page_policy_method_error(&method, &path);
            assert_eq!(error.status, 405);
            assert_eq!(error.code, "method_not_allowed");
        }

        // Extra segments and shallower paths are not the page-policy route.
        for parts in [
            vec!["plugins", "demo", "page-policy", "extra"],
            vec!["plugins", "page-policy"],
            vec!["plugins", "demo"],
        ] {
            assert!(!is_page_policy_path(&segments(&parts)), "{parts:?}");
        }
    }

    #[test]
    fn plugin_collection_routes_are_not_plugin_ids() {
        for (tail, expected) in [
            ("tools", CollectionRoute::Tools),
            ("actions", CollectionRoute::Actions),
            ("panels", CollectionRoute::Panels),
            ("hooks", CollectionRoute::Hooks),
        ] {
            assert_eq!(
                collection_route(&Method::GET, &segments(&["plugins", tail])),
                Some(expected),
                "GET /v1/plugins/{tail}"
            );
            // The same name at another depth stays a plugin-id lookup.
            assert_eq!(
                collection_route(&Method::GET, &segments(&["plugins", tail, "extra"])),
                None,
                "GET /v1/plugins/{tail}/extra"
            );
            assert_eq!(
                collection_route(&Method::POST, &segments(&["plugins", tail])),
                None,
                "POST /v1/plugins/{tail}"
            );
        }

        for tail in [
            "providers",
            "accounts",
            "settings",
            "test-runs",
            "market",
            "readers",
            "demo",
        ] {
            assert_eq!(
                collection_route(&Method::GET, &segments(&["plugins", tail])),
                None,
                "GET /v1/plugins/{tail} keeps its own arm"
            );
        }
    }

    #[test]
    fn tools_sync_response_keeps_the_server_id_after_redaction() {
        // The route wraps its response in `redacted(...)`; the server id is
        // not a credential and must survive the boundary unchanged.
        let value = redacted(json!({ "mcpServerId": "server-1" }));
        assert_eq!(value["mcpServerId"], "server-1");
    }

    #[test]
    fn tools_sync_route_is_exact() {
        assert!(is_tools_sync_route(
            &Method::POST,
            &segments(&["plugins", "tools", "sync-mcp"])
        ));
        assert!(!is_tools_sync_route(
            &Method::GET,
            &segments(&["plugins", "tools", "sync-mcp"])
        ));
        assert!(!is_tools_sync_route(
            &Method::POST,
            &segments(&["plugins", "tools"])
        ));
        assert!(!is_tools_sync_route(
            &Method::POST,
            &segments(&["plugins", "tools", "sync-mcp", "extra"])
        ));
        assert!(!is_tools_sync_route(
            &Method::POST,
            &segments(&["plugins", "other", "sync-mcp"])
        ));
    }

    #[test]
    fn reorder_route_is_exact() {
        assert!(is_reorder_route(
            &Method::PUT,
            &segments(&["plugins", "order"])
        ));
        for (method, parts) in [
            (Method::POST, vec!["plugins", "order"]),
            (Method::GET, vec!["plugins", "order"]),
            (Method::PUT, vec!["plugins"]),
            (Method::PUT, vec!["plugins", "order", "extra"]),
            (Method::PUT, vec!["plugins", "settings"]),
        ] {
            assert!(
                !is_reorder_route(&method, &segments(&parts)),
                "{method} /{}",
                parts.join("/")
            );
        }
    }

    #[test]
    fn routing_namespaces_are_dispatched_before_plugin_ids() {
        for parts in [
            vec!["plugins", "model-routes"],
            vec!["plugins", "model-routes", "route-1", "enable"],
            vec!["plugins", "model-router", "settings"],
            vec!["plugins", "model-router", "sticky"],
            vec!["plugins", "model-router", "sticky", "rebind"],
            vec!["plugins", "model-router", "sticky", "delete"],
            vec!["plugins", "model-router", "sticky", "clear"],
            vec!["plugins", "custom-channels"],
            vec!["plugins", "custom-channels", "custom-1", "test"],
        ] {
            let segments = segments(&parts);
            assert!(
                crate::control_api::routes_plugins_routing::is_routing_route(&segments),
                "/{} must be a reserved routing path",
                parts.join("/")
            );
            assert_eq!(
                collection_route(&Method::GET, &segments),
                None,
                "/{} must not be a read-only collection route",
                parts.join("/")
            );
        }

        // An actual plugin id keeps flowing through the generic arms.
        let plugin = segments(&["plugins", "demo"]);
        assert!(!crate::control_api::routes_plugins_routing::is_routing_route(&plugin));
        assert_eq!(collection_route(&Method::GET, &plugin), None);
    }

    #[test]
    fn api_key_namespace_is_dispatched_before_plugin_ids() {
        for parts in [
            vec!["plugins", "api-keys"],
            vec!["plugins", "api-keys", "auth"],
            vec!["plugins", "api-keys", "key-1"],
            vec!["plugins", "api-keys", "key-1", "usage"],
        ] {
            let segments = segments(&parts);
            assert!(
                crate::control_api::routes_plugins_api_keys::is_api_key_route(&segments),
                "/{} must be a reserved api-keys path",
                parts.join("/")
            );
            assert_eq!(
                collection_route(&Method::GET, &segments),
                None,
                "/{} must not be a plugin collection route",
                parts.join("/")
            );
        }

        // An actual plugin id keeps flowing through the generic arms.
        let plugin = segments(&["plugins", "api-key-tools"]);
        assert!(!crate::control_api::routes_plugins_api_keys::is_api_key_route(&plugin));
        assert_eq!(collection_route(&Method::GET, &plugin), None);
    }

    #[test]
    fn checkin_namespace_is_dispatched_before_plugin_ids() {
        for parts in [
            vec!["plugins", "checkin"],
            vec!["plugins", "checkin", "enabled"],
            vec!["plugins", "checkin", "plans"],
            vec!["plugins", "checkin", "plans", "plan-1"],
            vec!["plugins", "checkin", "plans", "plan-1", "enabled"],
            vec!["plugins", "checkin", "plans", "plan-1", "run"],
            vec!["plugins", "checkin", "retry"],
            vec!["plugins", "checkin", "runs"],
        ] {
            let segments = segments(&parts);
            assert!(
                crate::control_api::routes_plugins_checkin::is_checkin_route(&segments),
                "/{} must be a reserved checkin path",
                parts.join("/")
            );
            assert_eq!(
                collection_route(&Method::GET, &segments),
                None,
                "/{} must not be a plugin collection route",
                parts.join("/")
            );
        }

        // An actual plugin id keeps flowing through the generic arms.
        let plugin = segments(&["plugins", "checkin-tools"]);
        assert!(!crate::control_api::routes_plugins_checkin::is_checkin_route(&plugin));
        assert_eq!(collection_route(&Method::GET, &plugin), None);
    }

    #[test]
    fn market_query_parsing_is_strict_and_trims_values() {
        let query = |entries: &[(&str, &str)]| {
            entries
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<HashMap<String, String>>()
        };

        assert_eq!(
            parse_market_listings_query(&query(&[])).unwrap(),
            MarketListingsQuery::default()
        );
        assert_eq!(
            parse_market_listings_query(&query(&[
                ("marketId", " magpie-community "),
                ("search", " newapi "),
                ("kind", " extension "),
            ]))
            .unwrap(),
            MarketListingsQuery {
                market_id: Some("magpie-community".to_string()),
                search: Some("newapi".to_string()),
                kind: Some("extension".to_string()),
            }
        );

        for (bad_query, needle) in [
            (
                query(&[("unknown", "x")]),
                "Unknown market query parameter 'unknown'",
            ),
            (query(&[("marketId", "  ")]), "'marketId' must not be empty"),
            (query(&[("search", "")]), "'search' must not be empty"),
            (query(&[("kind", "  ")]), "'kind' must not be empty"),
        ] {
            let error = parse_market_listings_query(&bad_query).unwrap_err();
            assert_eq!(error.status, 400, "{}", error.message);
            assert!(error.message.contains(needle), "{}", error.message);
        }
    }

    #[test]
    fn plugin_market_route_is_reserved_and_rejects_non_get_methods() {
        assert!(is_market_collection_route(&segments(&[
            "plugins", "market"
        ])));
        for parts in [
            vec!["plugins", "market", "extra"],
            vec!["plugins", "marketplace"],
            vec!["plugins"],
            vec!["other", "market"],
        ] {
            assert!(!is_market_collection_route(&segments(&parts)), "{parts:?}");
        }

        // The dispatch arm returns this 404 before `dispatch_nested`, so a
        // `DELETE /v1/plugins/market` never reaches the `:id` uninstall flow
        // or raises an approval prompt.
        let error = market_route_method_error();
        assert_eq!(error.status, 404);
        assert_eq!(error.code, "not_found");
        assert!(error.message.contains("only GET is supported"));
    }

    #[cfg(feature = "desktop")]
    fn disable_market_sources(db: &SqliteDbState) {
        for mut source in store::list_market_sources(db).unwrap() {
            source.enabled = false;
            store::upsert_market_source(db, &source).unwrap();
        }
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn plugin_market_listings_include_builtin_plugins_and_apply_filters() {
        let (_dir, db, manager) = test_plugin_app();
        disable_market_sources(&db);
        let app = tauri::test::mock_app();
        app.manage(manager);

        let payload = market_listings_payload(
            app.state::<PluginManagerState>(),
            parse_market_listings_query(&HashMap::new()).unwrap(),
        )
        .await
        .unwrap();
        let listings = payload["listings"].as_array().expect("listings array");
        assert!(listings
            .iter()
            .any(|listing| listing["package"] == "builtin:search-x"));
        assert!(listings
            .iter()
            .any(|listing| listing["package"] == "builtin:newapi-checkin"));

        let search_x = listings
            .iter()
            .find(|listing| listing["package"] == "builtin:search-x")
            .expect("builtin:search-x listing");
        let expected = crate::plugins::builtin_plugins::find_builtin_plugin("search-x").unwrap();
        // Response-boundary redaction must keep the data-URL icon and normal
        // summary text intact.
        assert_eq!(search_x["icon"], expected.icon_data_url());
        assert_eq!(search_x["summary"]["zh"], expected.summary_zh);
        assert_eq!(search_x["summary"]["en"], expected.summary_en);
        assert_eq!(search_x["kind"], "provider");
        assert_eq!(search_x["latestVersion"], expected.version);

        let searched = market_listings_payload(
            app.state::<PluginManagerState>(),
            parse_market_listings_query(&HashMap::from([(
                "search".to_string(),
                "newapi".to_string(),
            )]))
            .unwrap(),
        )
        .await
        .unwrap();
        let searched = searched["listings"].as_array().unwrap();
        assert!(searched
            .iter()
            .any(|listing| listing["package"] == "builtin:newapi-checkin"));
        assert!(!searched
            .iter()
            .any(|listing| listing["package"] == "builtin:search-x"));

        let extensions = market_listings_payload(
            app.state::<PluginManagerState>(),
            parse_market_listings_query(&HashMap::from([(
                "kind".to_string(),
                "extension".to_string(),
            )]))
            .unwrap(),
        )
        .await
        .unwrap();
        let extensions = extensions["listings"].as_array().unwrap();
        assert!(extensions
            .iter()
            .any(|listing| listing["package"] == "builtin:newapi-checkin"));
        assert!(extensions
            .iter()
            .all(|listing| listing["kind"] == "extension"));
    }

    #[test]
    fn reorder_body_requires_a_non_empty_string_array() {
        assert_eq!(
            parse_plugin_order(&json!({"pluginIds": ["b", "a"]})).unwrap(),
            vec!["b".to_string(), "a".to_string()]
        );
        assert_eq!(
            parse_plugin_order(&json!({"pluginIds": ["a"], "extra": true})).unwrap(),
            vec!["a".to_string()]
        );

        for body in [
            json!([]),
            json!({}),
            json!({"pluginIds": null}),
            json!({"pluginIds": "demo"}),
            json!({"pluginIds": []}),
            json!({"pluginIds": ["demo", 42]}),
            json!({"pluginIds": [""]}),
            json!({"pluginIds": ["   "]}),
        ] {
            let error = parse_plugin_order(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    // ---- Provider / account / list-sort routes -----------------------------

    #[cfg(feature = "desktop")]
    fn test_plugin_app() -> (tempfile::TempDir, SqliteDbState, PluginManagerState) {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().join("app-data"));
        (dir, db, manager)
    }

    #[test]
    fn account_strategy_body_accepts_documented_strategies_only() {
        for raw in [
            "sticky",
            "RANDOM",
            " round_robin ",
            "round_robin_on_success",
            "priority",
            "fixed",
        ] {
            let parsed = parse_account_strategy_body(&json!({ "strategy": raw })).unwrap();
            assert!(
                crate::plugins::credential_schedule::SCHEDULE_STRATEGIES
                    .contains(&parsed.as_str()),
                "{raw} -> {parsed}"
            );
        }
        assert_eq!(
            parse_account_strategy_body(&json!({ "strategy": " Sticky " })).unwrap(),
            "sticky"
        );

        for body in [
            json!([]),
            json!({}),
            json!({ "strategy": 1 }),
            json!({ "strategy": null }),
            json!({ "strategy": "random-ish" }),
            json!({ "strategy": "sticky", "extra": true }),
            json!({ "extra": true }),
        ] {
            let error = parse_account_strategy_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn provider_account_strategy_command_persists_the_canonical_value() {
        let (_dir, db, manager) = test_plugin_app();
        let app = tauri::test::mock_app();
        app.manage(manager);

        let strategy = parse_account_strategy_body(&json!({ "strategy": " Priority " })).unwrap();
        let saved = plugin_commands::plugins_set_provider_account_strategy(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            strategy,
        )
        .unwrap();
        assert_eq!(saved, "priority");
        assert_eq!(
            store::get_plugin_settings(&db)
                .unwrap()
                .provider_account_strategy
                .get("demo")
                .map(String::as_str),
            Some("priority")
        );
        let value = redacted(json!({ "provider": "demo", "strategy": saved }));
        assert_eq!(value["provider"], "demo");
        assert_eq!(value["strategy"], "priority");
    }

    #[test]
    fn proxy_selection_bodies_are_validated_and_normalized() {
        assert_eq!(
            parse_provider_proxy_body(&json!({"mode": " Profile ", "proxyId": " p1 "})).unwrap(),
            Some(ProxySelection {
                mode: "profile".to_string(),
                proxy_id: Some("p1".to_string()),
            })
        );
        assert_eq!(
            parse_provider_proxy_body(&json!({"mode": " INHERIT "})).unwrap(),
            None
        );
        assert_eq!(
            parse_provider_proxy_body(&json!({"mode": "system", "proxyId": null})).unwrap(),
            Some(ProxySelection::system())
        );
        assert_eq!(
            parse_provider_proxy_body(&json!({"mode": "direct", "proxyId": " "})).unwrap(),
            Some(ProxySelection::direct())
        );

        for body in [
            json!([]),
            json!({}),
            json!({"mode": 1}),
            json!({"mode": null}),
            json!({"mode": "bogus"}),
            json!({"mode": "profile"}),
            json!({"mode": "profile", "proxyId": null}),
            json!({"mode": "profile", "proxyId": "  "}),
            json!({"mode": "profile", "proxyId": 1}),
            json!({"mode": "system", "proxyId": "p1"}),
            json!({"mode": "inherit", "proxyId": "p1"}),
            json!({"mode": "profile", "proxyId": "p1", "extra": true}),
        ] {
            let error = parse_provider_proxy_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn account_proxy_body_requires_provider_account_and_valid_selection() {
        let (provider, account, selection) = parse_account_proxy_body(&json!({
            "provider": " demo ",
            "account": " demo#2 ",
            "mode": "profile",
            "proxyId": "p1"
        }))
        .unwrap();
        assert_eq!(provider, "demo");
        assert_eq!(account, "demo#2");
        assert_eq!(selection, Some(ProxySelection::profile("p1")));

        for body in [
            json!([]),
            json!({"account": "demo#2", "mode": "inherit"}),
            json!({"provider": "demo", "mode": "inherit"}),
            json!({"provider": " ", "account": "demo#2", "mode": "inherit"}),
            json!({"provider": "demo", "account": "  ", "mode": "inherit"}),
            json!({"provider": 1, "account": "demo#2", "mode": "inherit"}),
            json!({"provider": "demo", "account": "demo#2", "mode": "bogus"}),
            json!({"provider": "demo", "account": "demo#2", "mode": "inherit", "extra": true}),
        ] {
            let error = parse_account_proxy_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn provider_and_account_proxy_commands_persist_and_clear() {
        let (_dir, db, manager) = test_plugin_app();
        let app = tauri::test::mock_app();
        app.manage(manager);

        let selection =
            parse_provider_proxy_body(&json!({"mode": "profile", "proxyId": "p1"})).unwrap();
        plugin_commands::plugins_set_provider_proxy(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            selection.clone(),
        )
        .unwrap();
        assert_eq!(
            store::get_plugin_settings(&db)
                .unwrap()
                .provider_proxies
                .get("demo")
                .cloned(),
            selection
        );

        let cleared = parse_provider_proxy_body(&json!({"mode": "inherit"})).unwrap();
        assert_eq!(cleared, None);
        plugin_commands::plugins_set_provider_proxy(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            cleared,
        )
        .unwrap();
        assert!(!store::get_plugin_settings(&db)
            .unwrap()
            .provider_proxies
            .contains_key("demo"));

        plugin_commands::plugins_set_account_proxy(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            "demo#2".to_string(),
            selection.clone(),
        )
        .unwrap();
        let meta = store::list_account_metas(&db)
            .unwrap()
            .into_iter()
            .find(|meta| meta.id == "demo#2")
            .unwrap();
        assert_eq!(meta.provider_id, "demo");
        assert_eq!(meta.proxy, selection);

        plugin_commands::plugins_set_account_proxy(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            "demo#2".to_string(),
            None,
        )
        .unwrap();
        let meta = store::list_account_metas(&db)
            .unwrap()
            .into_iter()
            .find(|meta| meta.id == "demo#2")
            .unwrap();
        assert_eq!(meta.proxy, None);
    }

    #[test]
    fn provider_overrides_body_validates_and_normalizes() {
        let patch = parse_provider_overrides_body(&json!({
            "headerOverrides": [
                {"op": " SET ", "name": " X-Test ", "value": " one "},
                {"op": "delete", "name": " "}
            ],
            "bodyOverrides": [{"op": "set", "path": " temperature ", "value": 0.2}]
        }))
        .unwrap();
        let headers = patch.header_overrides.unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].op, "set");
        assert_eq!(headers[0].name, "X-Test");
        assert_eq!(headers[0].value, "one");
        let body = patch.body_overrides.unwrap();
        assert_eq!(body[0].path, "temperature");

        let only_headers = parse_provider_overrides_body(&json!({"headerOverrides": []})).unwrap();
        assert!(only_headers.header_overrides.unwrap().is_empty());
        assert!(only_headers.body_overrides.is_none());
        let only_body = parse_provider_overrides_body(&json!({"bodyOverrides": []})).unwrap();
        assert!(only_body.header_overrides.is_none());
        assert!(only_body.body_overrides.unwrap().is_empty());

        for body in [
            json!([]),
            json!({}),
            json!({"extra": true}),
            json!({"headerOverrides": "x"}),
            json!({"headerOverrides": null}),
            json!({"bodyOverrides": {}}),
            json!({"headerOverrides": [{"op": 1}]}),
            json!({"headerOverrides": [{"op": "set", "name": "Authorization", "value": "***"}]}),
            json!({"bodyOverrides": [{"op": "bogus", "path": "a"}]}),
            json!({"bodyOverrides": [{"op": "set"}]}),
        ] {
            let error = parse_provider_overrides_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn provider_transform_options_body_validates_fields_and_mappings() {
        let parsed = parse_provider_transform_options_body(&json!({
            "forceArrayInputs": true,
            "reasoningEffortMapping": [{"from": " high ", "to": " medium "}]
        }))
        .unwrap();
        assert!(parsed.force_array_inputs);
        assert_eq!(parsed.reasoning_effort_mapping[0].from, "high");
        assert_eq!(parsed.reasoning_effort_mapping[0].to, "medium");
        assert!(parse_provider_transform_options_body(&json!({}))
            .unwrap()
            .is_empty());

        for body in [
            json!([]),
            json!({"unknown": true}),
            json!({"forceArrayInputs": "yes"}),
            json!({"reasoningEffortMapping": [{"from": "high", "to": "low", "extra": 1}]}),
            json!({"reasoningEffortMapping": [{"from": "high"}]}),
            json!({"reasoningEffortMapping": [
                {"from": "high", "to": "one"},
                {"from": "HIGH", "to": "two"}
            ]}),
        ] {
            let error = parse_provider_transform_options_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn provider_overlay_commands_persist_partial_updates_and_mask_secrets() {
        let (_dir, db, manager) = test_plugin_app();
        let app = tauri::test::mock_app();
        app.manage(manager);

        let patch = parse_provider_overrides_body(&json!({
            "headerOverrides": [
                {"op": "set", "name": "Authorization", "value": "Bearer secret"},
                {"op": "set", "name": "X-Test", "value": "on"}
            ],
            "bodyOverrides": [{"op": "set", "path": "temperature", "value": 0.2}]
        }))
        .unwrap();
        let (headers, body) = merge_provider_overrides_patch(&db, "demo", &patch).unwrap();
        let saved = plugin_commands::plugins_set_provider_overrides(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            headers,
            body,
        )
        .unwrap();
        assert_eq!(saved.header_overrides.len(), 2);
        assert_eq!(saved.body_overrides.len(), 1);
        let stored = store::get_provider_request_overlays(&db, "demo").unwrap();
        assert_eq!(stored.header_overrides, saved.header_overrides);
        assert_eq!(stored.header_overrides[0].value, "Bearer secret");

        // Response masking replaces credential-shaped header values with ***.
        let mut response_headers = serde_json::to_value(&saved.header_overrides).unwrap();
        mask_secret_header_overrides(&mut response_headers);
        let payload = redacted(json!({
            "provider": "demo",
            "headerOverrides": response_headers,
            "bodyOverrides": serde_json::to_value(&saved.body_overrides).unwrap(),
        }));
        assert_eq!(payload["headerOverrides"][0]["value"], "***");
        assert_eq!(payload["headerOverrides"][1]["value"], "on");
        assert!(!payload.to_string().contains("Bearer secret"));

        // Supplying only headerOverrides preserves the stored body overrides.
        let header_only = parse_provider_overrides_body(&json!({
            "headerOverrides": [{"op": "set", "name": "X-New", "value": "yes"}]
        }))
        .unwrap();
        let (headers, body) = merge_provider_overrides_patch(&db, "demo", &header_only).unwrap();
        let saved = plugin_commands::plugins_set_provider_overrides(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            headers,
            body,
        )
        .unwrap();
        assert_eq!(saved.header_overrides[0].name, "X-New");
        assert_eq!(saved.body_overrides.len(), 1);
        assert_eq!(saved.body_overrides[0].path, "temperature");

        // Transform options normalize on write and clear with an empty object.
        let options = parse_provider_transform_options_body(&json!({
            "forceArrayStop": true,
            "reasoningEffortMapping": [{"from": "high", "to": "medium"}]
        }))
        .unwrap();
        let saved_options = plugin_commands::plugins_set_provider_transform_options(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            options,
        )
        .unwrap();
        assert!(saved_options.force_array_stop);
        assert_eq!(saved_options.reasoning_effort_mapping.len(), 1);
        assert_eq!(
            store::get_provider_request_overlays(&db, "demo")
                .unwrap()
                .transform_options,
            saved_options
        );
        let cleared = parse_provider_transform_options_body(&json!({})).unwrap();
        assert!(cleared.is_empty());
        let saved_cleared = plugin_commands::plugins_set_provider_transform_options(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            cleared,
        )
        .unwrap();
        assert!(saved_cleared.is_empty());
        assert!(store::get_provider_request_overlays(&db, "demo")
            .unwrap()
            .transform_options
            .is_empty());
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn provider_listing_and_settings_responses_mask_secret_header_overrides() {
        let (_dir, db, manager) = test_plugin_app();
        let app = tauri::test::mock_app();
        app.manage(manager);

        let patch = parse_provider_overrides_body(&json!({
            "headerOverrides": [
                {"op": "set", "name": "X-API-Key", "value": "sk-secret-123"},
                {"op": "set", "name": "Authorization", "value": "Bearer sk-secret-456"},
                {"op": "set", "name": "X-Custom-Header", "value": "visible"}
            ]
        }))
        .unwrap();
        let (headers, body) = merge_provider_overrides_patch(&db, "demo", &patch).unwrap();
        plugin_commands::plugins_set_provider_overrides(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            headers,
            body,
        )
        .unwrap();

        // `GET /v1/plugins/providers` response shape: each row carries the
        // merged channel settings, including `headerOverrides`.
        let listing = json!([
            {
                "id": "demo",
                "name": "Demo",
                "headerOverrides": serde_json::to_value(
                    store::get_provider_request_overlays(&db, "demo")
                        .unwrap()
                        .header_overrides
                )
                .unwrap(),
            },
            {"id": "other", "name": "Other", "headerOverrides": []},
        ]);
        let providers = provider_listing_response(listing);
        assert_eq!(providers[0]["headerOverrides"][0]["value"], "***");
        assert_eq!(providers[0]["headerOverrides"][1]["value"], "***");
        assert_eq!(providers[0]["headerOverrides"][2]["value"], "visible");
        let providers_text = providers.to_string();
        assert!(!providers_text.contains("sk-secret-123"), "{providers_text}");
        assert!(!providers_text.contains("sk-secret-456"), "{providers_text}");

        // `GET /v1/plugins/settings` response shape: `providerHeaderOverrides`
        // maps provider ids to the same rows.
        let settings =
            plugin_commands::plugins_get_settings(app.state::<PluginManagerState>()).unwrap();
        let settings_value = plugin_settings_response(settings).unwrap();
        assert_eq!(
            settings_value["providerHeaderOverrides"]["demo"][0]["value"],
            "***"
        );
        assert_eq!(
            settings_value["providerHeaderOverrides"]["demo"][1]["value"],
            "***"
        );
        assert_eq!(
            settings_value["providerHeaderOverrides"]["demo"][2]["value"],
            "visible"
        );
        let settings_text = settings_value.to_string();
        assert!(!settings_text.contains("sk-secret-123"), "{settings_text}");
        assert!(!settings_text.contains("sk-secret-456"), "{settings_text}");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn provider_overrides_merge_rereads_the_stored_half_after_approval() {
        let (_dir, db, _manager) = test_plugin_app();
        let header_patch = parse_provider_overrides_body(&json!({
            "headerOverrides": [{"op": "set", "name": "X-New", "value": "yes"}]
        }))
        .unwrap();

        // Trial merge used for the approval summary before any prompt.
        let (trial_headers, trial_body) =
            merge_provider_overrides_patch(&db, "demo", &header_patch).unwrap();
        assert_eq!(trial_headers.len(), 1);
        assert!(trial_body.is_empty());

        // While the approval prompt is open, another writer stores body
        // overrides for the same provider.
        store::set_provider_overrides(
            &db,
            "demo",
            Vec::new(),
            vec![CustomBodyOverride {
                op: "set".to_string(),
                path: "temperature".to_string(),
                value: Some(json!(0.2)),
                ..CustomBodyOverride::default()
            }],
        )
        .unwrap();

        // The post-approval merge re-reads the latest row and keeps the
        // concurrent body half instead of rolling it back.
        let (headers, body) = merge_provider_overrides_patch(&db, "demo", &header_patch).unwrap();
        assert_eq!(headers[0].name, "X-New");
        assert_eq!(body.len(), 1);
        assert_eq!(body[0].path, "temperature");
    }

    #[test]
    fn account_order_body_requires_plugin_id_and_non_empty_keys() {
        assert_eq!(
            parse_account_order_body(
                &json!({"pluginId": " demo-plugin ", "accountKeys": [" b ", "a"]})
            )
            .unwrap(),
            (
                "demo-plugin".to_string(),
                vec!["b".to_string(), "a".to_string()]
            )
        );

        for body in [
            json!([]),
            json!({}),
            json!({"pluginId": "demo"}),
            json!({"accountKeys": ["a"]}),
            json!({"pluginId": "  ", "accountKeys": ["a"]}),
            json!({"pluginId": 1, "accountKeys": ["a"]}),
            json!({"pluginId": "demo", "accountKeys": "a"}),
            json!({"pluginId": "demo", "accountKeys": []}),
            json!({"pluginId": "demo", "accountKeys": [1]}),
            json!({"pluginId": "demo", "accountKeys": ["a", ""]}),
            json!({"pluginId": "demo", "accountKeys": ["a"], "extra": true}),
        ] {
            let error = parse_account_order_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn reordering_accounts_persists_sort_indexes_and_returns_summaries() {
        let (_dir, db, manager) = test_plugin_app();
        manager.paths().ensure_dirs().unwrap();
        {
            use std::io::Write as _;
            let mut auth_file = tempfile::NamedTempFile::new_in(manager.paths().root()).unwrap();
            auth_file
                .write_all(
                    serde_json::to_string(&json!({
                        "demo": {"type": "api", "key": "secret-a"},
                        "demo#2": {"type": "api", "key": "secret-b"}
                    }))
                    .unwrap()
                    .as_bytes(),
                )
                .unwrap();
            auth_file.persist(manager.paths().auth_path()).unwrap();
        }
        let app = tauri::test::mock_app();
        app.manage(manager);

        let (plugin_id, account_keys) = parse_account_order_body(&json!({
            "pluginId": "demo-plugin",
            "accountKeys": [" demo#2 ", "demo"]
        }))
        .unwrap();
        let accounts = plugin_commands::plugins_reorder_accounts(
            app.state::<PluginManagerState>(),
            "demo".to_string(),
            plugin_id,
            account_keys,
        )
        .unwrap();
        let order: Vec<&str> = accounts.iter().map(|account| account.account.as_str()).collect();
        assert_eq!(order, vec!["demo#2", "demo"]);

        let metas = store::list_account_metas(&db).unwrap();
        let meta = |id: &str| metas.iter().find(|meta| meta.id == id).unwrap();
        assert_eq!(meta("demo#2").sort_index, 0);
        assert_eq!(meta("demo").sort_index, 1);

        let value = redacted(serde_json::to_value(accounts).unwrap());
        assert_eq!(value[0]["account"], "demo#2");
        assert!(!value.to_string().contains("secret-"));
    }

    #[test]
    fn account_enabled_body_requires_fields_and_nullable_optionals() {
        let patch = parse_account_enabled_body(&json!({
            "account": " demo#2 ",
            "pluginId": " demo-plugin ",
            "enabled": false,
            "provider": null,
            "displayName": " Primary "
        }))
        .unwrap();
        assert_eq!(patch.account, "demo#2");
        assert_eq!(patch.plugin_id, "demo-plugin");
        assert!(!patch.enabled);
        assert!(patch.provider.is_none());
        assert_eq!(patch.display_name.as_deref(), Some(" Primary "));

        let patch = parse_account_enabled_body(&json!({
            "account": "demo",
            "pluginId": "demo-plugin",
            "enabled": true,
            "provider": " demo "
        }))
        .unwrap();
        assert_eq!(patch.provider.as_deref(), Some(" demo "));
        assert!(patch.display_name.is_none());

        for body in [
            json!([]),
            json!({}),
            json!({"pluginId": "p", "enabled": true}),
            json!({"account": "a", "enabled": true}),
            json!({"account": "a", "pluginId": "p"}),
            json!({"account": " ", "pluginId": "p", "enabled": true}),
            json!({"account": "a", "pluginId": " ", "enabled": true}),
            json!({"account": "a", "pluginId": "p", "enabled": "yes"}),
            json!({"account": "a", "pluginId": "p", "enabled": true, "provider": 1}),
            json!({"account": "a", "pluginId": "p", "enabled": true, "displayName": 1}),
            json!({"account": "a", "pluginId": "p", "enabled": true, "extra": true}),
        ] {
            let error = parse_account_enabled_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn account_enabled_command_persists_the_metadata_record() {
        let (_dir, db, manager) = test_plugin_app();
        let app = tauri::test::mock_app();
        app.manage(manager);

        let patch = parse_account_enabled_body(&json!({
            "account": " demo#2 ",
            "pluginId": " demo-plugin ",
            "enabled": false,
            "provider": "demo",
            "displayName": " Secondary "
        }))
        .unwrap();
        let record = plugin_commands::plugins_account_set_enabled(
            app.state::<PluginManagerState>(),
            patch.account,
            patch.plugin_id,
            patch.provider,
            patch.display_name,
            patch.enabled,
        )
        .unwrap();
        assert_eq!(record.id, "demo#2");
        assert_eq!(record.plugin_id, "demo-plugin");
        assert_eq!(record.provider_id, "demo");
        assert_eq!(record.display_name, " Secondary ");
        assert!(!record.enabled);

        let stored = store::list_account_metas(&db)
            .unwrap()
            .into_iter()
            .find(|meta| meta.id == "demo#2")
            .unwrap();
        assert_eq!(stored, record);
        let value = redacted(serde_json::to_value(record).unwrap());
        assert_eq!(value["enabled"], false);
        assert_eq!(value["displayName"], " Secondary ");
    }

    #[test]
    fn list_sort_route_is_exact_and_intercepts_before_plugin_ids() {
        assert_eq!(
            sort_route(&segments(&["plugins", "channel-sort"])),
            Some(PluginSortRoute::Channel)
        );
        assert_eq!(
            sort_route(&segments(&["plugins", "page-sort"])),
            Some(PluginSortRoute::Page)
        );
        for parts in [
            vec!["plugins", "channel-sort", "extra"],
            vec!["plugins", "page-sort", "extra"],
            vec!["plugins", "channel-sorting"],
            vec!["plugins", "page-sorts"],
            vec!["plugins"],
        ] {
            assert_eq!(sort_route(&segments(&parts)), None, "{parts:?}");
        }

        // Wrong methods get 405 instead of reaching the plugin `:id` uninstall
        // branch, which would otherwise trigger a risk dialog for "channel-sort".
        for method in [Method::GET, Method::POST, Method::PATCH, Method::DELETE] {
            let error = sort_route_method_error(&method, &segments(&["plugins", "channel-sort"]));
            assert_eq!(error.status, 405);
            assert_eq!(error.code, "method_not_allowed");
        }
        for parts in [
            vec!["plugins", "channel-sort"],
            vec!["plugins", "page-sort"],
            vec!["plugins", "test-runs"],
            vec!["plugins", "search"],
        ] {
            assert_eq!(collection_route(&Method::GET, &segments(&parts)), None);
        }
    }

    #[test]
    fn account_and_provider_route_predicates_require_exact_depths() {
        assert!(is_accounts_action_route(
            &segments(&["plugins", "accounts", "proxy"]),
            "proxy"
        ));
        assert!(is_accounts_action_route(
            &segments(&["plugins", "accounts", "enabled"]),
            "enabled"
        ));
        assert!(!is_accounts_action_route(
            &segments(&["plugins", "accounts", "proxy", "extra"]),
            "proxy"
        ));
        assert!(!is_accounts_action_route(
            &segments(&["plugins", "accounts"]),
            "proxy"
        ));
        assert!(!is_accounts_action_route(
            &segments(&["plugins", "accounts", "other"]),
            "proxy"
        ));

        assert!(is_provider_action_route(
            &segments(&["plugins", "providers", "demo", "account-strategy"]),
            "account-strategy"
        ));
        assert!(is_provider_action_route(
            &segments(&["plugins", "providers", "demo", "proxy"]),
            "proxy"
        ));
        assert!(!is_provider_action_route(
            &segments(&["plugins", "providers", "demo", "proxy", "extra"]),
            "proxy"
        ));
        assert!(!is_provider_action_route(
            &segments(&["plugins", "providers", "demo"]),
            "proxy"
        ));
        assert!(!is_provider_action_route(
            &segments(&["plugins", "providers", "demo", "options"]),
            "proxy"
        ));

        assert!(is_provider_accounts_order_route(&segments(&[
            "plugins",
            "providers",
            "demo",
            "accounts",
            "order"
        ])));
        for parts in [
            vec!["plugins", "providers", "demo", "accounts"],
            vec!["plugins", "providers", "demo", "accounts", "order", "extra"],
            vec!["plugins", "providers", "demo", "accounts", "other"],
            vec!["plugins", "accounts", "order"],
        ] {
            assert!(
                !is_provider_accounts_order_route(&segments(&parts)),
                "{parts:?}"
            );
        }
    }

    #[test]
    fn list_sort_body_accepts_strict_modes_orders_and_rejects_invalid_shapes() {
        assert_eq!(
            parse_list_sort_body(&json!({"sortMode": " Name_ASC "})).unwrap(),
            ListSortPatch {
                sort_mode: Some("name_asc".to_string()),
                order: None,
            }
        );
        for mode in ["default", "custom", "name_asc", "name_desc"] {
            assert_eq!(
                parse_list_sort_body(&json!({"sortMode": mode.to_ascii_uppercase()}))
                    .unwrap()
                    .sort_mode
                    .as_deref(),
                Some(mode)
            );
        }
        assert_eq!(
            parse_list_sort_body(&json!({"order": [" b ", "a", "b"]})).unwrap(),
            ListSortPatch {
                sort_mode: None,
                order: Some(vec![
                    "b".to_string(),
                    "a".to_string(),
                    "b".to_string()
                ]),
            }
        );
        assert_eq!(
            parse_list_sort_body(&json!({"order": []})).unwrap(),
            ListSortPatch {
                sort_mode: None,
                order: Some(Vec::new()),
            }
        );
        assert_eq!(
            parse_list_sort_body(&json!({"sortMode": "default", "order": ["a"]})).unwrap(),
            ListSortPatch {
                sort_mode: Some("default".to_string()),
                order: Some(vec!["a".to_string()]),
            }
        );

        for body in [
            json!([]),
            json!({}),
            json!({"unknown": true}),
            json!({"sortMode": "bogus"}),
            json!({"sortMode": ""}),
            json!({"sortMode": "   "}),
            json!({"sortMode": null}),
            json!({"sortMode": 1}),
            json!({"order": "a"}),
            json!({"order": null}),
            json!({"order": [1]}),
            json!({"order": [""]}),
            json!({"order": ["   "]}),
            json!({"sortMode": "name_asc", "extra": true}),
        ] {
            let error = parse_list_sort_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn channel_and_page_sort_writers_persist_and_return_the_saved_state() {
        let (_dir, db, manager) = test_plugin_app();
        let app = tauri::test::mock_app();
        app.manage(manager);

        let patch =
            parse_list_sort_body(&json!({"sortMode": " NAME_DESC ", "order": [" b ", "a"]}))
                .unwrap();
        let saved = plugin_commands::plugins_set_channel_sort(
            app.state::<PluginManagerState>(),
            patch.sort_mode,
            patch.order,
        )
        .unwrap();
        assert_eq!(saved.sort_mode, "name_desc");
        assert_eq!(saved.order, vec!["b".to_string(), "a".to_string()]);
        let settings = store::get_plugin_settings(&db).unwrap();
        assert_eq!(settings.channel_sort_mode, "name_desc");
        assert_eq!(settings.channel_order, vec!["b".to_string(), "a".to_string()]);
        let value = redacted(serde_json::to_value(&saved).unwrap());
        assert_eq!(value["sortMode"], "name_desc");
        assert_eq!(value["order"][0], "b");

        // `store::set_page_sort` is the persistence layer called by
        // `plugins_set_page_sort`; the channel state stays untouched.
        let patch = parse_list_sort_body(&json!({"sortMode": "custom", "order": []})).unwrap();
        let page_saved =
            store::set_page_sort(&db, patch.sort_mode.as_deref(), patch.order.as_deref()).unwrap();
        assert_eq!(page_saved.sort_mode, "custom");
        assert!(page_saved.order.is_empty());
        let settings = store::get_plugin_settings(&db).unwrap();
        assert_eq!(settings.page_sort_mode, "custom");
        assert!(settings.page_order.is_empty());
        assert_eq!(settings.channel_sort_mode, "name_desc");
    }
}
