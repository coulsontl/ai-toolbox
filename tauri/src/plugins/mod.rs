//! Gateway plugin system.
//!
//! [`PluginManager`] owns the shared database handle, paths and the runtimes:
//! the Bun host for provider plugins, the in-process rquickjs engine for
//! gateway middleware, and the lazily started loopback server for plugin
//! pages. Commands reach them through the manager so there is exactly one
//! host process, one compiled middleware set and one page server.

pub mod agent_commands;
pub mod agent_official_accounts;
pub mod agent_prompt;
pub mod agent_rt;
pub mod agent_sessions;
pub mod agent_tray;
pub mod antigravity_accounts;
pub mod api_keys;
pub mod background_tasks;
pub mod builtin_plugins;
pub mod bun_host;
pub mod bun_runtime;
pub mod channel_rate_limit;
pub mod channel_usage;
pub mod checkin;
pub mod cli_integration;
pub mod commands;
pub mod credential_schedule;
pub mod custom_channels;
pub mod dist;
pub mod extension_fs;
pub mod extension_net;
pub mod extension_process;
#[cfg(feature = "desktop")]
pub mod extension_tray;
#[cfg(not(feature = "desktop"))]
#[path = "extension_tray_headless.rs"]
pub mod extension_tray;
#[cfg(feature = "desktop")]
pub mod extension_webview;
#[cfg(not(feature = "desktop"))]
#[path = "extension_webview_headless.rs"]
pub mod extension_webview;
pub mod gateway_bridge;
pub mod git_plugin;
pub mod installer;
pub mod market;
pub mod middleware_rt;
pub mod model_router;
pub mod model_router_conditions;
pub mod page_bridge;
pub mod page_server;
pub mod page_storage;
pub mod paths;
pub mod personas;
pub mod provider_test;
pub mod reader;
pub mod search_hub;
pub mod sqlite_read;
pub mod store;
pub mod tasks;
pub mod test_runs;
pub mod tools_mcp;
pub mod types;
pub mod updater;
mod version;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

use ring::rand::{SecureRandom, SystemRandom};

use crate::db::SqliteDbState;
use crate::http_client;

use api_keys::ApiKeyRuntime;
use bun_host::BunHost;
use bun_runtime::BunRuntime;
use channel_rate_limit::ChannelRateLimitRuntime;
use gateway_bridge::PluginGatewayState;
use middleware_rt::MiddlewareRuntime;
use model_router::ModelRouterRuntime;
use page_server::PluginPageServer;
use paths::PluginPaths;
use personas::PersonaRuntime;
use types::PluginSettings;

/// Shared plugin state managed by Tauri as `Arc<PluginManager>`.
pub struct PluginManager {
    db: SqliteDbState,
    paths: PluginPaths,
    bun: Arc<BunRuntime>,
    host: Arc<BunHost>,
    middleware: Arc<MiddlewareRuntime>,
    gateway: PluginGatewayState,
    /// Sticky-session and load-balancer state for the built-in model router.
    model_router: ModelRouterRuntime,
    /// Cached `magpie.agent` discovery, invalidated on plugin reloads.
    agents: agent_rt::AgentRegistry,
    /// Prompt persona cache and the gateway rewrite hot-path gate.
    personas: PersonaRuntime,
    /// Generated API keys and the gateway authentication hot-path gate.
    api_keys: ApiKeyRuntime,
    /// Web search aggregation query cache shared by RPC and the MCP server.
    search_hub: search_hub::SearchHubRuntime,
    /// Read-only source reader workers and their runtime resolution.
    readers: Arc<reader::ReaderManager>,
    /// Scheduled-task concurrency guard and dispatch loop.
    tasks: Arc<tasks::TaskScheduler>,
    /// Check-in orchestration scheduler and its in-flight account claims.
    checkin: Arc<checkin::CheckinScheduler>,
    /// Per-channel / per-credential rate limit windows and concurrency slots.
    rate_limiter: Arc<ChannelRateLimitRuntime>,
    page_server: Arc<PluginPageServer>,
    /// Serializes package mutations: installs, uninstalls, record edits,
    /// reloads and update checks. Background updates use `try_lock`.
    pub(crate) update_lock: tokio::sync::Mutex<()>,
    /// Last failed background market refresh per source id, so an offline
    /// install backs off instead of retrying a dead URL every pass.
    pub(crate) market_refresh_failures:
        std::sync::Mutex<std::collections::HashMap<String, chrono::DateTime<chrono::Utc>>>,
}

pub type PluginManagerState = Arc<PluginManager>;

/// The proxy gateway's live listen address, or `None` while it is stopped.
///
/// The Bun host injects this as `MAGPIE_ADDR` when it starts. Publishing the
/// address after a successful bind keeps a plugin's page service on the port
/// the gateway actually owns, even when the configured port was auto-selected
/// or changed while the host was running.
fn gateway_addr_slot() -> &'static RwLock<Option<SocketAddr>> {
    static SLOT: OnceLock<RwLock<Option<SocketAddr>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Publish (or clear) the gateway address the plugin host should call.
pub fn set_gateway_addr(addr: Option<SocketAddr>) {
    if let Ok(mut guard) = gateway_addr_slot().write() {
        *guard = addr;
    }
}

/// The gateway address a plugin host started right now would be told to use.
pub fn running_gateway_addr() -> Option<SocketAddr> {
    gateway_addr_slot().read().ok().and_then(|guard| *guard)
}

/// The process-local secret a Bun host presents on Magpie root routes.
///
/// A page service running inside the host is trusted local code, but it must
/// reach the gateway even while the user's plugin API key authentication is
/// on, without being handed a user key. The token lives only in this process:
/// it is never persisted, logged, or returned by a command, and the host
/// removes it from its environment before loading plugin code.
fn gateway_host_token_slot() -> &'static OnceLock<String> {
    static SLOT: OnceLock<String> = OnceLock::new();
    &SLOT
}

/// The internal token a Bun host must present on Magpie root routes.
pub fn gateway_host_token() -> &'static str {
    gateway_host_token_slot().get_or_init(|| {
        let mut bytes = [0_u8; 32];
        if SystemRandom::new().fill(&mut bytes).is_err() {
            // ring only fails when the OS random source is unusable. An empty
            // token fails verification and closes the bypass; it is never a
            // reason to fall back to a predictable value.
            log::error!("Failed to generate the internal plugin host token");
            return String::new();
        }
        hex::encode(bytes)
    })
}

/// Whether `candidate` is the token handed to the current Bun host.
#[allow(deprecated)]
pub fn verify_gateway_host_token(candidate: &str) -> bool {
    let expected = gateway_host_token();
    !expected.is_empty()
        && !candidate.is_empty()
        && ring::constant_time::verify_slices_are_equal(expected.as_bytes(), candidate.as_bytes())
            .is_ok()
}

impl PluginManager {
    pub fn new(db: SqliteDbState, app_data_dir: PathBuf) -> PluginManagerState {
        let paths = PluginPaths::new(app_data_dir);
        let rate_limiter = Arc::new(ChannelRateLimitRuntime::new(
            paths.channel_rate_limit_state_path(),
        ));
        let bun = Arc::new(BunRuntime::new(db.clone(), paths.clone()));
        let host = Arc::new(BunHost::new(db.clone(), paths.clone(), bun.clone()));
        // Middleware `console.*` output goes to the same runtime log ring the
        // Bun host and diagnostics pane read, so plugin authors see it in one
        // place.
        let log_host = host.clone();
        let log_sink: middleware_rt::MiddlewareLogSink =
            Arc::new(move |source: &str, level: &str, message: &str| {
                log_host.record_log(source, level, message);
            });
        let middleware = MiddlewareRuntime::new_shared(db.clone(), paths.clone(), Some(log_sink));
        let personas = PersonaRuntime::new();
        if let Err(error) = personas.refresh(&db) {
            // A broken persona record must not stop the whole plugin manager.
            log::warn!("Failed to initialize persona runtime: {error}");
        }
        let api_keys = ApiKeyRuntime::new_with_state_path(paths.api_key_rate_limit_state_path());
        if let Err(error) = api_keys.refresh(&db) {
            // Authentication starts disabled; a broken key row must not block
            // plugin installs, and the next command refresh retries the read.
            log::warn!("Failed to initialize the plugin API key runtime: {error}");
        }
        if let Err(error) = api_keys.load_ip_bans(&db) {
            log::warn!("Failed to load persisted gateway IP ban state: {error}");
        }
        let reader_log_host = host.clone();
        let reader_log: reader::worker::ReaderLogSink =
            Arc::new(move |source: &str, level: &str, message: &str| {
                reader_log_host.record_log(source, level, message);
            });
        let readers = Arc::new(reader::ReaderManager::new(
            db.clone(),
            paths.clone(),
            bun.clone(),
            reader_log,
        ));
        let model_router = ModelRouterRuntime::new();
        model_router.set_root_compat_enabled(store::get_model_router_root_compat(&db));
        Arc::new(Self {
            db,
            paths,
            bun,
            host,
            middleware,
            gateway: PluginGatewayState::new(),
            model_router,
            agents: agent_rt::AgentRegistry::default(),
            personas,
            api_keys,
            search_hub: search_hub::SearchHubRuntime::new(),
            readers,
            tasks: Arc::new(tasks::TaskScheduler::new()),
            checkin: Arc::new(checkin::CheckinScheduler::new()),
            rate_limiter,
            page_server: Arc::new(PluginPageServer::new()),
            update_lock: tokio::sync::Mutex::new(()),
            market_refresh_failures: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    pub fn db(&self) -> &SqliteDbState {
        &self.db
    }

    pub fn paths(&self) -> &PluginPaths {
        &self.paths
    }

    pub fn bun(&self) -> &Arc<BunRuntime> {
        &self.bun
    }

    pub fn host(&self) -> &Arc<BunHost> {
        &self.host
    }

    pub fn middleware(&self) -> &Arc<MiddlewareRuntime> {
        &self.middleware
    }

    /// Account rotation and provider listing cache shared by gateway requests.
    pub fn gateway(&self) -> &PluginGatewayState {
        &self.gateway
    }

    /// Sticky-session and load-balancer state shared by gateway requests.
    pub fn model_router(&self) -> &ModelRouterRuntime {
        &self.model_router
    }

    /// Re-read the model router root-compatibility switch from SQLite and
    /// hot-apply it to the runtime. Returns the effective switch value.
    pub fn sync_model_router_root_compat(&self) -> bool {
        let enabled = store::get_model_router_root_compat(&self.db);
        self.model_router.set_root_compat_enabled(enabled);
        enabled
    }

    /// Cached discovery of built-in and plugin-declared agent CLIs.
    pub fn agents(&self) -> &agent_rt::AgentRegistry {
        &self.agents
    }

    /// Prompt persona cache shared by gateway requests and the tray.
    pub fn personas(&self) -> &PersonaRuntime {
        &self.personas
    }

    /// Generated API key table shared by the gateway and plugin commands.
    pub fn api_keys(&self) -> &ApiKeyRuntime {
        &self.api_keys
    }

    /// In-process query cache for the plugin web search hub.
    pub fn search_hub(&self) -> &search_hub::SearchHubRuntime {
        &self.search_hub
    }

    /// Read-only source reader workers and runtime resolution.
    pub fn readers(&self) -> &Arc<reader::ReaderManager> {
        &self.readers
    }

    /// Scheduled-task concurrency guard and dispatch loop.
    pub fn tasks(&self) -> &Arc<tasks::TaskScheduler> {
        &self.tasks
    }

    /// Check-in orchestration scheduler and its in-flight account claims.
    pub fn checkin(&self) -> &Arc<checkin::CheckinScheduler> {
        &self.checkin
    }

    /// Per-channel / per-credential rate limit runtime shared with the gateway.
    pub fn rate_limiter(&self) -> &Arc<ChannelRateLimitRuntime> {
        &self.rate_limiter
    }

    /// Stop every plugin-owned runtime before a backup restore overwrites
    /// plugin files.
    ///
    /// The Bun host and reader workers hold plugin package files open on
    /// Windows, which makes the restore copy fail. Tasks get a stop signal
    /// first, then reader workers are reaped, then the Bun host is closed. A
    /// stopped host stays down until the next plugin request starts it from
    /// the restored records.
    pub async fn stop_runtimes_for_restore(&self) {
        self.tasks.stop_all();
        self.checkin.stop_for_restore();
        self.readers.shutdown_all();
        self.search_hub.clear_cache();
        if let Err(error) = self.rate_limiter.flush_if_dirty() {
            log::warn!("Failed to flush channel rate limit state before restore: {error}");
        }
        if let Err(error) = self.api_keys.flush_if_dirty() {
            log::warn!("Failed to flush plugin API key rate limit state before restore: {error}");
        }
        self.api_keys.invalidate_quota_cache();
        // A backup restore overwrites plugin rows directly; force the next
        // request to reload rate limit configs from the restored database.
        channel_rate_limit::bump_rate_limit_config_generation();
        gateway_bridge::bump_installed_plugins_generation();
        self.agents.reset_antigravity_migration();
        installer::clear_installed_refresh_cache();
        self.sync_model_router_root_compat();
        self.host.stop_for_restore().await;
    }

    /// The lazily started loopback server for plugin pages.
    pub fn page_server(&self) -> &Arc<PluginPageServer> {
        &self.page_server
    }

    pub fn settings(&self) -> Result<PluginSettings, String> {
        store::get_plugin_settings(&self.db)
    }

    /// HTTP client for market and npm requests. Honors the per-plugin
    /// `followAppProxy` switch: when off, requests bypass the app proxy.
    pub async fn http_client(&self) -> Result<reqwest::Client, String> {
        http_client_for(&self.db, 30).await
    }

    /// The proxy URL the Bun host should use for a plugin's own vendor
    /// requests. Empty when the per-plugin switch is off, the app proxy is
    /// not a fixed URL (system mode), or no proxy is configured.
    pub async fn proxy_url(&self) -> Result<String, String> {
        if !store::get_plugin_settings(&self.db)?.follow_app_proxy {
            return Ok(String::new());
        }
        let (proxy_mode, proxy_url) = http_client::get_proxy_from_settings(&self.db).await?;
        if proxy_mode != http_client::ProxyMode::Custom {
            return Ok(String::new());
        }
        Ok(normalize_proxy_url(&proxy_url))
    }
}

/// Prefix a scheme the way the app's HTTP clients do, and keep only the
/// proxy kinds Bun's `fetch` accepts (`http` / `https`). Anything else is
/// treated as "no proxy", matching the gateway's plugin request path.
fn normalize_proxy_url(proxy_url: &str) -> String {
    let trimmed = proxy_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    if normalized.starts_with("http://") || normalized.starts_with("https://") {
        normalized
    } else {
        String::new()
    }
}

/// Plugin HTTP client with an explicit timeout; the Bun download needs a much
/// longer one than a market refresh. Content decoding stays disabled because
/// checksum-verified downloads (plugin dist tarballs, the Bun runtime archive)
/// need byte-exact bodies.
pub(crate) async fn http_client_for(
    db: &SqliteDbState,
    timeout_secs: u64,
) -> Result<reqwest::Client, String> {
    if store::get_plugin_settings(db)?.follow_app_proxy {
        http_client::client_with_timeout_no_compression(db, timeout_secs).await
    } else {
        http_client::create_client_no_proxy(timeout_secs)
    }
}

/// Dedicated Tauri IPC dispatcher for all `plugins_*` commands.
///
/// Kept behind `#[inline(never)]` out of `lib.rs`'s main `generate_handler!`:
/// in unoptimized Windows debug builds, LLVM allocates a separate stack slot
/// per match arm, so folding 51 more commands into the 700-command root
/// handler overflows Windows' default 1 MiB main-thread stack (`0xc000041d`).
#[cfg(feature = "desktop")]
#[inline(never)]
pub fn invoke_handler(invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
    let handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
        // Install, markets and settings
        commands::plugins_list_installed,
        commands::plugins_list_security_audit_logs,
        commands::plugins_install,
        commands::plugins_uninstall,
        commands::plugins_reload,
        commands::plugins_check_updates,
        commands::plugins_update_plugins,
        commands::plugins_set_enabled,
        commands::plugins_set_options,
        commands::plugins_reorder_plugins,
        commands::plugins_set_channel_sort,
        commands::plugins_set_page_sort,
        commands::plugins_set_task_sort,
        commands::plugins_set_task_template_sort,
        commands::plugins_list_markets,
        commands::plugins_add_market,
        commands::plugins_update_market,
        commands::plugins_remove_market,
        commands::plugins_refresh_markets,
        commands::plugins_market_listings,
        commands::plugins_get_settings,
        commands::plugins_save_settings,
        // Read-only source readers (`aiToolbox.readers`)
        commands::plugins_list_readers,
        commands::plugins_probe_reader,
        commands::plugins_probe_reader_runtime_path,
        // Bun runtime, host, middleware and provider accounts
        commands::plugins_bun_status,
        commands::plugins_bun_ensure,
        commands::plugins_bun_probe_path,
        commands::plugins_host_status,
        commands::plugins_host_restart,
        commands::plugins_runtime_logs,
        commands::plugins_clear_runtime_logs,
        commands::plugins_tool_call_logs,
        commands::plugins_clear_tool_call_logs,
        commands::plugins_middleware_states,
        commands::plugins_gateway_hook_states,
        commands::plugins_list_providers,
        commands::plugins_refresh_provider_models,
        commands::plugins_login_prompt,
        commands::plugins_login_validate,
        commands::plugins_login_authorize,
        commands::plugins_login_callback,
        commands::plugins_login_api_key,
        commands::plugins_login_import_files,
        commands::plugins_login_cancel,
        commands::plugins_list_accounts,
        commands::plugins_account_sign_out,
        commands::plugins_account_check,
        commands::plugins_account_usage,
        commands::plugins_account_usage_with_options,
        commands::plugins_run_account_action,
        commands::plugins_account_checkin,
        commands::plugins_account_set_auto_checkin,
        commands::plugins_set_provider_auto_checkin,
        commands::plugins_set_provider_account_strategy,
        commands::plugins_set_provider_proxy,
        commands::plugins_set_account_proxy,
        commands::plugins_set_provider_tags,
        commands::plugins_set_provider_overrides,
        commands::plugins_set_provider_transform_options,
        commands::plugins_bulk_manage_channel_tags,
        commands::plugins_set_channel_rate_limit,
        commands::plugins_get_channel_rate_limit_status,
        commands::plugins_list_channel_rate_limit_statuses,
        commands::plugins_reset_channel_rate_limit,
        commands::plugins_reorder_accounts,
        commands::plugins_account_set_enabled,
        commands::plugins_set_provider_option,
        // Plugin tools -> central MCP server
        commands::plugins_list_tools,
        commands::plugins_sync_tools_mcp_server,
        // Magpie Search/Read aggregation (plugin `search` hooks)
        commands::plugins_list_searches,
        commands::plugins_get_search_config,
        commands::plugins_save_search_config,
        commands::plugins_clear_search_cache,
        commands::plugins_run_web_search,
        commands::plugins_run_web_fetch,
        // Custom pages, menus and panels (`magpie.page` / `magpie.pages` /
        // `magpie.actions` / `magpie.panels`)
        commands::plugins_list_pages,
        commands::plugins_open_page,
        commands::plugins_close_page,
        commands::plugins_list_actions,
        commands::plugins_list_panels,
        commands::plugins_open_panel,
        commands::plugins_close_panel,
        commands::plugins_get_page_policy,
        commands::plugins_save_page_policy,
        commands::plugins_page_bridge_read,
        commands::plugins_page_bridge_set_options,
        commands::plugins_page_bridge_copy_image,
        commands::plugins_page_bridge_save_image,
        commands::plugins_page_bridge_kv,
        commands::plugins_page_bridge_files,
        page_bridge::plugins_page_bridge_channels_list_quotas,
        page_bridge::plugins_page_bridge_channels_report_quota,
        page_bridge::plugins_page_bridge_gateway_stats,
        page_bridge::plugins_page_bridge_notify_send,
        // Extension tabs, file/sqlite grants, allow-listed net and webviews
        commands::plugins_list_tabs,
        commands::plugins_open_tab,
        commands::plugins_close_tab,
        // Gateway dashboard widgets (`aiToolbox.gatewayWidgets`)
        commands::plugins_list_gateway_widgets,
        commands::plugins_open_gateway_widget,
        commands::plugins_close_gateway_widget,
        commands::plugins_extension_list_grants,
        commands::plugins_extension_list_declared_roots,
        commands::plugins_extension_approve_declared_root,
        commands::plugins_extension_register_picked_grant,
        commands::plugins_extension_revoke_grant,
        commands::plugins_extension_fs_op,
        commands::plugins_extension_sqlite_op,
        commands::plugins_extension_process_prepare,
        commands::plugins_extension_process_confirm,
        commands::plugins_extension_process_cancel,
        commands::plugins_extension_process_list_grants,
        commands::plugins_extension_process_revoke_grant,
        commands::plugins_extension_net_fetch,
        commands::plugins_extension_webview_mount,
        commands::plugins_extension_webview_set_bounds,
        commands::plugins_extension_webview_set_visible,
        commands::plugins_extension_webview_navigate,
        commands::plugins_extension_webview_reload,
        commands::plugins_extension_webview_destroy,
        commands::plugins_extension_webview_open_window,
        commands::plugins_extension_webview_destroy_for_plugin,
        // Extension plugin system-tray shortcut menus (`aiToolbox.tray`)
        commands::plugins_extension_tray_set_items,
        commands::plugins_extension_tray_clear_items,
        commands::plugins_extension_tray_get_items,
        commands::plugins_extension_tray_trigger_item,
        // Check-in orchestration: schedule, plans, retries and run history
        checkin::commands::plugins_checkin_get_snapshot,
        checkin::commands::plugins_checkin_set_enabled,
        checkin::commands::plugins_checkin_upsert_plan,
        checkin::commands::plugins_checkin_delete_plan,
        checkin::commands::plugins_checkin_set_plan_enabled,
        checkin::commands::plugins_checkin_save_retry_config,
        checkin::commands::plugins_checkin_run_plan_now,
        checkin::commands::plugins_checkin_list_runs,
        checkin::commands::plugins_checkin_clear_runs,
        // Built-in model router: routes, policy and endpoint
        model_router::plugins_model_routes_list,
        // Gateway plugin API keys (DB v40, gateway authentication)
        api_keys::commands::plugins_list_api_keys,
        api_keys::commands::plugins_get_api_key,
        api_keys::commands::plugins_set_api_key_auth_enabled,
        api_keys::commands::plugins_set_api_key_network_access,
        api_keys::commands::plugins_create_api_key,
        api_keys::commands::plugins_update_api_key,
        api_keys::commands::plugins_set_api_key_enabled,
        api_keys::commands::plugins_rotate_api_key,
        api_keys::commands::plugins_delete_api_key,
        api_keys::commands::plugins_reveal_api_key,
        api_keys::commands::plugins_get_api_key_usage,
        api_keys::commands::plugins_get_api_key_limit_status,
        api_keys::commands::plugins_reset_api_key_rate_limit,
        api_keys::commands::plugins_list_ip_bans,
        api_keys::commands::plugins_unban_ip,
        api_keys::commands::plugins_clear_ip_bans,
        api_keys::commands::plugins_get_ip_ban_policy,
        api_keys::commands::plugins_save_ip_ban_policy,
        api_keys::commands::plugins_add_manual_ip_ban,
        // User-defined custom channels (direct HTTP, no Bun host)
        custom_channels::plugins_list_custom_channels,
        custom_channels::plugins_create_custom_channel,
        custom_channels::plugins_update_custom_channel,
        custom_channels::plugins_delete_custom_channel,
        custom_channels::plugins_fetch_custom_channel_models,
        custom_channels::plugins_sync_custom_channel_models,
        custom_channels::plugins_test_custom_channel_model,
        custom_channels::plugins_detect_custom_channel_endpoints,
        channel_usage::plugins_list_custom_channel_usage_templates,
        channel_usage::plugins_list_custom_channel_quotas,
        channel_usage::plugins_save_custom_channel_usage_config,
        channel_usage::plugins_refresh_custom_channel_usage,
        channel_usage::plugins_test_custom_channel_usage,
        channel_usage::plugins_detect_custom_channel_usage,
        provider_test::plugins_test_provider_model,
        test_runs::plugins_list_test_runs,
        model_router::plugins_model_routes_upsert,
        model_router::plugins_model_routes_delete,
        model_router::plugins_model_routes_set_enabled,
        model_router::plugins_model_routes_import,
        model_router::plugins_model_routes_resolve_cost,
        model_router::plugins_model_router_get_settings,
        model_router::plugins_model_router_save_settings,
        model_router::plugins_model_router_list_sticky_sessions,
        model_router::plugins_model_router_rebind_sticky_session,
        model_router::plugins_model_router_delete_sticky_session,
        model_router::plugins_model_router_clear_sticky_sessions,
        // Plugin providers -> coding CLI tabs
        cli_integration::plugins_list_cli_targets,
        cli_integration::plugins_add_provider_to_cli,
        cli_integration::plugins_sync_cli_provider_models,
        // Plugin CLI agents (`magpie.agent`)
        agent_commands::plugins_agents_list,
        agent_commands::plugins_agents_set_enabled,
        agent_commands::plugins_agents_install,
        agent_commands::plugins_agents_uninstall,
        agent_commands::plugins_agents_set_official_account_index,
        agent_commands::plugins_cli_providers_list,
        agent_commands::plugins_cli_provider_create,
        agent_commands::plugins_cli_provider_save,
        agent_commands::plugins_cli_provider_update,
        agent_commands::plugins_cli_provider_delete,
        agent_commands::plugins_cli_provider_set_disabled,
        agent_commands::plugins_cli_providers_reorder,
        agent_commands::plugins_cli_provider_apply,
        agent_commands::plugins_cli_preview_config,
        agent_commands::plugins_cli_official_accounts_status,
        // Managed official accounts: generic file snapshots or the Antigravity host driver
        agent_official_accounts::plugins_cli_official_accounts_list,
        agent_official_accounts::plugins_cli_official_accounts_save_local,
        agent_official_accounts::plugins_cli_official_accounts_apply,
        agent_official_accounts::plugins_cli_antigravity_process_status,
        agent_official_accounts::plugins_cli_antigravity_restart_processes,
        agent_official_accounts::plugins_cli_official_accounts_delete,
        agent_official_accounts::plugins_cli_official_accounts_refresh,
        agent_official_accounts::plugins_cli_official_accounts_login_start,
        agent_official_accounts::plugins_cli_official_accounts_login_poll,
        agent_official_accounts::plugins_cli_official_accounts_login_submit,
        agent_official_accounts::plugins_cli_official_accounts_login_cancel,
        agent_official_accounts::plugins_cli_official_accounts_login_reopen,
        agent_official_accounts::plugins_cli_official_accounts_login_detect_clipboard,
        agent_official_accounts::plugins_cli_official_accounts_update_meta,
        agent_official_accounts::plugins_cli_official_accounts_copy_token,
        agent_commands::plugins_cli_common_config_get,
        agent_commands::plugins_cli_common_config_save,
        agent_commands::plugins_cli_restore_direct,
        agent_commands::plugins_cli_takeover_status,
        agent_commands::plugins_cli_diagnose,
        agent_commands::plugins_cli_list_models,
        agent_commands::plugins_cli_test_connectivity,
        // Plugin CLI agent global prompt presets (`agent:<id>` scope)
        agent_prompt::plugins_cli_prompt_configs_list,
        agent_prompt::plugins_cli_prompt_config_create,
        agent_prompt::plugins_cli_prompt_config_update,
        agent_prompt::plugins_cli_prompt_config_delete,
        agent_prompt::plugins_cli_prompt_config_apply,
        agent_prompt::plugins_cli_prompt_config_disable,
        agent_prompt::plugins_cli_prompt_configs_reorder,
        agent_prompt::plugins_cli_prompt_local_save,
        agent_prompt::plugins_cli_prompt_local_files,
        // Prompt personas: storage, gateway rewrite diagnostics and CLI push
        personas::commands::plugins_persona_list,
        personas::commands::plugins_persona_get,
        personas::commands::plugins_persona_upsert,
        personas::commands::plugins_persona_delete,
        personas::commands::plugins_persona_delete_batch,
        personas::commands::plugins_persona_reorder,
        personas::commands::plugins_persona_get_settings,
        personas::commands::plugins_persona_save_settings,
        personas::commands::plugins_persona_preview,
        personas::commands::plugins_persona_detect_agent_purge,
        personas::commands::plugins_persona_import,
        personas::commands::plugins_persona_list_gateway_targets,
        personas::commands::plugins_persona_list_prompt_targets,
        personas::commands::plugins_persona_push_to_clis,
        // Scheduled-task extension: scripts, task instances, notifications
        // and the plugin-page/extension-tab Bridge.
        tasks::commands::plugins_task_scripts_list,
        tasks::commands::plugins_task_scripts_get,
        tasks::commands::plugins_task_scripts_save,
        tasks::commands::plugins_task_scripts_patch,
        tasks::commands::plugins_task_scripts_delete,
        tasks::commands::plugins_task_scripts_parse,
        tasks::commands::plugins_task_scripts_export,
        tasks::commands::plugins_task_scripts_import,
        tasks::commands::plugins_task_scripts_preview,
        tasks::commands::plugins_tasks_list,
        tasks::commands::plugins_tasks_get,
        tasks::commands::plugins_tasks_save,
        tasks::commands::plugins_tasks_patch,
        tasks::commands::plugins_tasks_reveal_secret,
        tasks::commands::plugins_tasks_delete,
        tasks::commands::plugins_tasks_duplicate,
        tasks::commands::plugins_tasks_run,
        tasks::commands::plugins_tasks_stop,
        tasks::commands::plugins_tasks_action,
        tasks::commands::plugins_tasks_browser_open,
        tasks::commands::plugins_tasks_browser_capture,
        tasks::commands::plugins_tasks_browser_close,
        tasks::commands::plugins_tasks_browser_clear,
        tasks::commands::plugins_tasks_browser_status,
        tasks::commands::plugins_tasks_runs_list,
        tasks::commands::plugins_tasks_runs_clear,
        tasks::commands::plugins_tasks_preview_cron,
        tasks::commands::plugins_task_notify_get,
        tasks::commands::plugins_task_notify_save,
        tasks::commands::plugins_task_notify_test,
        tasks::commands::plugins_task_notify_send,
        tasks::commands::plugins_task_captcha_get,
        tasks::commands::plugins_task_captcha_save,
        tasks::commands::plugins_task_captcha_test,
        tasks::commands::plugins_task_captcha_service_add,
        tasks::commands::plugins_task_captcha_service_update,
        tasks::commands::plugins_task_captcha_service_delete,
        tasks::commands::plugins_task_captcha_service_reorder,
        tasks::commands::plugins_bridge_tasks_list,
        tasks::commands::plugins_bridge_tasks_get,
        tasks::commands::plugins_bridge_tasks_register,
        tasks::commands::plugins_bridge_tasks_update,
        tasks::commands::plugins_bridge_tasks_unregister,
        tasks::commands::plugins_bridge_tasks_run,
        tasks::commands::plugins_bridge_tasks_stop,
        tasks::commands::plugins_bridge_tasks_runs,
        tasks::commands::plugins_bridge_tasks_complete_event,
    ];
    handler(invoke)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_host_token_verifies_only_the_exact_secret() {
        let token = gateway_host_token();
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|character| character.is_ascii_hexdigit()));
        assert!(verify_gateway_host_token(token));
        assert_eq!(gateway_host_token(), token, "the token is process-stable");
        assert!(!verify_gateway_host_token(""));
        assert!(!verify_gateway_host_token("not-the-token"));
        assert!(!verify_gateway_host_token(&token[..token.len() - 1]));
    }

    #[test]
    fn manager_resolves_paths_and_default_settings() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db, PathBuf::from("/data/app"));
        assert_eq!(manager.paths().root(), PathBuf::from("/data/app/plugins"));
        assert!(manager.settings().unwrap().follow_app_proxy);
        assert!(!manager.middleware().has_active_middlewares());
        assert!(manager.tasks().running_ids().is_empty());
    }

    #[test]
    fn the_host_proxy_accepts_http_and_https_urls_only() {
        assert_eq!(normalize_proxy_url(""), "");
        assert_eq!(
            normalize_proxy_url("proxy.example.com:8080"),
            "http://proxy.example.com:8080"
        );
        assert_eq!(
            normalize_proxy_url("https://proxy.example.com:8443"),
            "https://proxy.example.com:8443"
        );
        // Bun's fetch has no SOCKS proxy option; the host stays direct.
        assert_eq!(normalize_proxy_url("socks5://proxy.example.com:1080"), "");
    }

    #[tokio::test]
    async fn proxy_url_is_empty_without_a_custom_app_proxy() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db, PathBuf::from("/data/app"));
        assert_eq!(manager.proxy_url().await.unwrap(), "");
    }

    #[tokio::test]
    async fn stop_runtimes_for_restore_invalidates_cached_rate_limit_configs() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db, temp.path().join("app-data"));
        let plugin = temp.path().join("restore-plugin");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(
            plugin.join("package.json"),
            r#"{"name":"restore-plugin","version":"1.0.0","description":"Restore test"}"#,
        )
        .unwrap();
        store::upsert_installed_plugin(
            manager.db(),
            &types::InstalledPluginRecord {
                id: "restore-plugin".to_string(),
                spec: plugin.to_string_lossy().to_string(),
                package_name: "restore-plugin".to_string(),
                source_type: "local".to_string(),
                local_path: plugin.to_string_lossy().to_string(),
                enabled: true,
                ..types::InstalledPluginRecord::default()
            },
        )
        .unwrap();
        installer::refresh_installed_plugins_cached(manager.db(), manager.paths()).unwrap();
        assert!(installer::installed_refresh_cache_contains(&plugin));
        manager
            .agents()
            .ensure_antigravity_migrated(manager.db(), manager.paths());
        assert!(manager.agents().antigravity_migration_completed());

        let before = channel_rate_limit::rate_limit_config_generation();
        let installed_plugins_before = gateway_bridge::installed_plugins_generation();
        manager.stop_runtimes_for_restore().await;
        assert!(channel_rate_limit::rate_limit_config_generation() > before);
        assert!(
            gateway_bridge::installed_plugins_generation() > installed_plugins_before,
            "restore must invalidate cached installed plugin metadata"
        );
        assert!(
            !installer::installed_refresh_cache_contains(&plugin),
            "restore must clear cached installed-package stamps"
        );
        assert!(
            !manager.agents().antigravity_migration_completed(),
            "restore must let the next agent command re-run the migration"
        );
    }
}
