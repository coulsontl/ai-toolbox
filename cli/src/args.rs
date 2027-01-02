//! Command-line surface for `aitoolbox`.

use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "aitoolbox",
    version,
    about = "Local Agent Control API client for AI Toolbox",
    long_about = "Talk to the running AI Toolbox desktop app through its loopback control API. The bearer token is read from ~/.ai-toolbox/control.json (or AI_TOOLBOX_CONTROL_FILE) and is never printed."
)]
pub struct Cli {
    /// Print machine-readable JSON
    #[arg(long, global = true)]
    pub json: bool,
    /// Request timeout in seconds. Keep it above the desktop approval timeout
    /// (`approvalTimeoutSecs` in the control API settings, default 60) or a
    /// write that is waiting for the user's click will be cut off locally.
    #[arg(long, global = true, default_value_t = 120, id = "request_timeout", value_name = "TIMEOUT")]
    pub timeout: u64,
    /// Override the discovery file path
    #[arg(long, global = true, value_name = "PATH")]
    pub control_file: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show the control-plane status
    Status,
    /// Manage plugins
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
    /// Manage read-only source reader plugins
    Reader {
        #[command(subcommand)]
        command: ReaderCommand,
    },
    /// List CLI capabilities
    Cli {
        #[command(subcommand)]
        command: CliCommand,
    },
    /// Manage providers (channels)
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
    /// Manage provider models
    Model {
        #[command(subcommand)]
        command: ModelCommand,
    },
    /// Read or write a CLI's global config file
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Manage global prompt presets
    Prompt {
        #[command(subcommand)]
        command: PromptCommand,
    },
    /// Control the local proxy gateway
    Gateway {
        #[command(subcommand)]
        command: GatewayCommand,
    },
    /// Manage model routes (the built-in model router)
    Route {
        #[command(subcommand)]
        command: RouteCommand,
    },
    /// Manage custom channels
    Channel {
        #[command(subcommand)]
        command: ChannelCommand,
    },
    /// Manage prompt personas
    Persona {
        #[command(subcommand)]
        command: PersonaCommand,
    },
    /// Read the application settings, or update them with --json-body
    Settings {
        /// Partial settings patch JSON (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Read or write the gateway data-masking (privacy) settings
    Privacy {
        #[command(subcommand)]
        command: PrivacyCommand,
    },
    /// Manage global model pricing (shared by gateway stats, session usage, routes and CLI sync)
    Pricing {
        #[command(subcommand)]
        command: PricingCommand,
    },
    /// Inspect or sync the dynamic models.dev model catalog
    Catalog {
        #[command(subcommand)]
        command: CatalogCommand,
    },
    /// Manage Skills (the singular alias `skill` is also accepted)
    #[command(visible_alias = "skill")]
    Skills {
        #[command(subcommand)]
        command: SkillsCommand,
    },
    /// Manage MCP servers and sync them to tools
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Inspect, modify or clear the frontend page's window.localStorage
    #[command(visible_alias = "local-storage")]
    UiStorage {
        #[command(subcommand)]
        command: UiStorageCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// List installed plugins
    List,
    /// Show one plugin
    Get {
        id: String,
    },
    /// Install a plugin from a local path, npm package, GitHub / Git repository,
    /// or a monorepo subdirectory (`#ref:subdir` or `#:subdir`)
    Install {
        spec: String,
        /// Optional market listing id to record on the installed plugin
        #[arg(long)]
        market_id: Option<String>,
    },
    /// Reload all plugins, or one plugin when an id is given
    Reload {
        id: Option<String>,
    },
    /// Check for plugin updates, or update them (npm / GitHub versions, or Git
    /// subdirectory plugins checked via `git ls-remote` commit SHA and refreshed from source)
    Update {
        id: Option<String>,
        /// Only report available updates; do not install anything
        #[arg(long)]
        check_only: bool,
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    /// Set plugin / middleware execution order
    Reorder {
        /// Ordered plugin IDs (first runs first)
        #[arg(required = true, num_args = 1..)]
        plugin_ids: Vec<String>,
    },
    /// Uninstall a plugin
    Remove {
        id: String,
        #[arg(long)]
        purge_data: bool,
    },
    /// Read plugin options, or replace them with --set
    Options {
        id: String,
        /// JSON object with the new options
        #[arg(long, value_name = "JSON")]
        set: Option<String>,
    },
    /// Read the runtime log buffer
    Logs {
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// Clear the runtime log buffer
    ClearLogs,
    /// Read recent connectivity-test traces (JSONL, 7-day retention)
    TestRuns {
        /// Only `plugin-provider` or `custom-channel`
        #[arg(long, value_name = "plugin-provider|custom-channel")]
        kind: Option<String>,
        /// Match a channel/provider id or display name
        #[arg(long)]
        target: Option<String>,
        /// Match a public or upstream model id
        #[arg(long)]
        model: Option<String>,
        /// Only failed probes
        #[arg(long)]
        failed: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Browse plugin market listings (including official built-in plugins)
    Market {
        /// Limit to a single market source id
        #[arg(long, value_name = "MARKET_ID")]
        market_id: Option<String>,
        /// Filter listings by package, name, provider or summary
        #[arg(long, value_name = "TEXT")]
        search: Option<String>,
        /// Filter by plugin kind (e.g. provider, middleware, page, agent, extension)
        #[arg(long, value_name = "KIND")]
        kind: Option<String>,
    },
    /// Show middleware states
    Middleware,
    /// List plugin providers
    Providers,
    /// Read provider options, or replace them with --set
    ProviderOptions {
        provider: String,
        /// JSON object with the new options
        #[arg(long, value_name = "JSON")]
        set: Option<String>,
    },
    /// Enable or disable a provider's daily auto check-in
    ProviderAutoCheckin {
        provider: String,
        /// Whether the background pass should check this provider in daily
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Set or clear tags for one plugin provider channel
    ProviderTags {
        provider: String,
        /// Channel tags (repeatable)
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// Clear all tags on the provider channel
        #[arg(long, conflicts_with = "tags")]
        clear: bool,
    },
    /// Set the account selection strategy for one plugin provider
    ProviderAccountStrategy {
        provider: String,
        /// Account strategy: sticky, random, round_robin, round_robin_on_success, priority or fixed
        #[arg(long, value_name = "STRATEGY")]
        strategy: String,
    },
    /// Set the proxy selection for one plugin provider
    ProviderProxy {
        provider: String,
        /// Proxy mode: inherit, system, direct or profile
        #[arg(long, value_name = "MODE")]
        mode: String,
        /// Proxy profile id (required by profile mode)
        #[arg(long)]
        proxy_id: Option<String>,
    },
    /// Replace one plugin provider channel's header/body request overrides
    #[command(group(
        ArgGroup::new("provider_overrides_change")
            .required(true)
            .multiple(false)
            .args(["json_body", "clear"])
    ))]
    ProviderOverrides {
        provider: String,
        /// JSON object with headerOverrides/bodyOverrides (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
        /// Clear both headerOverrides and bodyOverrides
        #[arg(long)]
        clear: bool,
    },
    /// Replace one plugin provider channel's request transform options
    #[command(group(
        ArgGroup::new("provider_transform_options_change")
            .required(true)
            .multiple(false)
            .args(["json_body", "clear"])
    ))]
    ProviderTransformOptions {
        provider: String,
        /// JSON object with transform options (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
        /// Clear transform options back to defaults
        #[arg(long)]
        clear: bool,
    },
    /// Set the proxy override for one plugin account
    AccountProxy {
        provider: String,
        #[arg(long)]
        account: String,
        /// Proxy mode: inherit, system, direct or profile
        #[arg(long, value_name = "MODE")]
        mode: String,
        /// Proxy profile id (required by profile mode)
        #[arg(long)]
        proxy_id: Option<String>,
    },
    /// Enable one plugin account
    AccountEnable {
        account: String,
        #[arg(long)]
        plugin_id: String,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        display_name: Option<String>,
    },
    /// Disable one plugin account
    AccountDisable {
        account: String,
        #[arg(long)]
        plugin_id: String,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        display_name: Option<String>,
    },
    /// Reorder the accounts of one plugin provider
    AccountReorder {
        provider: String,
        #[arg(long)]
        plugin_id: String,
        /// Account keys in the new order (first first)
        #[arg(required = true, num_args = 1..)]
        account_keys: Vec<String>,
    },
    /// Update the plugin channel list sort mode and/or custom order
    #[command(group(
        ArgGroup::new("channel_sort_change")
            .required(true)
            .multiple(true)
            .args(["mode", "order", "clear_order"])
    ))]
    ChannelSort {
        /// Sort mode: default, custom, name_asc or name_desc
        #[arg(long, value_name = "default|custom|name_asc|name_desc")]
        mode: Option<String>,
        /// Explicit sort order key (repeatable)
        #[arg(long = "order", value_name = "ID")]
        order: Vec<String>,
        /// Clear the explicit custom order
        #[arg(long, conflicts_with = "order")]
        clear_order: bool,
    },
    /// Update the plugin page list sort mode and/or custom order
    #[command(group(
        ArgGroup::new("page_sort_change")
            .required(true)
            .multiple(true)
            .args(["mode", "order", "clear_order"])
    ))]
    PageSort {
        /// Sort mode: default, custom, name_asc or name_desc
        #[arg(long, value_name = "default|custom|name_asc|name_desc")]
        mode: Option<String>,
        /// Explicit sort order key (repeatable)
        #[arg(long = "order", value_name = "ID")]
        order: Vec<String>,
        /// Clear the explicit custom order
        #[arg(long, conflicts_with = "order")]
        clear_order: bool,
    },
    /// Read or update one plugin's page CSP and allow-same-origin policy
    PagePolicy {
        #[command(subcommand)]
        command: PluginPagePolicyCommand,
    },
    /// Inspect and configure plugin search aggregation
    Search {
        #[command(subcommand)]
        command: PluginSearchCommand,
    },
    /// Read the global plugin settings, or update them with flags / --json-body
    Settings {
        #[command(flatten)]
        fields: PluginSettingsFields,
    },
    /// Show the Bun runtime status
    BunStatus,
    /// Download (or verify) the managed Bun runtime
    BunEnsure,
    /// Probe one Bun executable path
    BunProbe {
        path: String,
    },
    /// Show the Bun plugin host status
    HostStatus,
    /// Restart the Bun plugin host
    HostRestart,
    /// List custom pages of enabled plugins
    Pages,
    /// List the tools enabled provider plugins export, plus the MCP endpoint
    Tools,
    /// Create or refresh the central MCP server that exposes plugin tools
    SyncToolsMcp,
    /// List menu actions contributed by enabled plugins
    Actions,
    /// List inline panels contributed by enabled plugins
    Panels,
    /// Show asynchronous gateway hook diagnostics
    Hooks,
    /// Refresh the model list of every plugin provider
    RefreshModels,
    /// Add a plugin provider to a coding CLI (native input JSON)
    LinkCli {
        provider: String,
        /// JSON object with the link-cli input (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: String,
    },
    /// List plugin accounts (credentials are masked)
    Accounts,
    /// Check one plugin account
    AccountCheck {
        provider: String,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        proxy: Option<String>,
    },
    /// Fetch one plugin account's usage
    AccountUsage {
        provider: String,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        proxy: Option<String>,
    },
    /// Run one plugin account's check-in
    AccountCheckin {
        provider: String,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        proxy: Option<String>,
    },
    /// Inspect and control plugin scheduled tasks
    Tasks {
        #[command(subcommand)]
        command: PluginTasksCommand,
    },
    /// Manage plugin gateway API keys
    ApiKeys {
        #[command(subcommand)]
        command: PluginApiKeysCommand,
    },
    /// Inspect and control automatic plugin check-in orchestration
    Checkin {
        #[command(subcommand)]
        command: PluginCheckinCommand,
    },
    /// Inspect and configure per-channel rate limits
    RateLimit {
        #[command(subcommand)]
        command: PluginRateLimitCommand,
    },
}

/// Subcommands of `aitoolbox plugin rate-limit`.
#[derive(Debug, Subcommand)]
pub enum PluginRateLimitCommand {
    /// List live rate limit status for channels with configured limits
    List,
    /// Show one channel's live rate limit status
    Get { channel_id: String },
    /// Replace one channel's rate limit config, or clear it with --clear
    Set {
        channel_id: String,
        /// Traffic bucket scope: channel or per_credential
        #[arg(long, value_name = "channel|per_credential")]
        scope: Option<String>,
        /// Long-window reset mode: fixed or sliding
        #[arg(long, value_name = "fixed|sliding")]
        window_mode: Option<String>,
        /// Requests per minute
        #[arg(long, value_name = "N")]
        rpm: Option<u64>,
        /// Requests per hour
        #[arg(long, value_name = "N")]
        rph: Option<u64>,
        /// Requests per day
        #[arg(long, value_name = "N")]
        rpd: Option<u64>,
        /// Tokens per minute
        #[arg(long, value_name = "N")]
        tpm: Option<u64>,
        /// Maximum concurrent in-flight requests
        #[arg(long, value_name = "N")]
        max_concurrent: Option<u32>,
        /// Maximum queued requests while concurrency is saturated
        #[arg(long, value_name = "N")]
        queue_size: Option<u32>,
        /// Per-request queue wait timeout in milliseconds
        #[arg(long, value_name = "MS")]
        queue_timeout_ms: Option<u64>,
        /// Per-model rate limit rules as a JSON array, e.g. '[{"modelIds":["gpt-4","claude"],"rpm":5}]'
        #[arg(long, value_name = "JSON")]
        model_rules_json: Option<String>,
        /// Clear the channel's rate limit configuration
        #[arg(
            long,
            conflicts_with_all = [
                "scope",
                "window_mode",
                "rpm",
                "rph",
                "rpd",
                "tpm",
                "max_concurrent",
                "queue_size",
                "queue_timeout_ms",
                "model_rules_json",
            ]
        )]
        clear: bool,
    },
    /// Reset rate limit counters for one channel or one subject
    Reset {
        channel_id: String,
        /// Subject key to reset (omit to reset the whole channel)
        #[arg(long, value_name = "SUBJECT_KEY")]
        subject: Option<String>,
    },
}

/// Subcommands of `aitoolbox plugin search`.
#[derive(Debug, Subcommand)]
pub enum PluginSearchCommand {
    /// List search sources, cache entries, endpoint and MCP sync status
    List,
    /// Read the search aggregation config, or update it with flags / --json-body
    Config {
        #[command(flatten)]
        fields: PluginSearchConfigFields,
    },
    /// Update one search source's participation settings
    #[command(group(
        ArgGroup::new("source_change")
            .required(true)
            .multiple(true)
            .args([
                "enabled",
                "fallback_only",
                "order",
                "timeout_secs",
                "modes",
                "clear_modes",
                "json_body",
            ])
    ))]
    Source {
        /// Source key, for example `builtin:search-x:firecrawl`
        source_key: String,
        /// Enable or disable this search source
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: Option<bool>,
        /// Mark this source as fallback-only
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        fallback_only: Option<bool>,
        /// Source ordering priority
        #[arg(long, value_name = "N")]
        order: Option<usize>,
        /// Per-source timeout in seconds
        #[arg(long, value_name = "SECS")]
        timeout_secs: Option<u64>,
        /// Participation mode: fast, balanced or full (repeatable)
        #[arg(
            long = "mode",
            value_name = "fast|balanced|full",
            conflicts_with = "clear_modes"
        )]
        modes: Vec<String>,
        /// Clear the source's participation modes
        #[arg(long, conflicts_with = "modes")]
        clear_modes: bool,
        /// Source patch JSON (file path or - for stdin); mutually exclusive with the flags above
        #[arg(
            long,
            value_name = "PATH|-",
            conflicts_with_all = [
                "enabled",
                "fallback_only",
                "order",
                "timeout_secs",
                "modes",
                "clear_modes",
            ]
        )]
        json_body: Option<String>,
    },
    /// Clear the plugin search query cache
    ClearCache,
    /// Run queries through the search aggregation router (read-only)
    Query {
        /// Queries to run (at least one)
        #[arg(required = true, num_args = 1..)]
        queries: Vec<String>,
        /// Routing mode: fast, balanced or full
        #[arg(long, value_name = "fast|balanced|full")]
        mode: Option<String>,
        /// Restrict to these source keys (repeatable)
        #[arg(long = "channel", value_name = "SOURCE")]
        channels: Vec<String>,
        /// Maximum results per query
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Bypass the query cache
        #[arg(long)]
        no_cache: bool,
    },
    /// Fetch pages through the enabled search/read sources (read-only)
    Fetch {
        /// URLs to fetch (at least one)
        #[arg(required = true, num_args = 1..)]
        urls: Vec<String>,
        /// Restrict to these source keys (repeatable)
        #[arg(long = "channel", value_name = "SOURCE")]
        channels: Vec<String>,
    },
}

/// Partial update flags for `plugin search config`. No flag (and no
/// `--json-body`) reads the current config instead of writing.
#[derive(Debug, Args, Clone, Default)]
pub struct PluginSearchConfigFields {
    /// Default routing mode: fast, balanced or full
    #[arg(long, value_name = "fast|balanced|full")]
    pub default_mode: Option<String>,
    /// Default maximum results per query
    #[arg(long, value_name = "N")]
    pub default_limit: Option<usize>,
    /// Result limit in fast mode
    #[arg(long, value_name = "N")]
    pub fast_limit: Option<usize>,
    /// Fast mode timeout in seconds
    #[arg(long, value_name = "SECS")]
    pub fast_timeout_secs: Option<u64>,
    /// Enable or disable the query cache
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub cache_enabled: Option<bool>,
    /// Query cache TTL in seconds
    #[arg(long, value_name = "SECS")]
    pub cache_ttl_secs: Option<u64>,
    /// Maximum query cache entries
    #[arg(long, value_name = "N")]
    pub cache_max_entries: Option<usize>,
    /// MCP web_search response character budget
    #[arg(long, value_name = "N")]
    pub mcp_max_response_chars: Option<usize>,
    /// MCP per-result content character budget
    #[arg(long, value_name = "N")]
    pub mcp_max_content_chars: Option<usize>,
    /// MCP web_fetch page content character budget
    #[arg(long, value_name = "N")]
    pub mcp_max_fetch_content_chars: Option<usize>,
    /// Maximum queries accepted by one MCP web_search call
    #[arg(long, value_name = "N")]
    pub mcp_max_queries: Option<usize>,
    /// Default result limit for MCP web_search
    #[arg(long, value_name = "N")]
    pub mcp_default_limit: Option<usize>,
    /// Ordered source keys for page fetches (repeatable)
    #[arg(long = "fetch-order", value_name = "SOURCE", conflicts_with = "clear_fetch_order")]
    pub fetch_order: Vec<String>,
    /// Clear the explicit fetch order
    #[arg(long, conflicts_with = "fetch_order")]
    pub clear_fetch_order: bool,
    /// Full config patch JSON (file path or - for stdin); mutually exclusive with the flags above
    #[arg(
        long,
        value_name = "PATH|-",
        conflicts_with_all = [
            "default_mode",
            "default_limit",
            "fast_limit",
            "fast_timeout_secs",
            "cache_enabled",
            "cache_ttl_secs",
            "cache_max_entries",
            "mcp_max_response_chars",
            "mcp_max_content_chars",
            "mcp_max_fetch_content_chars",
            "mcp_max_queries",
            "mcp_default_limit",
            "fetch_order",
            "clear_fetch_order",
        ]
    )]
    pub json_body: Option<String>,
}

/// Subcommands of `aitoolbox plugin tasks`.
#[derive(Debug, Subcommand)]
pub enum PluginTasksCommand {
    /// List scheduled tasks
    List,
    /// Show one scheduled task
    Get { id: String },
    /// Create a scheduled task
    Create {
        #[command(flatten)]
        fields: TaskCreateFields,
    },
    /// Update one scheduled task
    Set {
        id: String,
        #[command(flatten)]
        fields: TaskUpdateFields,
    },
    /// Delete a scheduled task
    Delete { id: String },
    /// Duplicate a scheduled task
    Duplicate { id: String },
    /// Run a task now and wait for its outcome
    Run { id: String },
    /// Stop a running task
    Stop { id: String },
    /// Run one action declared by a task's script
    Action {
        id: String,
        action_id: String,
        /// Draft form values JSON object (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Show recent runs of one scheduled task (newest first)
    Runs {
        id: String,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Clear the run history of one scheduled task
    RunsClear { id: String },
    /// Preview the next runs of a cron expression
    CronPreview {
        expr: String,
        #[arg(long, default_value_t = 5, value_name = "N")]
        count: usize,
        /// IANA timezone used to compute the next runs
        #[arg(long, value_name = "TZ")]
        timezone: Option<String>,
    },
    /// Manage declarative task scripts (.task.js)
    Scripts {
        #[command(subcommand)]
        command: PluginTaskScriptsCommand,
    },
    /// Read or update task notification settings
    Notify {
        #[command(subcommand)]
        command: PluginTaskNotifyCommand,
    },
    /// Read or update CF auto-solve settings
    Captcha {
        #[command(subcommand)]
        command: PluginTaskCaptchaCommand,
    },
}

/// Flags for `aitoolbox plugin tasks create`. `--json-body` is the base object
/// and explicit flags override the matching fields.
#[derive(Debug, Args, Clone, Default)]
pub struct TaskCreateFields {
    /// Task script id (required unless --json-body supplies it)
    #[arg(long, value_name = "SCRIPT_ID")]
    pub script_id: Option<String>,
    /// Task display name (required unless --json-body supplies it)
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// Task description
    #[arg(long, value_name = "TEXT")]
    pub description: Option<String>,
    /// Five-field cron expression (mutually exclusive with --interval)
    #[arg(long, value_name = "EXPR", conflicts_with = "interval")]
    pub cron: Option<String>,
    /// IANA timezone for the cron schedule (requires --cron)
    #[arg(long, value_name = "TZ")]
    pub timezone: Option<String>,
    /// Fixed interval schedule in minutes (mutually exclusive with --cron)
    #[arg(long, value_name = "MINUTES", conflicts_with = "cron")]
    pub interval: Option<u32>,
    /// Per-run timeout in seconds (1..=300)
    #[arg(long, value_name = "SECS")]
    pub timeout_secs: Option<u32>,
    /// Create the task in the disabled state
    #[arg(long)]
    pub disabled: bool,
    /// Whether the task may send notifications
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub notify_allowed: Option<bool>,
    /// Send a failure alert when a scheduled run fails
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub notify_on_failure: Option<bool>,
    /// Automatic retry count for failed scheduled runs (0..=5)
    #[arg(long, value_name = "COUNT")]
    pub max_retries: Option<u32>,
    /// Delay in minutes before an automatic retry (1..=180)
    #[arg(long, value_name = "MINUTES")]
    pub retry_delay_minutes: Option<u32>,
    /// Random schedule offset in minutes, ±N around the scheduled time (0..=60; 0 runs on time)
    #[arg(long, value_name = "MINUTES")]
    pub jitter_minutes: Option<u32>,
    /// Task proxy mode: inherit, system, direct, or profile (profile requires --proxy-id)
    #[arg(long, value_name = "inherit|system|direct|profile")]
    pub proxy_mode: Option<String>,
    /// Proxy pool profile id used when --proxy-mode is profile
    #[arg(long, value_name = "PROXY_ID")]
    pub proxy_id: Option<String>,
    /// Allowed network domain (repeatable)
    #[arg(long = "domain", value_name = "HOST")]
    pub domains: Vec<String>,
    /// Form value as KEY=VALUE; VALUE is parsed as JSON when valid, otherwise as a string (repeatable)
    #[arg(long = "value", value_name = "KEY=VALUE")]
    pub values: Vec<String>,
    /// Read a secret from an environment variable as KEY=ENV_VAR (repeatable; never pass secrets in argv)
    #[arg(long = "secret-env", value_name = "KEY=ENV_VAR")]
    pub secret_envs: Vec<String>,
    /// Read one secret from stdin and store it under KEY (cannot share stdin with --json-body -)
    #[arg(long, value_name = "KEY")]
    pub secret_stdin: Option<String>,
    /// Full task JSON object (file path or - for stdin); explicit flags override its fields
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

/// Flags for `aitoolbox plugin tasks set`. `--json-body` is the base object
/// and explicit flags override the matching fields.
#[derive(Debug, Args, Clone, Default)]
pub struct TaskUpdateFields {
    /// Enable the task
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,
    /// Disable the task
    #[arg(long)]
    pub disable: bool,
    /// Replace the schedule with a five-field cron expression
    #[arg(long, value_name = "EXPR", conflicts_with = "interval")]
    pub cron: Option<String>,
    /// IANA timezone for the cron schedule (requires --cron)
    #[arg(long, value_name = "TZ")]
    pub timezone: Option<String>,
    /// Replace the schedule with a fixed interval in minutes
    #[arg(long, value_name = "MINUTES", conflicts_with = "cron")]
    pub interval: Option<u32>,
    /// Per-run timeout in seconds (1..=300)
    #[arg(long, value_name = "SECS")]
    pub timeout_secs: Option<u32>,
    /// Whether the task may send notifications
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub notify_allowed: Option<bool>,
    /// Send a failure alert when a scheduled run fails
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub notify_on_failure: Option<bool>,
    /// Automatic retry count for failed scheduled runs (0..=5)
    #[arg(long, value_name = "COUNT")]
    pub max_retries: Option<u32>,
    /// Delay in minutes before an automatic retry (1..=180)
    #[arg(long, value_name = "MINUTES")]
    pub retry_delay_minutes: Option<u32>,
    /// Random schedule offset in minutes, ±N around the scheduled time (0..=60; 0 runs on time)
    #[arg(long, value_name = "MINUTES")]
    pub jitter_minutes: Option<u32>,
    /// Task proxy mode: inherit, system, direct, or profile (profile requires --proxy-id)
    #[arg(long, value_name = "inherit|system|direct|profile")]
    pub proxy_mode: Option<String>,
    /// Proxy pool profile id used when --proxy-mode is profile
    #[arg(long, value_name = "PROXY_ID")]
    pub proxy_id: Option<String>,
    /// Task display name
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// Task description
    #[arg(long, value_name = "TEXT")]
    pub description: Option<String>,
    /// Replace the domain allow-list entries (repeatable)
    #[arg(long = "domain", value_name = "HOST", conflicts_with = "clear_domains")]
    pub domains: Vec<String>,
    /// Clear the domain allow-list
    #[arg(long, conflicts_with = "domains")]
    pub clear_domains: bool,
    /// Form value as KEY=VALUE; VALUE is parsed as JSON when valid, otherwise as a string; use KEY=null to delete a key (repeatable)
    #[arg(long = "value", value_name = "KEY=VALUE")]
    pub values: Vec<String>,
    /// Read a secret from an environment variable as KEY=ENV_VAR (repeatable; never pass secrets in argv)
    #[arg(long = "secret-env", value_name = "KEY=ENV_VAR")]
    pub secret_envs: Vec<String>,
    /// Read one secret from stdin and store it under KEY (cannot share stdin with --json-body -)
    #[arg(long, value_name = "KEY")]
    pub secret_stdin: Option<String>,
    /// Clear a stored secret key (repeatable)
    #[arg(long = "clear-secret", value_name = "KEY")]
    pub clear_secrets: Vec<String>,
    /// Partial task patch JSON object (file path or - for stdin); explicit flags override its fields
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

/// Subcommands of `aitoolbox plugin tasks scripts`.
#[derive(Debug, Subcommand)]
pub enum PluginTaskScriptsCommand {
    /// List saved task scripts
    List,
    /// Show one task script
    Get { id: String },
    /// Import a .task.js file (or stdin with -)
    Import { source: String },
    /// Parse a .task.js file (or stdin with -) without saving it
    Parse { source: String },
    /// Save a task script JSON object
    Save {
        /// Task script JSON object (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: String,
    },
    /// Export one task script as a single .task.js file
    Export {
        id: String,
        /// Write the exported script content to this file
        #[arg(long, value_name = "PATH")]
        output: Option<String>,
    },
    /// Update one task script's enabled state or notification permission
    Patch {
        id: String,
        /// Enable the script
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Disable the script
        #[arg(long)]
        disable: bool,
        /// Whether tasks from this script may send notifications
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        notify_allowed: Option<bool>,
    },
    /// Delete one task script
    Delete { id: String },
    /// Run a task script once in preview mode without saving it
    #[command(group(
        ArgGroup::new("preview_source")
            .required(true)
            .args(["script_id", "file", "json_body"])
    ))]
    Preview {
        /// Saved task script id
        #[arg(long, value_name = "ID")]
        script_id: Option<String>,
        /// .task.js file path or - for stdin
        #[arg(long, value_name = "PATH|-")]
        file: Option<String>,
        /// Full preview request JSON object (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
        /// Action id to run
        #[arg(long, value_name = "ACTION_ID")]
        action: Option<String>,
        /// Form values JSON object (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        values_json: Option<String>,
        /// Reuse the saved values and secrets of this existing task
        #[arg(long, value_name = "TASK_ID")]
        source_task_id: Option<String>,
    },
}

/// Subcommands of `aitoolbox plugin tasks notify`.
#[derive(Debug, Subcommand)]
pub enum PluginTaskNotifyCommand {
    /// Show task notification settings
    Get,
    /// Update task notification settings
    Set {
        /// Enable or disable desktop notifications
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        desktop_enabled: Option<bool>,
        /// Partial notification settings JSON object (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Send a test notification through one channel
    Test {
        /// Channel kind: wecom, dingtalk, webhook, telegram or bark
        #[arg(long, value_name = "CHANNEL")]
        channel: String,
        /// Stored notification channel id
        #[arg(long, value_name = "ID")]
        channel_id: Option<String>,
        /// Draft notification settings patch JSON object (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Send a custom notification through the configured notification channels
    Send {
        /// Notification title
        #[arg(long, value_name = "TEXT")]
        title: Option<String>,
        /// Notification body (mutually exclusive with --body-stdin)
        #[arg(long, value_name = "TEXT", conflicts_with = "body_stdin")]
        body: Option<String>,
        /// Read the notification body from stdin
        #[arg(long, conflicts_with = "body")]
        body_stdin: bool,
        /// Notification request JSON object (file path or - for stdin); explicit flags override its fields
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
}

/// Connection proxy mode for CF auto-solve. This proxy only connects the local
/// client to the solver service URL; it never overrides a task's own egress
/// proxy or becomes the template `{{proxy}}` variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TaskCaptchaProxyMode {
    Inherit,
    System,
    Direct,
    Profile,
}

impl TaskCaptchaProxyMode {
    pub fn as_api_str(self) -> &'static str {
        match self {
            TaskCaptchaProxyMode::Inherit => "inherit",
            TaskCaptchaProxyMode::System => "system",
            TaskCaptchaProxyMode::Direct => "direct",
            TaskCaptchaProxyMode::Profile => "profile",
        }
    }
}

/// Built-in template preset for a CF auto-solve service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TaskCaptchaPreset {
    #[value(name = "flaresolverr")]
    FlareSolverr,
    Custom,
}

impl TaskCaptchaPreset {
    pub fn as_api_str(self) -> &'static str {
        match self {
            TaskCaptchaPreset::FlareSolverr => "flaresolverr",
            TaskCaptchaPreset::Custom => "custom",
        }
    }
}

/// Subcommands of `aitoolbox plugin tasks captcha`.
#[derive(Debug, Subcommand)]
pub enum PluginTaskCaptchaCommand {
    /// Show CF auto-solve settings and configured services
    Get,
    /// Update global CF auto-solve switches and connection proxy selection
    Set {
        /// Enable or disable CF auto-solve
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: Option<bool>,
        /// CF auto-solve connection proxy mode (for connecting to the solver service URL)
        #[arg(long, value_enum, value_name = "inherit|system|direct|profile")]
        proxy_mode: Option<TaskCaptchaProxyMode>,
        /// Named proxy profile id from Settings -> Network Proxy
        #[arg(long, value_name = "ID")]
        proxy_profile_id: Option<String>,
        /// Partial CF auto-solve settings JSON object (file path or - for stdin); explicit flags override its fields
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Test one CF auto-solve service with stored or draft settings
    Test {
        /// Stored service id to test (default: first enabled stored service, else the first configured service)
        #[arg(long, value_name = "ID")]
        service_id: Option<String>,
        /// Draft CF auto-solve settings patch JSON object (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Add, update, delete or reorder CF auto-solve services
    Service {
        #[command(subcommand)]
        command: PluginTaskCaptchaServiceCommand,
    },
}

/// Subcommands of `aitoolbox plugin tasks captcha service`.
#[derive(Debug, Subcommand)]
pub enum PluginTaskCaptchaServiceCommand {
    /// Add a CF auto-solve service from a preset or JSON patch
    Add {
        /// Built-in preset template
        #[arg(long, value_enum, value_name = "flaresolverr|custom")]
        preset: Option<TaskCaptchaPreset>,
        /// Display name
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Service base URL
        #[arg(long, value_name = "URL")]
        base_url: Option<String>,
        /// Per-solve timeout in seconds (10..=180)
        #[arg(long, value_name = "SECS")]
        timeout_secs: Option<u32>,
        /// Enable or disable the service
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: Option<bool>,
        /// Read the API key from an environment variable (never pass keys in argv)
        #[arg(long, value_name = "ENV")]
        api_key_env: Option<String>,
        /// Read the API key from stdin (cannot share stdin with --json-body -)
        #[arg(long, conflicts_with = "api_key_env")]
        api_key_stdin: bool,
        /// CF auto-solve service JSON object (file path or - for stdin); explicit flags override its fields
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Update fields of one CF auto-solve service
    Update {
        /// Service id
        service_id: String,
        /// Display name
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Built-in preset template
        #[arg(long, value_enum, value_name = "flaresolverr|custom")]
        preset: Option<TaskCaptchaPreset>,
        /// Service base URL
        #[arg(long, value_name = "URL")]
        base_url: Option<String>,
        /// Per-solve timeout in seconds (10..=180)
        #[arg(long, value_name = "SECS")]
        timeout_secs: Option<u32>,
        /// Enable or disable the service
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: Option<bool>,
        /// Clear the stored API key (conflicts with --api-key-env / --api-key-stdin)
        #[arg(long)]
        clear_api_key: bool,
        /// Read the API key from an environment variable (never pass keys in argv)
        #[arg(long, value_name = "ENV")]
        api_key_env: Option<String>,
        /// Read the API key from stdin (cannot share stdin with --json-body -)
        #[arg(long, conflicts_with = "api_key_env")]
        api_key_stdin: bool,
        /// CF auto-solve service JSON object (file path or - for stdin); explicit flags override its fields
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Delete one CF auto-solve service
    Delete {
        /// Service id
        service_id: String,
    },
    /// Reorder CF auto-solve services (priority order: first tried first)
    Reorder {
        /// Every configured service id exactly once, in the new priority order
        #[arg(required = true, num_args = 1.., value_name = "SERVICE_ID")]
        service_ids: Vec<String>,
    },
}

/// Subcommands of `aitoolbox plugin page-policy`.
#[derive(Debug, Subcommand)]
pub enum PluginPagePolicyCommand {
    /// Show one plugin's page policy
    Get {
        /// Plugin id
        plugin_id: String,
    },
    /// Update one plugin's page policy
    Set {
        /// Plugin id
        plugin_id: String,
        /// Allow external hosts in the page CSP
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        allow_external_csp: Option<bool>,
        /// Allow the page iframe to keep its origin (allow-same-origin)
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        allow_same_origin: Option<bool>,
    },
}

/// Model channel / MCP tool permission scope for one plugin API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ApiKeyScope {
    All,
    Selected,
    None,
}

impl ApiKeyScope {
    pub fn as_api_str(self) -> &'static str {
        match self {
            ApiKeyScope::All => "all",
            ApiKeyScope::Selected => "selected",
            ApiKeyScope::None => "none",
        }
    }
}

/// Subcommands of `aitoolbox plugin api-keys`.
#[derive(Debug, Subcommand)]
pub enum PluginApiKeysCommand {
    /// List plugin gateway API keys (secrets stay masked)
    List,
    /// Show one plugin gateway API key
    Get { id: String },
    /// Enable or disable gateway authentication for plugin API keys
    Auth {
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Allow or block non-local connections and edit the global source IP allowlist
    #[command(group(
        ArgGroup::new("network_change")
            .required(true)
            .multiple(true)
            .args(["allow_remote", "allow_ips", "clear_ips"])
    ))]
    Network {
        /// Allow connections from other machines (requires enabled authentication)
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        allow_remote: Option<bool>,
        /// Allow this source IP or CIDR (repeat for several)
        #[arg(long = "allow-ip", value_name = "IP_OR_CIDR")]
        allow_ips: Vec<String>,
        /// Clear the source IP allowlist (allow every source address)
        #[arg(long, conflicts_with = "allow_ips")]
        clear_ips: bool,
    },
    /// Create a plugin gateway API key
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        remark: Option<String>,
        /// Restrict the key to these channels (repeat or comma-separate; omit for all)
        #[arg(long = "channel", value_delimiter = ',')]
        channels: Vec<String>,
        /// Model channel scope: all, selected or none
        #[arg(long = "channel-scope", value_enum, value_name = "all|selected|none")]
        channel_scope: Option<ApiKeyScope>,
        /// Restrict the key to these MCP tools (repeat or comma-separate)
        #[arg(long = "tool", value_delimiter = ',', value_name = "MCP_TOOL")]
        tools: Vec<String>,
        /// MCP tool scope: all, selected or none
        #[arg(long = "tool-scope", value_enum, value_name = "all|selected|none")]
        tool_scope: Option<ApiKeyScope>,
        /// Restrict the key to these source IPs / CIDRs (repeat; omit for any)
        #[arg(long = "allow-ip", value_name = "IP_OR_CIDR")]
        allow_ips: Vec<String>,
        /// Create the key in the disabled state
        #[arg(long)]
        disabled: bool,
        /// Maximum all-time cost in USD for this key (omit for unlimited)
        #[arg(long = "max-total-cost-usd", value_name = "USD")]
        max_total_cost_usd: Option<String>,
        /// Maximum all-time request count for this key (omit for unlimited)
        #[arg(long = "max-total-requests", value_name = "N")]
        max_total_requests: Option<u64>,
        /// Expiration time (RFC3339, e.g. 2026-12-31T00:00:00Z; omit for never)
        #[arg(long = "expires-at", value_name = "RFC3339")]
        expires_at: Option<String>,
        /// Restrict the key to these models (repeat or comma-separate; `prefix*` wildcards allowed)
        #[arg(long = "allowed-models", value_delimiter = ',', value_name = "MODEL")]
        allowed_models: Vec<String>,
        /// Rate limit window mode: fixed or sliding
        #[arg(long = "window-mode", value_name = "fixed|sliding")]
        window_mode: Option<String>,
        /// Rate limit requests per minute
        #[arg(long = "rpm", value_name = "N")]
        rpm: Option<u64>,
        /// Rate limit requests per hour
        #[arg(long = "rph", value_name = "N")]
        rph: Option<u64>,
        /// Rate limit requests per day
        #[arg(long = "rpd", value_name = "N")]
        rpd: Option<u64>,
        /// Rate limit tokens per minute
        #[arg(long = "tpm", value_name = "N")]
        tpm: Option<u64>,
        /// Maximum concurrent in-flight requests (required for queue options)
        #[arg(long = "max-concurrent", value_name = "N")]
        max_concurrent: Option<u32>,
        /// Maximum queued requests while concurrency is saturated
        #[arg(long = "queue-size", value_name = "N")]
        queue_size: Option<u32>,
        /// Maximum queue wait in milliseconds
        #[arg(long = "queue-timeout-ms", value_name = "MS")]
        queue_timeout_ms: Option<u64>,
    },
    /// Update a plugin gateway API key (omitted fields keep their value)
    Update {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        remark: Option<String>,
        /// Replace the channel restriction (repeat or comma-separate)
        #[arg(long = "channel", value_delimiter = ',', conflicts_with = "clear_channels")]
        channels: Vec<String>,
        /// Clear the channel restriction (allow every channel)
        #[arg(long, conflicts_with_all = ["channels", "channel_scope"])]
        clear_channels: bool,
        /// Model channel scope: all, selected or none
        #[arg(
            long = "channel-scope",
            value_enum,
            value_name = "all|selected|none",
            conflicts_with = "clear_channels"
        )]
        channel_scope: Option<ApiKeyScope>,
        /// Replace the MCP tool restriction (repeat or comma-separate)
        #[arg(
            long = "tool",
            value_delimiter = ',',
            value_name = "MCP_TOOL",
            conflicts_with = "clear_tools"
        )]
        tools: Vec<String>,
        /// MCP tool scope: all, selected or none
        #[arg(
            long = "tool-scope",
            value_enum,
            value_name = "all|selected|none",
            conflicts_with = "clear_tools"
        )]
        tool_scope: Option<ApiKeyScope>,
        /// Clear the MCP tool restriction (allow every tool)
        #[arg(long, conflicts_with_all = ["tools", "tool_scope"])]
        clear_tools: bool,
        /// Replace the source IP restriction (repeat)
        #[arg(long = "allow-ip", value_name = "IP_OR_CIDR")]
        allow_ips: Vec<String>,
        /// Clear the source IP restriction (allow every address)
        #[arg(long, conflicts_with = "allow_ips")]
        clear_ips: bool,
        /// Maximum all-time cost in USD for this key (omit to keep the current value)
        #[arg(
            long = "max-total-cost-usd",
            value_name = "USD",
            conflicts_with = "clear_max_total_cost_usd"
        )]
        max_total_cost_usd: Option<String>,
        /// Clear the all-time cost quota
        #[arg(long = "clear-max-total-cost-usd")]
        clear_max_total_cost_usd: bool,
        /// Maximum all-time request count for this key (omit to keep the current value)
        #[arg(
            long = "max-total-requests",
            value_name = "N",
            conflicts_with = "clear_max_total_requests"
        )]
        max_total_requests: Option<u64>,
        /// Clear the all-time request quota
        #[arg(long = "clear-max-total-requests")]
        clear_max_total_requests: bool,
        /// Expiration time (RFC3339; omit to keep the current value)
        #[arg(long = "expires-at", value_name = "RFC3339", conflicts_with = "clear_expires_at")]
        expires_at: Option<String>,
        /// Clear the expiration (the key never expires)
        #[arg(long = "clear-expires-at", conflicts_with = "expires_at")]
        clear_expires_at: bool,
        /// Replace the model allowlist (repeat or comma-separate; `prefix*` wildcards allowed)
        #[arg(
            long = "allowed-models",
            value_delimiter = ',',
            value_name = "MODEL",
            conflicts_with = "clear_allowed_models"
        )]
        allowed_models: Vec<String>,
        /// Clear the model allowlist (allow every model)
        #[arg(long = "clear-allowed-models", conflicts_with = "allowed_models")]
        clear_allowed_models: bool,
        /// Rate limit window mode: fixed or sliding
        #[arg(long = "window-mode", value_name = "fixed|sliding", conflicts_with = "clear_rate_limit")]
        window_mode: Option<String>,
        /// Rate limit requests per minute
        #[arg(long = "rpm", value_name = "N", conflicts_with = "clear_rate_limit")]
        rpm: Option<u64>,
        /// Rate limit requests per hour
        #[arg(long = "rph", value_name = "N", conflicts_with = "clear_rate_limit")]
        rph: Option<u64>,
        /// Rate limit requests per day
        #[arg(long = "rpd", value_name = "N", conflicts_with = "clear_rate_limit")]
        rpd: Option<u64>,
        /// Rate limit tokens per minute
        #[arg(long = "tpm", value_name = "N", conflicts_with = "clear_rate_limit")]
        tpm: Option<u64>,
        /// Maximum concurrent in-flight requests (required for queue options)
        #[arg(
            long = "max-concurrent",
            value_name = "N",
            conflicts_with = "clear_rate_limit"
        )]
        max_concurrent: Option<u32>,
        /// Maximum queued requests while concurrency is saturated
        #[arg(long = "queue-size", value_name = "N", conflicts_with = "clear_rate_limit")]
        queue_size: Option<u32>,
        /// Maximum queue wait in milliseconds
        #[arg(
            long = "queue-timeout-ms",
            value_name = "MS",
            conflicts_with = "clear_rate_limit"
        )]
        queue_timeout_ms: Option<u64>,
        /// Clear the rate limit configuration
        #[arg(long = "clear-rate-limit")]
        clear_rate_limit: bool,
    },
    /// Enable one plugin gateway API key
    Enable { id: String },
    /// Disable one plugin gateway API key
    Disable { id: String },
    /// Rotate a plugin gateway API key's secret
    Rotate { id: String },
    /// Delete a plugin gateway API key
    Delete { id: String },
    /// Show request count, token usage and cost for one key
    Usage {
        id: String,
        /// Usage window: today, last_7_days, last_30_days or all
        #[arg(long, default_value = "all")]
        range: String,
    },
    /// Show live rate limit counters and quota status for one key
    LimitStatus { id: String },
    /// Reset one key's live rate limit counters
    ResetRateLimit { id: String },
    /// Inspect and manage gateway IP bans (brute-force protection)
    IpBans {
        #[command(subcommand)]
        command: PluginApiKeyIpBansCommand,
    },
}

/// Subcommands of `aitoolbox plugin api-keys ip-bans`.
#[derive(Debug, Subcommand)]
pub enum PluginApiKeyIpBansCommand {
    /// List active IP bans and the current brute-force policy (read-only)
    List,
    /// Update the gateway brute-force IP ban policy (partial patch)
    #[command(group(
        ArgGroup::new("ip_ban_policy_change")
            .required(true)
            .multiple(true)
            .args([
                "enabled",
                "threshold",
                "window_secs",
                "ban_minutes",
                "exempt_loopback",
                "json_body",
            ])
    ))]
    Policy {
        /// Enable or disable brute-force IP banning
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: Option<bool>,
        /// Failed authentication attempts before an IP is banned
        #[arg(long, value_name = "N")]
        threshold: Option<u32>,
        /// Sliding failure-count window in seconds
        #[arg(long = "window-secs", value_name = "SECS")]
        window_secs: Option<u64>,
        /// Ban duration in minutes
        #[arg(long = "ban-minutes", value_name = "MINS")]
        ban_minutes: Option<u64>,
        /// Exempt loopback addresses from banning
        #[arg(long = "exempt-loopback", value_name = "true|false", action = clap::ArgAction::Set)]
        exempt_loopback: Option<bool>,
        /// Policy patch JSON object (inline JSON, file path or - for stdin); mutually exclusive with the flags above
        #[arg(
            long,
            value_name = "JSON|PATH|-",
            conflicts_with_all = [
                "enabled",
                "threshold",
                "window_secs",
                "ban_minutes",
                "exempt_loopback",
            ]
        )]
        json_body: Option<String>,
        /// Accepted for non-interactive use; desktop approval is still required
        #[arg(long)]
        yes: bool,
    },
    /// Manually ban one IP address (default: 60 minutes)
    Ban {
        ip: String,
        /// Ban duration in minutes (default: 60; 0 also means permanent)
        #[arg(long = "duration-minutes", value_name = "MINS")]
        duration_minutes: Option<u64>,
        /// Ban the IP permanently (sends durationMinutes: 0)
        #[arg(long, conflicts_with = "duration_minutes")]
        permanent: bool,
        /// Optional reason shown in the ban list
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// Accepted for non-interactive use; desktop approval is still required
        #[arg(long)]
        yes: bool,
    },
    /// Remove one IP ban
    Unban {
        ip: String,
        /// Accepted for non-interactive use; desktop approval is still required
        #[arg(long)]
        yes: bool,
    },
    /// Clear every active IP ban
    Clear {
        /// Accepted for non-interactive use; desktop approval is still required
        #[arg(long)]
        yes: bool,
    },
}

/// Subcommands of `aitoolbox plugin checkin`.
#[derive(Debug, Subcommand)]
pub enum PluginCheckinCommand {
    /// Show the check-in snapshot: today's progress, plans and next run
    Status,
    /// Turn the whole check-in schedule on or off
    SetEnabled {
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: bool,
    },
    /// Create a check-in plan, or update one when --id is given
    PlanUpsert {
        /// Update this plan id instead of creating a new plan (switches POST to PUT)
        #[arg(long)]
        id: Option<String>,
        /// Plan display name (default: empty)
        #[arg(long)]
        name: Option<String>,
        /// Window start time in HH:mm (default: 07:00)
        #[arg(long, value_name = "HH:mm")]
        start: Option<String>,
        /// Window end time in HH:mm (default: 07:30)
        #[arg(long, value_name = "HH:mm")]
        end: Option<String>,
        /// Provider channel, optionally with a custom start time: PROVIDER_ID[=HH:mm] (repeatable)
        #[arg(long = "provider", value_name = "PROVIDER_ID[=HH:mm]")]
        providers: Vec<String>,
        /// Enable or disable the plan (defaults to enabled on create)
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
        enabled: Option<bool>,
        /// Full plan JSON input (file path or - for stdin); mutually exclusive with --name/--start/--end/--provider/--enabled
        #[arg(
            long,
            value_name = "PATH|-",
            conflicts_with_all = ["name", "start", "end", "providers", "enabled"]
        )]
        json_body: Option<String>,
    },
    /// Enable one check-in plan
    PlanEnable { id: String },
    /// Disable one check-in plan
    PlanDisable { id: String },
    /// Delete one check-in plan
    PlanDelete { id: String },
    /// Run one check-in plan now and wait for its result
    PlanRun { id: String },
    /// Update check-in retry rules (partial patch; omitted fields keep stored values)
    #[command(group(
        ArgGroup::new("retry_change")
            .required(true)
            .multiple(true)
            .args([
                "auto_retry",
                "delay_minutes",
                "max_retries",
                "fixed_retry",
                "fixed_times",
                "clear_fixed_times",
                "json_body",
            ])
    ))]
    Retry {
        /// Enable or disable automatic delayed retries
        #[arg(long = "auto-retry", value_name = "true|false", action = clap::ArgAction::Set)]
        auto_retry: Option<bool>,
        /// Delay between automatic retries in minutes (5..=720)
        #[arg(long = "delay-minutes", value_name = "N")]
        delay_minutes: Option<u32>,
        /// Maximum automatic retries per account per day (1..=20)
        #[arg(long = "max-retries", value_name = "N")]
        max_retries: Option<u32>,
        /// Enable or disable fixed daily retry slots
        #[arg(long = "fixed-retry", value_name = "true|false", action = clap::ArgAction::Set)]
        fixed_retry: Option<bool>,
        /// Fixed daily retry time in HH:mm (repeatable)
        #[arg(long = "fixed-time", value_name = "HH:mm", conflicts_with = "clear_fixed_times")]
        fixed_times: Vec<String>,
        /// Clear all fixed daily retry times
        #[arg(long = "clear-fixed-times")]
        clear_fixed_times: bool,
        /// Retry patch JSON (file path or - for stdin); mutually exclusive with the flags above
        #[arg(
            long,
            value_name = "PATH|-",
            conflicts_with_all = [
                "auto_retry",
                "delay_minutes",
                "max_retries",
                "fixed_retry",
                "fixed_times",
                "clear_fixed_times",
            ]
        )]
        json_body: Option<String>,
    },
    /// List check-in run history (newest first)
    Runs {
        /// Time window: all, today, 7d or 30d
        #[arg(long, value_name = "all|today|7d|30d")]
        range: Option<String>,
        /// Filter by provider (channel) id
        #[arg(long)]
        provider: Option<String>,
        /// Filter by trigger source: scheduled, retry or manual
        #[arg(long, value_name = "scheduled|retry|manual")]
        source: Option<String>,
        /// Filter by outcome: claimed, done, ineligible, inactive, captcha, action_required or failed
        #[arg(long)]
        outcome: Option<String>,
        /// Search account, provider, plan or message text
        #[arg(long)]
        search: Option<String>,
        /// Maximum records to return (1..=1000)
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Delete all check-in run records
    RunsClear,
}

/// Partial update flags for `plugin settings`. No flag (and no `--json-body`)
/// reads the current settings instead of writing.
#[derive(Debug, Args, Clone)]
pub struct PluginSettingsFields {
    /// Explicit Bun executable path
    #[arg(long, value_name = "PATH", conflicts_with = "clear_bun_path")]
    pub bun_path: Option<String>,
    /// Clear the explicit Bun executable path and fall back to discovery
    #[arg(long)]
    pub clear_bun_path: bool,
    /// Explicit Node.js executable path used by reader workers
    #[arg(long, value_name = "PATH", conflicts_with = "clear_node_path")]
    pub node_path: Option<String>,
    /// Clear the explicit Node.js executable path and fall back to discovery
    #[arg(long)]
    pub clear_node_path: bool,
    /// npm registry URL
    #[arg(long, value_name = "URL", conflicts_with = "china_mirror")]
    pub npm_registry: Option<String>,
    /// Use the China npmmirror registry (true) or the official npm registry (false)
    #[arg(long, value_name = "true|false")]
    pub china_mirror: Option<bool>,
    /// Route market and npm requests through the app proxy
    #[arg(long, value_name = "true|false")]
    pub follow_app_proxy: Option<bool>,
    /// Enable background auto-updates
    #[arg(long, value_name = "true|false")]
    pub auto_update: Option<bool>,
    /// Auto-update interval in hours (clamped to 1..=720 by the backend)
    #[arg(long, value_name = "HOURS")]
    pub auto_update_interval: Option<u32>,
    /// Largest file a reader may read, in MiB (0 = unlimited, or 16..=4096)
    #[arg(long, value_name = "MB")]
    pub reader_max_file_mb: Option<u64>,
    /// Total budget for one reader job, in seconds (0 = unlimited, or 60..=7200)
    #[arg(long, value_name = "SECS")]
    pub reader_job_timeout_secs: Option<u64>,
    /// Reader inter-frame silence timeout in seconds (10..=600)
    #[arg(long, value_name = "SECS")]
    pub reader_idle_timeout_secs: Option<u64>,
    /// Stop the Bun plugin host after it has been idle for the configured minutes
    #[arg(long, value_name = "true|false")]
    pub host_idle_sleep: Option<bool>,
    /// Idle minutes before the Bun plugin host sleeps (1..=1440)
    #[arg(long, value_name = "MINUTES")]
    pub host_idle_sleep_minutes: Option<u64>,
    /// Full settings patch JSON (file path or - for stdin)
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ReaderCommand {
    /// List read-only source readers declared by installed plugins
    List,
    /// Run one explicit read-only probe (initialize + optional discovery)
    Probe {
        #[arg(long)]
        plugin_id: String,
        #[arg(long)]
        reader_id: String,
        #[arg(long)]
        tool: Option<String>,
        #[arg(long)]
        source_kind: Option<String>,
        /// Maximum sample entries returned by the probe
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Probe a reader runtime executable with `--version` (read-only)
    RuntimeProbe {
        /// Runtime to probe (`node` or `bun`)
        runtime: String,
        /// Explicit executable path; omit to resolve the system/managed runtime
        #[arg(long)]
        path: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CliCommand {
    /// List all 16 built-in CLIs and their capabilities
    List,
    /// Show the resolved root/config/prompt paths of one CLI
    Paths {
        #[arg(long)]
        cli: String,
    },
}

#[derive(Debug, Args, Clone)]
pub struct ProviderFields {
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long)]
    pub base_url: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    /// Read the API key from this environment variable (never from argv)
    #[arg(long, value_name = "ENV", conflicts_with = "api_key_stdin")]
    pub api_key_env: Option<String>,
    /// Read the API key from stdin
    #[arg(long, conflicts_with = "api_key_env")]
    pub api_key_stdin: bool,
    /// Enable or disable automatic upstream model discovery for this provider
    /// (custom Codex providers only; other CLIs and the official Codex
    /// subscription are rejected with 400 unsupported)
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set)]
    pub model_discovery: Option<bool>,
    /// Full native provider JSON (file path or - for stdin)
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ProviderCommand {
    List {
        #[arg(long)]
        cli: String,
    },
    Get {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
    },
    Create {
        #[arg(long)]
        cli: String,
        #[command(flatten)]
        fields: ProviderFields,
    },
    Update {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
        #[command(flatten)]
        fields: ProviderFields,
    },
    Delete {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
    },
    Apply {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        model: Option<String>,
    },
    Test {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
    },
    FetchModels {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModelCommand {
    List {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        provider: String,
    },
    Add {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        provider: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: Option<String>,
    },
    Delete {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        provider: String,
        #[arg(long)]
        id: String,
    },
    /// Change the default model of a provider
    Default {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        provider: String,
        #[arg(long)]
        id: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ConfigMode {
    Patch,
    Replace,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    Get {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        scope: Option<String>,
    },
    Set {
        #[arg(long)]
        cli: String,
        /// JSON/TOML/YAML file, or - for stdin
        #[arg(long, value_name = "PATH|-")]
        file: String,
        #[arg(long, value_enum, default_value_t = ConfigMode::Patch)]
        mode: ConfigMode,
        #[arg(long)]
        root_dir: Option<String>,
        #[arg(long)]
        clear_root_dir: bool,
        #[arg(long)]
        scope: Option<String>,
    },
    /// Re-import the config from the CLI's current file
    Extract {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        scope: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PromptCommand {
    List {
        #[arg(long)]
        cli: String,
    },
    Create {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        name: String,
        /// Prompt content file, or - for stdin
        #[arg(long, value_name = "PATH|-")]
        content_file: String,
    },
    Update {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_name = "PATH|-")]
        content_file: Option<String>,
    },
    Delete {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
    },
    Apply {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: String,
    },
    /// Remove the currently applied prompt (or the one passed with --id)
    Disable {
        #[arg(long)]
        cli: String,
        #[arg(long)]
        id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum TakeoverMode {
    Single,
    Failover,
    Aggregate,
}

#[derive(Debug, Subcommand)]
pub enum GatewayCommand {
    Status,
    Start,
    Stop,
    Restart,
    Logs {
        #[arg(long, default_value_t = 0)]
        page: u32,
        #[arg(long, default_value_t = 20)]
        limit: u32,
        #[arg(long)]
        only_failed: bool,
        #[arg(long)]
        cli: Option<String>,
    },
    Health,
    ResetHealth,
    /// Explain the proxy <-> native session dedupe over recent session rows (read-only)
    DedupeDiagnose {
        /// Only inspect rows for this CLI key (built-in tool name/alias or agent:<id>)
        #[arg(long)]
        cli: Option<String>,
        /// How many most-recent session rows to inspect (1..=100)
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// Show every gateway-managed CLI and its takeover state
    Clis,
    /// Switch the primary provider of a CLI already managed by the gateway
    Switch {
        #[arg(long)]
        cli: String,
        /// Provider id to make primary
        #[arg(long)]
        provider: String,
    },
    /// Route a CLI through the gateway
    Engage {
        #[arg(long)]
        cli: String,
        #[arg(long, value_enum, default_value_t = TakeoverMode::Single)]
        mode: TakeoverMode,
        #[arg(long = "provider")]
        provider_ids: Vec<String>,
        #[arg(long)]
        separator: Option<String>,
    },
    Restore {
        #[arg(long)]
        cli: String,
    },
    /// Read the gateway settings, or update them with --json-body
    Settings {
        /// Partial gateway settings patch JSON (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PrivacyCommand {
    /// Read the privacy settings, or update them with --json-body
    Settings {
        /// Partial privacy settings patch JSON (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PricingCommand {
    /// List global model pricing rows
    List {
        /// Filter by model id or display name (case-insensitive contains)
        #[arg(long)]
        query: Option<String>,
    },
    /// Resolve the effective price for one model id
    Resolve {
        model_id: String,
    },
    /// Insert or update one global model pricing row
    Set {
        /// Model id (required unless --json-body carries it)
        #[arg(long)]
        model_id: Option<String>,
        /// Display name (defaults to the model id)
        #[arg(long)]
        display_name: Option<String>,
        /// Input price per million tokens in USD
        #[arg(long, value_name = "USD")]
        input: Option<String>,
        /// Output price per million tokens in USD
        #[arg(long, value_name = "USD")]
        output: Option<String>,
        /// Cache-read price per million tokens in USD (default 0)
        #[arg(long, value_name = "USD")]
        cache_read: Option<String>,
        /// Cache-write price per million tokens in USD (default 0)
        #[arg(long, value_name = "USD")]
        cache_write: Option<String>,
        /// Full pricing JSON (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// Delete one global model pricing row
    Delete {
        model_id: String,
    },
    /// Sync the official pricing list (insert missing rows only)
    Sync,
}

#[derive(Debug, Subcommand)]
pub enum CatalogCommand {
    /// Show current models.dev catalog source, timestamp, and counts
    Status,
    /// Sync the latest model catalog from models.dev (refreshes backend indexes)
    Sync,
}

#[derive(Debug, Subcommand)]
pub enum SkillsCommand {
    /// List managed Skills
    List,
    /// Update one managed Skill from its source
    Update {
        /// Managed Skill ID (from `aitoolbox skills list`)
        id: String,
    },
}

/// Subcommands of `aitoolbox ui-storage` (alias `local-storage`).
#[derive(Debug, Subcommand)]
pub enum UiStorageCommand {
    /// List window.localStorage keys (and value previews unless --keys-only)
    List {
        /// Only include keys that start with this prefix
        #[arg(long)]
        prefix: Option<String>,
        /// Return only key names and sizes, without values
        #[arg(long)]
        keys_only: bool,
    },
    /// Read one window.localStorage value
    Get {
        /// Storage key
        key: String,
    },
    /// Set one window.localStorage value
    Set {
        /// Storage key
        key: String,
        /// Literal string value
        #[arg(long, allow_hyphen_values = true)]
        value: Option<String>,
        /// Read the value from stdin (trailing CR/LF trimmed)
        #[arg(long, conflicts_with = "value")]
        value_stdin: bool,
        /// JSON value stored as a compact JSON string
        #[arg(
            long,
            value_name = "JSON",
            allow_hyphen_values = true,
            conflicts_with_all = ["value", "value_stdin"]
        )]
        json_value: Option<String>,
    },
    /// Delete one window.localStorage key
    Delete {
        /// Storage key
        key: String,
    },
    /// Clear window.localStorage keys by prefix, or everything with --all
    Clear {
        /// Only remove keys that start with this non-empty prefix
        #[arg(long, conflicts_with = "all")]
        prefix: Option<String>,
        /// Remove every key in window.localStorage
        #[arg(long, conflicts_with = "prefix")]
        all: bool,
    },
}

/// Fields for `aitoolbox mcp create`. `--json-body` is the base object and
/// explicit flags override the matching fields on it.
#[derive(Debug, Args, Clone)]
pub struct McpCreateFields {
    /// MCP server display name
    #[arg(long)]
    pub name: Option<String>,
    /// Transport type: stdio, http or sse
    #[arg(long = "type", value_name = "TYPE")]
    pub server_type: Option<String>,
    /// Stdio command written into server_config.command
    #[arg(long, value_name = "COMMAND")]
    pub command: Option<String>,
    /// Stdio command argument written into server_config.args (repeatable)
    #[arg(long = "arg", value_name = "ARG", allow_hyphen_values = true)]
    pub args: Vec<String>,
    /// HTTP/SSE endpoint URL written into server_config.url
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Tool key enabled for this server (repeatable)
    #[arg(long = "tool", value_name = "TOOL")]
    pub tools: Vec<String>,
    /// Free-form description
    #[arg(long)]
    pub description: Option<String>,
    /// Server tag (repeatable)
    #[arg(long = "tag", value_name = "TAG")]
    pub tags: Vec<String>,
    /// Per-server OpenCode timeout in milliseconds (positive integer)
    #[arg(long = "timeout", value_name = "MS")]
    pub timeout: Option<i64>,
    /// Full MCP server JSON object (file path or - for stdin); use this for
    /// env vars and headers so secrets never appear in argv
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
    /// Internal shadow of the global request `--timeout` flag so this
    /// subcommand's `--timeout` can mean the per-server timeout instead. Pass
    /// the request timeout before `mcp` (`aitoolbox --timeout N mcp ...`).
    #[arg(long = "mcp-request-timeout", id = "request_timeout", hide = true, value_name = "SECONDS")]
    pub request_timeout: Option<u64>,
}

/// Fields for `aitoolbox mcp update`. Every flag is optional; omitted fields
/// keep their stored value. `--json-body` is the base object and explicit
/// flags override the matching fields on it.
#[derive(Debug, Args, Clone)]
pub struct McpUpdateFields {
    /// MCP server display name
    #[arg(long)]
    pub name: Option<String>,
    /// Transport type: stdio, http or sse
    #[arg(long = "type", value_name = "TYPE")]
    pub server_type: Option<String>,
    /// Stdio command written into server_config.command
    #[arg(long, value_name = "COMMAND")]
    pub command: Option<String>,
    /// Stdio command argument written into server_config.args (repeatable, replaces the list)
    #[arg(long = "arg", value_name = "ARG", allow_hyphen_values = true)]
    pub args: Vec<String>,
    /// HTTP/SSE endpoint URL written into server_config.url
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// Tool key enabled for this server (repeatable, replaces the list)
    #[arg(long = "tool", value_name = "TOOL")]
    pub tools: Vec<String>,
    /// Clear all enabled tools
    #[arg(long, conflicts_with = "tools")]
    pub clear_tools: bool,
    /// Free-form description (empty string clears it)
    #[arg(long)]
    pub description: Option<String>,
    /// Server tag (repeatable, replaces the list)
    #[arg(long = "tag", value_name = "TAG")]
    pub tags: Vec<String>,
    /// Clear all tags
    #[arg(long, conflicts_with = "tags")]
    pub clear_tags: bool,
    /// Per-server OpenCode timeout in milliseconds (positive integer)
    #[arg(long = "timeout", value_name = "MS")]
    pub timeout: Option<i64>,
    /// Clear the per-server timeout
    #[arg(long, conflicts_with = "timeout")]
    pub clear_timeout: bool,
    /// Partial MCP server JSON object (file path or - for stdin); use this for
    /// env vars and headers so secrets never appear in argv
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
    /// Internal shadow of the global request `--timeout` flag so this
    /// subcommand's `--timeout` can mean the per-server timeout instead. Pass
    /// the request timeout before `mcp` (`aitoolbox --timeout N mcp ...`).
    #[arg(long = "mcp-request-timeout", id = "request_timeout", hide = true, value_name = "SECONDS")]
    pub request_timeout: Option<u64>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum McpCommand {
    /// List MCP servers (secrets masked)
    List,
    /// Show one MCP server (secrets masked)
    Get {
        /// MCP server ID (from `aitoolbox mcp list`)
        id: String,
    },
    /// List tools that support MCP
    Tools,
    /// Create an MCP server
    Create {
        #[command(flatten)]
        fields: McpCreateFields,
    },
    /// Update an MCP server (omitted fields keep their stored value)
    Update {
        /// MCP server ID
        id: String,
        #[command(flatten)]
        fields: McpUpdateFields,
    },
    /// Delete an MCP server
    Delete {
        /// MCP server ID
        id: String,
    },
    /// Enable an MCP tool binding for a server
    EnableTool {
        /// MCP server ID
        id: String,
        /// Tool key to enable
        #[arg(long, value_name = "TOOL")]
        tool: String,
    },
    /// Disable an MCP tool binding for a server
    DisableTool {
        /// MCP server ID
        id: String,
        /// Tool key to disable
        #[arg(long, value_name = "TOOL")]
        tool: String,
    },
    /// Re-enable a management-disabled MCP server
    Enable {
        /// MCP server ID
        id: String,
        /// Restore the tool bindings recorded when the server was disabled
        #[arg(long, conflicts_with = "tool")]
        restore_previous: bool,
        /// Explicit tool keys to bind after enabling (repeatable)
        #[arg(long = "tool", value_name = "TOOL")]
        tool: Vec<String>,
    },
    /// Disable an MCP server and remove it from all tools
    Disable {
        /// MCP server ID
        id: String,
    },
    /// Sync MCP servers to one tool, or to every enabled tool
    Sync {
        /// Only sync to this tool key
        #[arg(long, value_name = "TOOL")]
        tool: Option<String>,
    },
    /// Scan installed tools for importable MCP servers
    Scan,
    /// Import MCP servers from a tool's config
    Import {
        /// Source tool key (or `cc_switch`)
        #[arg(long, value_name = "TOOL")]
        tool: String,
        /// Enable each imported server for this AI Toolbox tool (repeatable)
        #[arg(long = "target-tool", value_name = "TOOL")]
        target_tool: Vec<String>,
        /// Ignore CC Switch enabled_* markers when importing from `cc_switch`
        #[arg(long)]
        no_follow_cc_switch_marks: bool,
    },
}

/// Partial model-route fields. Every flag is optional; `--json-body` is the
/// base object and any explicit flag overrides the same field in it.
#[derive(Debug, Args, Clone)]
pub struct RouteFields {
    /// Public model id routed by this entry
    #[arg(long)]
    pub model_id: Option<String>,
    /// Display name shown in the model catalog
    #[arg(long)]
    pub display_name: Option<String>,
    /// Developer / vendor label
    #[arg(long)]
    pub developer: Option<String>,
    /// Model type: chat, embedding, rerank, image, video, audio, systemone or decisions
    #[arg(long)]
    pub model_type: Option<String>,
    #[arg(long)]
    pub remark: Option<String>,
    /// Load-balancer strategy: default, adaptive, weighted_round_robin or failover
    #[arg(long)]
    pub strategy: Option<String>,
    /// Sticky mode: default, disabled, prefer_previous_channel or prefer_previous_within_priority
    #[arg(long)]
    pub sticky_mode: Option<String>,
    /// Whether the route is enabled
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub enabled: Option<bool>,
    /// Full route JSON (file path or - for stdin)
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum RouteCommand {
    /// List model routes
    List,
    /// Show one model route by id or public model id
    Get {
        id: String,
    },
    /// Create a model route
    Create {
        #[command(flatten)]
        fields: RouteFields,
    },
    /// Update a model route (omitted fields keep their stored value)
    Update {
        id: String,
        #[command(flatten)]
        fields: RouteFields,
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    /// Delete a model route
    Delete {
        id: String,
    },
    /// Bulk-import model routes from a JSON array or { items, mergeExisting }
    Import {
        /// JSON array or object (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: String,
        #[arg(long)]
        merge_existing: bool,
    },
    /// Set or clear the request condition gate on one route target
    SetWhen {
        /// Route record id
        id: String,
        /// Target id within the route
        #[arg(long)]
        target: String,
        /// Enable or disable the condition gate (defaults to true when --cond is given)
        #[arg(long, value_name = "true|false", action = clap::ArgAction::Set, conflicts_with = "clear")]
        enabled: Option<bool>,
        /// Group logic when using --cond: and or or (default: and)
        #[arg(long, value_name = "and|or", conflicts_with_all = ["clear", "json_body"])]
        logic: Option<String>,
        /// Repeatable leaf condition in <field>:<op>:<value> form
        /// (e.g. prompt_tokens:lt:4000, has_image:eq:true, daily_time:within:22:00-06:00, request_header.User-Agent:contains:claude)
        #[arg(long = "cond", value_name = "FIELD:OP:VALUE", conflicts_with_all = ["clear", "json_body"])]
        conditions: Vec<String>,
        /// Clear the condition gate on this target
        #[arg(long, conflicts_with_all = ["enabled", "logic", "conditions", "json_body"])]
        clear: bool,
        /// Full `when` JSON object (or `{ "when": ... }` wrapper; file path or - for stdin)
        #[arg(long, value_name = "PATH|-", conflicts_with_all = ["clear", "logic", "conditions"])]
        json_body: Option<String>,
    },
    /// Read the model router policy, or update it with flags / --json-body
    Settings {
        /// Load-balancer strategy: adaptive, weighted_round_robin or failover
        #[arg(long)]
        strategy: Option<String>,
        /// Sticky mode: disabled, prefer_previous_channel or prefer_previous_within_priority
        #[arg(long)]
        sticky_mode: Option<String>,
        /// Sticky binding TTL in seconds
        #[arg(long, value_name = "SECS")]
        sticky_ttl: Option<u64>,
        /// Full settings patch JSON (file path or - for stdin)
        #[arg(long, value_name = "PATH|-")]
        json_body: Option<String>,
    },
    /// List live model router sticky sessions (read-only)
    StickyList {
        /// Only list sessions bound to this public model id
        #[arg(long)]
        model: Option<String>,
    },
    /// Rebind one live sticky session to another target of its route
    StickyRebind {
        /// Sticky session key (from `aitoolbox route sticky-list`)
        #[arg(long)]
        session: String,
        /// Public model id the session is bound to
        #[arg(long)]
        model: String,
        /// Target id within the route
        #[arg(long)]
        target: String,
    },
    /// Delete one live sticky session
    StickyDelete {
        /// Sticky session key (from `aitoolbox route sticky-list`)
        #[arg(long)]
        session: String,
        /// Public model id the session is bound to
        #[arg(long)]
        model: String,
    },
    /// Clear live sticky sessions for one model, or every model
    StickyClear {
        /// Only clear sessions of this public model id (omit for all models)
        #[arg(long)]
        model: Option<String>,
    },
}

/// Partial custom-channel fields. API keys only enter through an environment
/// variable or stdin, never argv.
#[derive(Debug, Args, Clone)]
pub struct ChannelFields {
    #[arg(long)]
    pub name: Option<String>,
    /// Protocol: chat: openai-chat, openai-responses, anthropic, gemini;
    /// non-chat: openai-embeddings, jina-embeddings, gemini-embeddings, jina-rerank,
    /// typesafe-systemone, openai-decisions, openai-image-generation, openai-image-edit,
    /// openai-video, seedance-video, openai-audio-speech, openai-audio-transcriptions or
    /// openai-audio-translations
    #[arg(long)]
    pub protocol: Option<String>,
    #[arg(long)]
    pub base_url: Option<String>,
    /// Key scheduling strategy (round_robin by default)
    #[arg(long)]
    pub key_strategy: Option<String>,
    #[arg(long)]
    pub remark: Option<String>,
    /// Whether the channel is enabled
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub enabled: Option<bool>,
    /// Read the API key from this environment variable (never from argv)
    #[arg(long, value_name = "ENV", conflicts_with = "api_key_stdin")]
    pub api_key_env: Option<String>,
    /// Read the API key from stdin
    #[arg(long, conflicts_with = "api_key_env")]
    pub api_key_stdin: bool,
    /// Channel tags (repeatable, e.g. --tag cn --tag gpt)
    #[arg(long = "tag", value_name = "TAG")]
    pub tags: Vec<String>,
    /// Clear all tags on the channel
    #[arg(long, conflicts_with = "tags")]
    pub clear_tags: bool,
    /// Endpoint override `<protocol>[@<baseUrl>][=<path>]` (repeatable, replaces the whole endpoints list; e.g. --endpoint openai-embeddings, --endpoint jina-rerank=/v2/rerank, --endpoint seedance-video@https://ark.example.com/api/v3=/contents/generations/tasks)
    #[arg(long = "endpoint", value_name = "SPEC")]
    pub endpoints: Vec<String>,
    /// Clear all custom endpoint overrides on the channel
    #[arg(long, conflicts_with = "endpoints")]
    pub clear_endpoints: bool,
    /// Full custom-channel JSON (file path or - for stdin)
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ChannelCommand {
    /// List custom channels (keys are masked)
    List,
    /// Show one custom channel (keys are masked)
    Get {
        id: String,
    },
    /// Create a custom channel
    Create {
        #[command(flatten)]
        fields: ChannelFields,
    },
    /// Update a custom channel (omitted fields keep their stored value)
    Update {
        id: String,
        #[command(flatten)]
        fields: ChannelFields,
    },
    /// Delete a custom channel
    Delete {
        id: String,
    },
    /// Fetch the channel's upstream model list
    FetchModels {
        id: String,
    },
    /// Probe which wire protocols a custom channel supports (openai-chat / openai-responses / anthropic / gemini)
    DetectEndpoints {
        id: String,
        /// Optional model id to use for probing
        #[arg(long)]
        model: Option<String>,
    },
    /// Test one channel model through the stored credentials
    Test {
        id: String,
        #[arg(long)]
        model: String,
        /// Vendor model id when it differs from the public id
        #[arg(long)]
        api_id: Option<String>,
    },
    /// List the built-in usage query templates
    UsageTemplates,
    /// List cached custom-channel quota snapshots
    Quotas,
    /// Update a custom channel's usage query configuration
    UsageConfig {
        id: String,
        /// Usage query config patch JSON (file path, inline JSON, or - for stdin)
        #[arg(long, value_name = "PATH|JSON|-")]
        json_body: Option<String>,
        /// Read the usage query config patch from this file (or - for stdin)
        #[arg(long, value_name = "PATH|-", conflicts_with = "json_body")]
        file: Option<String>,
    },
    /// Refresh a custom channel's cached usage/quotas from the upstream
    RefreshUsage {
        id: String,
        /// Refresh only this key reference (sha256 prefix or __account__)
        #[arg(long, value_name = "KEY_REF")]
        key_ref: Option<String>,
    },
    /// Detect the best built-in usage template for a custom channel
    DetectUsage {
        id: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PersonaMode {
    Replace,
    Strict,
    Append,
    Off,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PersonaAppendPosition {
    Prepend,
    Append,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PersonaScopeMode {
    All,
    Include,
    Exclude,
}

/// How the active persona takes effect. `gateway_only` is the safe default:
/// only gateway traffic is rewritten and CLI prompt files stay untouched.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PersonaApplyTarget {
    #[value(name = "gateway_only")]
    GatewayOnly,
    #[value(name = "gateway_and_prompts")]
    GatewayAndPrompts,
}

impl PersonaApplyTarget {
    pub fn as_api_str(self) -> &'static str {
        match self {
            PersonaApplyTarget::GatewayOnly => "gateway_only",
            PersonaApplyTarget::GatewayAndPrompts => "gateway_and_prompts",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PersonaImportKind {
    Github,
    #[value(name = "local_dir")]
    LocalDir,
    #[value(name = "agent_purge")]
    AgentPurge,
    Markdown,
}

impl PersonaImportKind {
    pub fn as_api_str(self) -> &'static str {
        match self {
            PersonaImportKind::Github => "github",
            PersonaImportKind::LocalDir => "local_dir",
            PersonaImportKind::AgentPurge => "agent_purge",
            PersonaImportKind::Markdown => "markdown",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PersonaTargetKind {
    Gateway,
    Prompt,
}

/// Create fields: `--body` and `--file` are alternative body sources; a
/// `--json-body` record may also supply `body` (flags win).
#[derive(Debug, Args, Clone)]
pub struct PersonaCreateFields {
    /// Persona id (letters, digits, '.', '_' or '-')
    #[arg(long)]
    pub id: String,
    /// Display name
    #[arg(long)]
    pub name: String,
    #[arg(long)]
    pub description: Option<String>,
    /// Persona body text
    #[arg(long, value_name = "TEXT", conflicts_with = "file")]
    pub body: Option<String>,
    /// Read the persona body from this file (or - for stdin)
    #[arg(long, value_name = "PATH|-", conflicts_with = "body")]
    pub file: Option<String>,
    /// Comma-separated tool globs; empty or * means any tool
    #[arg(long, value_name = "A,B")]
    pub harness: Option<String>,
    /// Comma-separated model globs; empty or * means any model
    #[arg(long, value_name = "A,B")]
    pub model: Option<String>,
    /// Sort order used when listing and matching personas
    #[arg(long, value_name = "N")]
    pub order: Option<i64>,
    /// Full persona record JSON (file path or - for stdin)
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

/// Update fields: omitted fields keep their stored value.
#[derive(Debug, Args, Clone)]
pub struct PersonaUpdateFields {
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long)]
    pub description: Option<String>,
    /// Persona body text
    #[arg(long, value_name = "TEXT", conflicts_with = "file")]
    pub body: Option<String>,
    /// Read the persona body from this file (or - for stdin)
    #[arg(long, value_name = "PATH|-", conflicts_with = "body")]
    pub file: Option<String>,
    /// Comma-separated tool globs; empty or * means any tool
    #[arg(long, value_name = "A,B")]
    pub harness: Option<String>,
    /// Comma-separated model globs; empty or * means any model
    #[arg(long, value_name = "A,B")]
    pub model: Option<String>,
    /// Sort order used when listing and matching personas
    #[arg(long, value_name = "N")]
    pub order: Option<i64>,
    /// Full persona patch JSON (file path or - for stdin)
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

/// Partial persona settings. No flag (and no `--json-body`) reads the current
/// settings instead of writing.
#[derive(Debug, Args, Clone)]
pub struct PersonaSettingsFields {
    /// Enable or disable the persona engine
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub enabled: Option<bool>,
    /// Active persona id
    #[arg(long, value_name = "ID")]
    pub active: Option<String>,
    /// How the active persona takes effect (default gateway_only)
    #[arg(long, value_enum, value_name = "gateway_only|gateway_and_prompts")]
    pub apply_target: Option<PersonaApplyTarget>,
    /// Comma-separated CLI prompt targets kept in sync (an empty string clears the list)
    #[arg(long, value_name = "A,B")]
    pub sync_prompt_clis: Option<String>,
    /// Default rewrite mode
    #[arg(long, value_enum, value_name = "replace|strict|append|off")]
    pub mode: Option<PersonaMode>,
    /// Where an appended persona goes
    #[arg(long, value_enum, value_name = "prepend|append")]
    pub append_position: Option<PersonaAppendPosition>,
    /// Gateway target scope mode
    #[arg(long, value_enum, value_name = "all|include|exclude")]
    pub scope_mode: Option<PersonaScopeMode>,
    /// Comma-separated gateway target keys
    #[arg(long, value_name = "A,B")]
    pub scope_targets: Option<String>,
    /// Skip subagent requests
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub skip_subagents: Option<bool>,
    /// Show the persona switcher in the tray
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub show_in_tray: Option<bool>,
    /// GitHub mirror base URL (an empty string clears the stored mirror)
    #[arg(long, value_name = "URL")]
    pub github_mirror: Option<String>,
    /// Full settings patch JSON (file path or - for stdin)
    #[arg(long, value_name = "PATH|-")]
    pub json_body: Option<String>,
}

#[derive(Debug, Args, Clone)]
pub struct PersonaImportFields {
    /// Import source kind
    #[arg(long, value_enum, default_value_t = PersonaImportKind::Github)]
    pub kind: PersonaImportKind,
    /// GitHub repository/URL or mirror-wrapped URL
    #[arg(long)]
    pub source: Option<String>,
    /// Local persona directory (kind=local_dir)
    #[arg(long)]
    pub dir: Option<String>,
    /// Markdown file, or - for stdin (kind=markdown)
    #[arg(long, value_name = "PATH|-")]
    pub file: Option<String>,
    /// Explicit persona id override
    #[arg(long)]
    pub id: Option<String>,
    /// Explicit persona name override
    #[arg(long)]
    pub name: Option<String>,
    /// GitHub mirror base URL (an empty string clears the stored mirror)
    #[arg(long, value_name = "URL")]
    pub mirror: Option<String>,
    /// Overwrite existing personas with the same id
    #[arg(long, value_name = "true|false", action = clap::ArgAction::Set)]
    pub overwrite: Option<bool>,
    /// Clear the stored GitHub mirror before importing
    #[arg(long)]
    pub clear_mirror: bool,
}

#[derive(Debug, Subcommand)]
pub enum PersonaCommand {
    /// List saved personas
    List,
    /// Show one persona
    Get {
        id: String,
    },
    /// Create a persona
    Create {
        #[command(flatten)]
        fields: PersonaCreateFields,
    },
    /// Update a persona (omitted fields keep their stored value)
    Update {
        id: String,
        #[command(flatten)]
        fields: PersonaUpdateFields,
    },
    /// Delete a persona
    Delete {
        id: String,
    },
    /// Switch the active persona (and enable the engine unless --no-enable)
    Use {
        id: String,
        /// Only switch; do not turn the persona engine on
        #[arg(long)]
        no_enable: bool,
    },
    /// Set the default rewrite mode
    Mode {
        #[arg(value_enum)]
        mode: PersonaMode,
    },
    /// Enable the persona engine
    Enable,
    /// Disable the persona engine
    Disable,
    /// Read the persona settings, or update them with flags / --json-body
    Settings {
        #[command(flatten)]
        fields: PersonaSettingsFields,
    },
    /// Import personas from GitHub, a local directory, agent-purge or markdown
    Import {
        #[command(flatten)]
        fields: PersonaImportFields,
    },
    /// Push one persona into CLI prompt presets
    Push {
        id: String,
        /// CLI key; repeat --cli or separate values with commas
        #[arg(long = "cli", required = true, value_delimiter = ',', num_args = 1..)]
        cli_keys: Vec<String>,
    },
    /// List gateway or prompt targets a persona can be bound to
    Targets {
        #[arg(long, value_enum, default_value_t = PersonaTargetKind::Gateway)]
        kind: PersonaTargetKind,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_tree_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_global_flags_after_the_subcommand() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "provider",
            "list",
            "--cli",
            "claude",
            "--json",
            "--timeout",
            "10",
        ])
        .unwrap();
        assert!(parsed.json);
        assert_eq!(parsed.timeout, 10);
        assert!(matches!(parsed.command, Command::Provider { .. }));
    }

    #[test]
    fn default_timeout_covers_the_desktop_approval_window() {
        let parsed = Cli::try_parse_from(["aitoolbox", "status"]).unwrap();
        assert!(
            parsed.timeout >= 120,
            "the default timeout must outlast a 60s approval wait plus overhead"
        );
    }

    #[test]
    fn parses_gateway_clis_and_switch() {
        let parsed = Cli::try_parse_from(["aitoolbox", "gateway", "clis"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Gateway {
                command: GatewayCommand::Clis
            }
        ));
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "gateway",
            "switch",
            "--cli",
            "codex",
            "--provider",
            "p1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Gateway {
                command: GatewayCommand::Switch { .. }
            }
        ));
    }

    #[test]
    fn parses_gateway_dedupe_diagnose() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "gateway", "dedupe-diagnose"]).unwrap();
        let Command::Gateway {
            command: GatewayCommand::DedupeDiagnose { cli, limit },
        } = parsed.command
        else {
            panic!("expected `gateway dedupe-diagnose`");
        };
        assert!(cli.is_none());
        assert_eq!(limit, 20);

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "gateway",
            "dedupe-diagnose",
            "--cli",
            "agent:alpha",
            "--limit",
            "50",
        ])
        .unwrap();
        let Command::Gateway {
            command: GatewayCommand::DedupeDiagnose { cli, limit },
        } = parsed.command
        else {
            panic!("expected `gateway dedupe-diagnose`");
        };
        assert_eq!(cli.as_deref(), Some("agent:alpha"));
        assert_eq!(limit, 50);
    }

    #[test]
    fn parses_plugin_settings_edit_flags() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "settings",
            "--bun-path",
            "/opt/bun",
            "--node-path",
            "/opt/node",
            "--china-mirror",
            "true",
            "--follow-app-proxy",
            "false",
            "--auto-update",
            "true",
            "--auto-update-interval",
            "6",
            "--reader-max-file-mb",
            "512",
            "--reader-job-timeout-secs",
            "0",
            "--reader-idle-timeout-secs",
            "30",
            "--host-idle-sleep",
            "true",
            "--host-idle-sleep-minutes",
            "15",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Settings {
                    fields:
                        PluginSettingsFields {
                            bun_path,
                            clear_bun_path,
                            node_path,
                            clear_node_path,
                            china_mirror,
                            follow_app_proxy,
                            auto_update,
                            auto_update_interval,
                            reader_max_file_mb,
                            reader_job_timeout_secs,
                            reader_idle_timeout_secs,
                            host_idle_sleep,
                            host_idle_sleep_minutes,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin settings`");
        };
        assert_eq!(bun_path.as_deref(), Some("/opt/bun"));
        assert!(!clear_bun_path);
        assert_eq!(node_path.as_deref(), Some("/opt/node"));
        assert!(!clear_node_path);
        assert_eq!(china_mirror, Some(true));
        assert_eq!(follow_app_proxy, Some(false));
        assert_eq!(auto_update, Some(true));
        assert_eq!(auto_update_interval, Some(6));
        assert_eq!(reader_max_file_mb, Some(512));
        assert_eq!(reader_job_timeout_secs, Some(0));
        assert_eq!(reader_idle_timeout_secs, Some(30));
        assert_eq!(host_idle_sleep, Some(true));
        assert_eq!(host_idle_sleep_minutes, Some(15));

        let parsed = Cli::try_parse_from(["aitoolbox", "plugin", "settings"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Settings { .. }
            }
        ));
    }

    #[test]
    fn parses_plugin_update_commands() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "update", "demo-id"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Update {
                    id: Some(ref id),
                    check_only: false,
                }
            } if id == "demo-id"
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "update", "--check-only"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Update {
                    id: None,
                    check_only: true,
                }
            }
        ));
    }

    #[test]
    fn parses_plugin_task_commands() {
        let parsed = Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::List
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "runs",
            "demo",
            "--limit",
            "5",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Runs { ref id, limit: 5 }
                }
            } if id == "demo"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "set",
            "demo",
            "--enable",
            "--cron",
            "*/5 * * * *",
            "--timeout-secs",
            "30",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Set {
                        ref id,
                        fields: TaskUpdateFields {
                            enable: true,
                            disable: false,
                            cron: Some(ref expr),
                            interval: None,
                            timeout_secs: Some(30),
                            ..
                        }
                    }
                }
            } if id == "demo" && expr == "*/5 * * * *"
        ));

        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "set",
            "demo",
            "--enable",
            "--disable"
        ])
        .is_err());
    }

    #[test]
    fn parses_plugin_task_create_and_set_flags() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "create",
            "--script-id",
            "demo-script",
            "--name",
            "Demo task",
            "--description",
            "Runs the demo",
            "--cron",
            "*/5 * * * *",
            "--timezone",
            "Asia/Shanghai",
            "--timeout-secs",
            "45",
            "--disabled",
            "--notify-allowed",
            "false",
            "--notify-on-failure",
            "false",
            "--max-retries",
            "3",
            "--retry-delay-minutes",
            "15",
            "--jitter-minutes",
            "10",
            "--proxy-mode",
            "profile",
            "--proxy-id",
            "office",
            "--domain",
            "example.com",
            "--domain",
            "api.example.com",
            "--value",
            "count=3",
            "--value",
            "flag=true",
            "--secret-env",
            "TOKEN=DEMO_TOKEN_ENV",
            "--secret-stdin",
            "PASSWORD",
            "--json-body",
            "task.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Create {
                            fields:
                                TaskCreateFields {
                                    script_id,
                                    name,
                                    description,
                                    cron,
                                    timezone,
                                    interval,
                                    timeout_secs,
                                    disabled,
                                    notify_allowed,
                                    notify_on_failure,
                                    max_retries,
                                    retry_delay_minutes,
                                    jitter_minutes,
                                    proxy_mode,
                                    proxy_id,
                                    domains,
                                    values,
                                    secret_envs,
                                    secret_stdin,
                                    json_body,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks create`");
        };
        assert_eq!(script_id.as_deref(), Some("demo-script"));
        assert_eq!(name.as_deref(), Some("Demo task"));
        assert_eq!(description.as_deref(), Some("Runs the demo"));
        assert_eq!(cron.as_deref(), Some("*/5 * * * *"));
        assert_eq!(timezone.as_deref(), Some("Asia/Shanghai"));
        assert_eq!(interval, None);
        assert_eq!(timeout_secs, Some(45));
        assert!(disabled);
        assert_eq!(notify_allowed, Some(false));
        assert_eq!(notify_on_failure, Some(false));
        assert_eq!(max_retries, Some(3));
        assert_eq!(retry_delay_minutes, Some(15));
        assert_eq!(jitter_minutes, Some(10));
        assert_eq!(proxy_mode.as_deref(), Some("profile"));
        assert_eq!(proxy_id.as_deref(), Some("office"));
        assert_eq!(domains, vec!["example.com", "api.example.com"]);
        assert_eq!(values, vec!["count=3", "flag=true"]);
        assert_eq!(secret_envs, vec!["TOKEN=DEMO_TOKEN_ENV"]);
        assert_eq!(secret_stdin.as_deref(), Some("PASSWORD"));
        assert_eq!(json_body.as_deref(), Some("task.json"));

        // `--cron` and `--interval` are mutually exclusive.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "create",
            "--script-id",
            "demo",
            "--name",
            "Demo",
            "--cron",
            "* * * * *",
            "--interval",
            "5",
        ])
        .is_err());

        // Plaintext secrets are never accepted through argv.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "create",
            "--script-id",
            "demo",
            "--name",
            "Demo",
            "--secret",
            "TOKEN=plaintext",
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "set",
            "demo",
            "--disable",
            "--interval",
            "15",
            "--notify-allowed",
            "true",
            "--notify-on-failure",
            "true",
            "--max-retries",
            "2",
            "--retry-delay-minutes",
            "30",
            "--jitter-minutes",
            "5",
            "--proxy-mode",
            "direct",
            "--name",
            "Renamed",
            "--description",
            "Updated",
            "--domain",
            "example.com",
            "--value",
            "count=5",
            "--secret-env",
            "TOKEN=DEMO_TOKEN_ENV",
            "--secret-stdin",
            "PASSWORD",
            "--clear-secret",
            "OLD_TOKEN",
            "--json-body",
            "patch.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Set {
                            id,
                            fields:
                                TaskUpdateFields {
                                    enable,
                                    disable,
                                    cron,
                                    timezone,
                                    interval,
                                    timeout_secs,
                                    notify_allowed,
                                    notify_on_failure,
                                    max_retries,
                                    retry_delay_minutes,
                                    jitter_minutes,
                                    proxy_mode,
                                    proxy_id,
                                    name,
                                    description,
                                    domains,
                                    clear_domains,
                                    values,
                                    secret_envs,
                                    secret_stdin,
                                    clear_secrets,
                                    json_body,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks set`");
        };
        assert_eq!(id, "demo");
        assert!(!enable);
        assert!(disable);
        assert_eq!(cron, None);
        assert_eq!(timezone, None);
        assert_eq!(interval, Some(15));
        assert_eq!(timeout_secs, None);
        assert_eq!(notify_allowed, Some(true));
        assert_eq!(notify_on_failure, Some(true));
        assert_eq!(max_retries, Some(2));
        assert_eq!(retry_delay_minutes, Some(30));
        assert_eq!(jitter_minutes, Some(5));
        assert_eq!(proxy_mode.as_deref(), Some("direct"));
        assert_eq!(proxy_id, None);
        assert_eq!(name.as_deref(), Some("Renamed"));
        assert_eq!(description.as_deref(), Some("Updated"));
        assert_eq!(domains, vec!["example.com"]);
        assert!(!clear_domains);
        assert_eq!(values, vec!["count=5"]);
        assert_eq!(secret_envs, vec!["TOKEN=DEMO_TOKEN_ENV"]);
        assert_eq!(secret_stdin.as_deref(), Some("PASSWORD"));
        assert_eq!(clear_secrets, vec!["OLD_TOKEN"]);
        assert_eq!(json_body.as_deref(), Some("patch.json"));

        // `--domain` and `--clear-domains` conflict at parse time.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "set",
            "demo",
            "--domain",
            "example.com",
            "--clear-domains",
        ])
        .is_err());
    }

    #[test]
    fn parses_plugin_task_extra_commands() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "delete", "demo"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Delete { ref id }
                }
            } if id == "demo"
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "duplicate", "demo"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Duplicate { ref id }
                }
            } if id == "demo"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "action",
            "demo",
            "refresh",
            "--json-body",
            "draft.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Action {
                            id,
                            action_id,
                            json_body,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks action`");
        };
        assert_eq!(id, "demo");
        assert_eq!(action_id, "refresh");
        assert_eq!(json_body.as_deref(), Some("draft.json"));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "runs-clear", "demo"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::RunsClear { ref id }
                }
            } if id == "demo"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "cron-preview",
            "*/5 * * * *",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::CronPreview {
                        ref expr,
                        count: 5,
                        timezone: None,
                    }
                }
            } if expr == "*/5 * * * *"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "cron-preview",
            "*/5 * * * *",
            "--count",
            "3",
            "--timezone",
            "Asia/Shanghai",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::CronPreview {
                        count: 3,
                        ref timezone,
                        ..
                    }
                }
            } if timezone.as_deref() == Some("Asia/Shanghai")
        ));
    }

    #[test]
    fn parses_plugin_task_script_commands() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "scripts", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Scripts {
                        command: PluginTaskScriptsCommand::List
                    }
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "get",
            "demo-script",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Scripts {
                        command: PluginTaskScriptsCommand::Get { ref id }
                    }
                }
            } if id == "demo-script"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "import",
            "demo.task.js",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Scripts {
                        command: PluginTaskScriptsCommand::Import { ref source }
                    }
                }
            } if source == "demo.task.js"
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "scripts", "parse", "-"])
                .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Scripts {
                        command: PluginTaskScriptsCommand::Parse { ref source }
                    }
                }
            } if source == "-"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "save",
            "--json-body",
            "script.json",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Scripts {
                        command: PluginTaskScriptsCommand::Save { ref json_body }
                    }
                }
            } if json_body == "script.json"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "export",
            "demo-script",
            "--output",
            "out.task.js",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Scripts {
                            command:
                                PluginTaskScriptsCommand::Export {
                                    id,
                                    output,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks scripts export`");
        };
        assert_eq!(id, "demo-script");
        assert_eq!(output.as_deref(), Some("out.task.js"));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "patch",
            "demo-script",
            "--enable",
            "--notify-allowed",
            "false",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Scripts {
                            command:
                                PluginTaskScriptsCommand::Patch {
                                    id,
                                    enable,
                                    disable,
                                    notify_allowed,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks scripts patch`");
        };
        assert_eq!(id, "demo-script");
        assert!(enable);
        assert!(!disable);
        assert_eq!(notify_allowed, Some(false));

        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "patch",
            "demo-script",
            "--enable",
            "--disable",
        ])
        .is_err());

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "scripts", "delete", "demo"])
                .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Scripts {
                        command: PluginTaskScriptsCommand::Delete { ref id }
                    }
                }
            } if id == "demo"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "preview",
            "--script-id",
            "demo-script",
            "--action",
            "refresh",
            "--values-json",
            "values.json",
            "--source-task-id",
            "task-1",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Scripts {
                            command:
                                PluginTaskScriptsCommand::Preview {
                                    script_id,
                                    file,
                                    json_body,
                                    action,
                                    values_json,
                                    source_task_id,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks scripts preview`");
        };
        assert_eq!(script_id.as_deref(), Some("demo-script"));
        assert_eq!(file, None);
        assert_eq!(json_body, None);
        assert_eq!(action.as_deref(), Some("refresh"));
        assert_eq!(values_json.as_deref(), Some("values.json"));
        assert_eq!(source_task_id.as_deref(), Some("task-1"));

        // `--source-task-id` is optional and defaults to none.
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "preview",
            "--script-id",
            "demo-script",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Scripts {
                        command: PluginTaskScriptsCommand::Preview {
                            source_task_id: None,
                            ..
                        }
                    }
                }
            }
        ));

        // Exactly one of --script-id / --file / --json-body is required.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "preview",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "scripts",
            "preview",
            "--script-id",
            "demo",
            "--file",
            "demo.task.js",
        ])
        .is_err());
    }

    #[test]
    fn parses_plugin_task_notify_commands() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "notify", "get"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Notify {
                        command: PluginTaskNotifyCommand::Get
                    }
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "notify",
            "set",
            "--desktop-enabled",
            "false",
            "--json-body",
            "notify.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Notify {
                            command:
                                PluginTaskNotifyCommand::Set {
                                    desktop_enabled,
                                    json_body,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks notify set`");
        };
        assert_eq!(desktop_enabled, Some(false));
        assert_eq!(json_body.as_deref(), Some("notify.json"));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "notify",
            "test",
            "--channel",
            "telegram",
            "--channel-id",
            "ch-1",
            "--json-body",
            "draft.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Notify {
                            command:
                                PluginTaskNotifyCommand::Test {
                                    channel,
                                    channel_id,
                                    json_body,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks notify test`");
        };
        assert_eq!(channel, "telegram");
        assert_eq!(channel_id.as_deref(), Some("ch-1"));
        assert_eq!(json_body.as_deref(), Some("draft.json"));

        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "notify",
            "test",
        ])
        .is_err());
    }

    #[test]
    fn parses_plugin_task_notify_send_command() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "notify",
            "send",
            "--title",
            "Deploy finished",
            "--body",
            "All jobs passed",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Notify {
                            command:
                                PluginTaskNotifyCommand::Send {
                                    title,
                                    body,
                                    body_stdin,
                                    json_body,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks notify send`");
        };
        assert_eq!(title.as_deref(), Some("Deploy finished"));
        assert_eq!(body.as_deref(), Some("All jobs passed"));
        assert!(!body_stdin);
        assert!(json_body.is_none());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "notify",
            "send",
            "--body-stdin",
            "--json-body",
            "payload.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Notify {
                            command:
                                PluginTaskNotifyCommand::Send {
                                    title,
                                    body,
                                    body_stdin,
                                    json_body,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks notify send`");
        };
        assert!(title.is_none());
        assert!(body.is_none());
        assert!(body_stdin);
        assert_eq!(json_body.as_deref(), Some("payload.json"));

        // No flags still parses here; local validation rejects it with exit 2.
        let parsed = Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "notify", "send"])
            .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Notify {
                        command: PluginTaskNotifyCommand::Send {
                            title: None,
                            body: None,
                            body_stdin: false,
                            json_body: None,
                        },
                    },
                },
            }
        ));

        // --body and --body-stdin cannot be combined.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "notify",
            "send",
            "--body",
            "text",
            "--body-stdin",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "notify",
            "send",
            "--body-stdin",
            "--body",
            "text",
        ])
        .is_err());
    }

    #[test]
    fn parses_plugin_task_captcha_commands() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "captcha", "get"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Captcha {
                        command: PluginTaskCaptchaCommand::Get
                    }
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "captcha",
            "set",
            "--enabled",
            "true",
            "--proxy-mode",
            "profile",
            "--proxy-profile-id",
            "corp",
            "--json-body",
            "captcha.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Captcha {
                            command:
                                PluginTaskCaptchaCommand::Set {
                                    enabled,
                                    proxy_mode,
                                    proxy_profile_id,
                                    json_body,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks captcha set`");
        };
        assert_eq!(enabled, Some(true));
        assert_eq!(proxy_mode, Some(TaskCaptchaProxyMode::Profile));
        assert_eq!(proxy_profile_id.as_deref(), Some("corp"));
        assert_eq!(json_body.as_deref(), Some("captcha.json"));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "captcha",
            "set",
            "--proxy-mode",
            "system",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Captcha {
                        command: PluginTaskCaptchaCommand::Set {
                            proxy_mode: Some(TaskCaptchaProxyMode::System),
                            ..
                        }
                    }
                }
            }
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "tasks", "captcha", "set"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Captcha {
                        command: PluginTaskCaptchaCommand::Set {
                            enabled: None,
                            proxy_mode: None,
                            proxy_profile_id: None,
                            json_body: None,
                        }
                    }
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "captcha",
            "test",
            "--service-id",
            "svc-1",
            "--json-body",
            "draft.json",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Captcha {
                        command: PluginTaskCaptchaCommand::Test {
                            ref service_id,
                            ref json_body,
                        }
                    }
                }
            } if service_id.as_deref() == Some("svc-1")
                && json_body.as_deref() == Some("draft.json")
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "captcha",
            "service",
            "add",
            "--preset",
            "flaresolverr",
            "--name",
            "Local",
            "--base-url",
            "http://127.0.0.1:8191",
            "--timeout-secs",
            "30",
            "--enabled",
            "true",
            "--api-key-env",
            "CAPTCHA_API_KEY",
            "--json-body",
            "service.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Captcha {
                            command:
                                PluginTaskCaptchaCommand::Service {
                                    command:
                                        PluginTaskCaptchaServiceCommand::Add {
                                            preset,
                                            name,
                                            base_url,
                                            timeout_secs,
                                            enabled,
                                            api_key_env,
                                            api_key_stdin,
                                            json_body,
                                        },
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks captcha service add`");
        };
        assert_eq!(preset, Some(TaskCaptchaPreset::FlareSolverr));
        assert_eq!(name.as_deref(), Some("Local"));
        assert_eq!(base_url.as_deref(), Some("http://127.0.0.1:8191"));
        assert_eq!(timeout_secs, Some(30));
        assert_eq!(enabled, Some(true));
        assert_eq!(api_key_env.as_deref(), Some("CAPTCHA_API_KEY"));
        assert!(!api_key_stdin);
        assert_eq!(json_body.as_deref(), Some("service.json"));
        assert_eq!(TaskCaptchaPreset::FlareSolverr.as_api_str(), "flaresolverr");
        assert_eq!(TaskCaptchaPreset::Custom.as_api_str(), "custom");

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "captcha",
            "service",
            "add",
            "--preset",
            "custom",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Captcha {
                        command: PluginTaskCaptchaCommand::Service {
                            command: PluginTaskCaptchaServiceCommand::Add {
                                preset: Some(TaskCaptchaPreset::Custom),
                                ..
                            }
                        }
                    }
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "captcha",
            "service",
            "update",
            "svc-1",
            "--name",
            "Primary",
            "--preset",
            "custom",
            "--base-url",
            "https://solver.example.com",
            "--timeout-secs",
            "120",
            "--enabled",
            "false",
            "--clear-api-key",
            "--json-body",
            "service.json",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Tasks {
                    command:
                        PluginTasksCommand::Captcha {
                            command:
                                PluginTaskCaptchaCommand::Service {
                                    command:
                                        PluginTaskCaptchaServiceCommand::Update {
                                            service_id,
                                            name,
                                            preset,
                                            base_url,
                                            timeout_secs,
                                            enabled,
                                            clear_api_key,
                                            api_key_env,
                                            api_key_stdin,
                                            json_body,
                                        },
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin tasks captcha service update`");
        };
        assert_eq!(service_id, "svc-1");
        assert_eq!(name.as_deref(), Some("Primary"));
        assert_eq!(preset, Some(TaskCaptchaPreset::Custom));
        assert_eq!(base_url.as_deref(), Some("https://solver.example.com"));
        assert_eq!(timeout_secs, Some(120));
        assert_eq!(enabled, Some(false));
        assert!(clear_api_key);
        assert!(api_key_env.is_none());
        assert!(!api_key_stdin);
        assert_eq!(json_body.as_deref(), Some("service.json"));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "captcha",
            "service",
            "delete",
            "svc-1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Captcha {
                        command: PluginTaskCaptchaCommand::Service {
                            command: PluginTaskCaptchaServiceCommand::Delete { ref service_id }
                        }
                    }
                }
            } if service_id == "svc-1"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "tasks",
            "captcha",
            "service",
            "reorder",
            "svc-2",
            "svc-1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Tasks {
                    command: PluginTasksCommand::Captcha {
                        command: PluginTaskCaptchaCommand::Service {
                            command: PluginTaskCaptchaServiceCommand::Reorder {
                                ref service_ids
                            }
                        }
                    }
                }
            } if service_ids == &["svc-2".to_string(), "svc-1".to_string()]
        ));

        // API keys are never accepted as plaintext argv flags.
        for argv in [
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "set", "--api-key", "test-key",
            ],
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "service", "add", "--api-key",
                "test-key",
            ],
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "service", "update", "svc-1",
                "--api-key", "test-key",
            ],
        ] {
            assert!(Cli::try_parse_from(argv).is_err());
        }
        // --api-key-env and --api-key-stdin are mutually exclusive.
        for argv in [
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "service", "add", "--api-key-env",
                "CAPTCHA_API_KEY", "--api-key-stdin",
            ],
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "service", "update", "svc-1",
                "--api-key-env", "CAPTCHA_API_KEY", "--api-key-stdin",
            ],
        ] {
            assert!(Cli::try_parse_from(argv).is_err());
        }
        // --proxy-mode only accepts inherit / system / direct / profile;
        // unknown modes and the removed plaintext `--proxy <URL>` flag are
        // rejected by clap.
        for argv in [
            vec!["--proxy-mode", "bogus"],
            vec!["--proxy", "http://127.0.0.1:7890"],
        ] {
            let mut full = vec!["aitoolbox", "plugin", "tasks", "captcha", "set"];
            full.extend(argv);
            assert!(Cli::try_parse_from(full).is_err());
        }
        // The top-level set command no longer accepts per-service flags.
        for argv in [
            vec!["--base-url", "https://solver.example.com"],
            vec!["--timeout-secs", "90"],
            vec!["--clear-api-key"],
            vec!["--api-key-env", "CAPTCHA_API_KEY"],
            vec!["--api-key-stdin"],
        ] {
            let mut full = vec!["aitoolbox", "plugin", "tasks", "captcha", "set"];
            full.extend(argv);
            assert!(Cli::try_parse_from(full).is_err());
        }
        // Invalid preset names and an empty reorder list fail in clap.
        for argv in [
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "service", "add", "--preset", "bogus",
            ],
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "service", "add", "--preset",
                "flare-solverr",
            ],
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "service", "reorder",
            ],
            vec![
                "aitoolbox", "plugin", "tasks", "captcha", "test", "--service-id",
            ],
        ] {
            assert!(Cli::try_parse_from(argv).is_err());
        }

        let validate = |argv: &[&str]| -> Result<(), i32> {
            let mut full = vec!["aitoolbox", "plugin", "tasks", "captcha"];
            full.extend_from_slice(argv);
            let parsed = Cli::try_parse_from(full).expect("parse captcha command");
            let Command::Plugin {
                command: PluginCommand::Tasks { command },
            } = parsed.command
            else {
                panic!("expected `plugin tasks captcha`");
            };
            crate::validate_plugin_tasks_command(&command).map_err(|error| error.exit_code())
        };
        assert_eq!(validate(&["get"]), Ok(()));
        assert_eq!(validate(&["set"]).unwrap_err(), 2);
        assert_eq!(validate(&["set", "--json-body", " "]).unwrap_err(), 2);
        // profile requires an id; inherit / direct reject a stray id.
        assert_eq!(validate(&["set", "--proxy-mode", "profile"]).unwrap_err(), 2);
        assert_eq!(
            validate(&["set", "--proxy-mode", "inherit", "--proxy-profile-id", "corp"])
                .unwrap_err(),
            2
        );
        assert_eq!(
            validate(&["set", "--proxy-mode", "direct", "--proxy-profile-id", "corp"])
                .unwrap_err(),
            2
        );
        // A profile id alone implies profile mode.
        assert_eq!(validate(&["set", "--proxy-profile-id", "corp"]), Ok(()));
        assert_eq!(validate(&["set", "--proxy-mode", "direct"]), Ok(()));
        assert_eq!(
            validate(&["set", "--proxy-mode", "profile", "--proxy-profile-id", "corp"]),
            Ok(())
        );

        assert_eq!(validate(&["test"]), Ok(()));
        assert_eq!(validate(&["test", "--service-id", "svc-1"]), Ok(()));
        assert_eq!(validate(&["test", "--service-id", " "]).unwrap_err(), 2);

        assert_eq!(validate(&["service", "add"]), Ok(()));
        assert_eq!(
            validate(&["service", "add", "--preset", "custom"]),
            Ok(())
        );
        assert_eq!(
            validate(&["service", "add", "--preset", "flaresolverr"]),
            Ok(())
        );
        assert_eq!(
            validate(&["service", "add", "--api-key-env", " "]).unwrap_err(),
            2
        );
        assert_eq!(
            validate(&["service", "add", "--api-key-stdin", "--json-body", "-"]).unwrap_err(),
            2
        );
        assert_eq!(
            validate(&["service", "update", "svc-1"]).unwrap_err(),
            2
        );
        assert_eq!(
            validate(&["service", "update", " ", "--enabled", "true"]).unwrap_err(),
            2
        );
        assert_eq!(
            validate(&["service", "update", "svc-1", "--enabled", "false"]),
            Ok(())
        );
        assert_eq!(
            validate(&["service", "update", "svc-1", "--clear-api-key", "--api-key-env", "CAPTCHA_API_KEY"])
                .unwrap_err(),
            2
        );
        assert_eq!(
            validate(&["service", "update", "svc-1", "--clear-api-key", "--api-key-stdin"])
                .unwrap_err(),
            2
        );
        assert_eq!(
            validate(&["service", "update", "svc-1", "--api-key-stdin", "--json-body", "-"])
                .unwrap_err(),
            2
        );
        assert_eq!(validate(&["service", "delete", "svc-1"]), Ok(()));
        assert_eq!(validate(&["service", "delete", " "]).unwrap_err(), 2);
        assert_eq!(validate(&["service", "reorder", "b", "a"]), Ok(()));
        assert_eq!(
            validate(&["service", "reorder", "a", " "]).unwrap_err(),
            2
        );
        assert_eq!(
            validate(&["service", "reorder", "a", "a"]).unwrap_err(),
            2
        );
    }

    #[test]
    fn parses_plugin_page_policy_commands() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "page-policy", "get", "demo-plugin"])
                .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::PagePolicy {
                    command: PluginPagePolicyCommand::Get { ref plugin_id }
                }
            } if plugin_id == "demo-plugin"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "page-policy",
            "set",
            "demo-plugin",
            "--allow-external-csp",
            "true",
            "--allow-same-origin",
            "false",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::PagePolicy {
                    command:
                        PluginPagePolicyCommand::Set {
                            plugin_id,
                            allow_external_csp,
                            allow_same_origin,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin page-policy set`");
        };
        assert_eq!(plugin_id, "demo-plugin");
        assert_eq!(allow_external_csp, Some(true));
        assert_eq!(allow_same_origin, Some(false));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "page-policy",
            "set",
            "demo-plugin",
            "--allow-same-origin",
            "true",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::PagePolicy {
                    command: PluginPagePolicyCommand::Set {
                        allow_external_csp: None,
                        allow_same_origin: Some(true),
                        ..
                    }
                }
            }
        ));

        // Both switches are explicit true|false values, never bare flags.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "page-policy",
            "set",
            "demo-plugin",
            "--allow-external-csp",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "page-policy",
            "set",
            "demo-plugin",
            "--allow-external-csp",
            "maybe",
        ])
        .is_err());

        // The plugin id is required for both subcommands.
        assert!(Cli::try_parse_from(["aitoolbox", "plugin", "page-policy", "get"]).is_err());
        assert!(Cli::try_parse_from(["aitoolbox", "plugin", "page-policy", "set"]).is_err());
    }

    #[test]
    fn parses_plugin_reorder_ids() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "reorder", "second", "first", "third"])
                .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Reorder { ref plugin_ids }
            } if plugin_ids == &["second".to_string(), "first".to_string(), "third".to_string()]
        ));

        // At least one id is required.
        assert!(Cli::try_parse_from(["aitoolbox", "plugin", "reorder"]).is_err());
    }

    #[test]
    fn bun_path_flags_conflict() {
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "settings",
            "--bun-path",
            "/opt/bun",
            "--clear-bun-path",
        ])
        .is_err());
    }

    #[test]
    fn node_path_flags_conflict() {
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "settings",
            "--node-path",
            "/opt/node",
            "--clear-node-path",
        ])
        .is_err());
    }

    #[test]
    fn parses_reader_commands() {
        let parsed = Cli::try_parse_from(["aitoolbox", "reader", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Reader {
                command: ReaderCommand::List
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "reader",
            "probe",
            "--plugin-id",
            "demo",
            "--reader-id",
            "reader-a",
            "--tool",
            "qodercli",
            "--source-kind",
            "transcript",
            "--limit",
            "5",
        ])
        .unwrap();
        let Command::Reader {
            command:
                ReaderCommand::Probe {
                    plugin_id,
                    reader_id,
                    tool,
                    source_kind,
                    limit,
                },
        } = parsed.command
        else {
            panic!("expected `reader probe`");
        };
        assert_eq!(plugin_id, "demo");
        assert_eq!(reader_id, "reader-a");
        assert_eq!(tool.as_deref(), Some("qodercli"));
        assert_eq!(source_kind.as_deref(), Some("transcript"));
        assert_eq!(limit, Some(5));

        // The probe can also run a handshake without a tool selector.
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "reader",
            "probe",
            "--plugin-id",
            "demo",
            "--reader-id",
            "reader-a",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Reader {
                command: ReaderCommand::Probe {
                    tool: None,
                    source_kind: None,
                    limit: None,
                    ..
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "reader",
            "runtime-probe",
            "node",
            "--path",
            "/opt/node/bin/node",
        ])
        .unwrap();
        let Command::Reader {
            command: ReaderCommand::RuntimeProbe { runtime, path },
        } = parsed.command
        else {
            panic!("expected `reader runtime-probe`");
        };
        assert_eq!(runtime, "node");
        assert_eq!(path.as_deref(), Some("/opt/node/bin/node"));

        // The path is optional: an omitted path is the auto-detect case.
        let parsed =
            Cli::try_parse_from(["aitoolbox", "reader", "runtime-probe", "bun"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Reader {
                command: ReaderCommand::RuntimeProbe {
                    ref runtime,
                    path: None,
                }
            } if runtime == "bun"
        ));

        // The runtime is a required positional argument.
        assert!(
            Cli::try_parse_from(["aitoolbox", "reader", "runtime-probe"]).is_err()
        );

        // Required selectors are enforced by clap.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "reader",
            "probe",
            "--plugin-id",
            "demo",
        ])
        .is_err());

        // Manual bindings are gone: enabling the plugin is the routing switch.
        for subcommand in ["bindings", "bind", "unbind"] {
            assert!(
                Cli::try_parse_from(["aitoolbox", "reader", subcommand]).is_err(),
                "`reader {subcommand}` must no longer exist"
            );
        }
    }

    #[test]
    fn parses_plugin_provider_commands() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "provider-options",
            "demo",
            "--set",
            "{\"fast\":true}",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ProviderOptions { set: Some(_), .. }
            }
        ));

        // `--enabled` takes a value; a bare flag must not be accepted.
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "provider-auto-checkin",
            "demo",
            "--enabled",
            "false",
        ])
        .unwrap();
        let Command::Plugin {
            command: PluginCommand::ProviderAutoCheckin { provider, enabled },
        } = parsed.command
        else {
            panic!("expected `plugin provider-auto-checkin`");
        };
        assert_eq!(provider, "demo");
        assert!(!enabled);
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "provider-auto-checkin",
            "demo",
            "--enabled"
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "provider-tags",
            "demo",
            "--tag",
            "cn",
            "--tag",
            "gpt",
        ])
        .unwrap();
        let Command::Plugin {
            command: PluginCommand::ProviderTags { provider, tags, clear },
        } = parsed.command
        else {
            panic!("expected `plugin provider-tags`");
        };
        assert_eq!(provider, "demo");
        assert_eq!(tags, vec!["cn".to_string(), "gpt".to_string()]);
        assert!(!clear);

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "provider-tags",
            "demo",
            "--clear",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ProviderTags { ref provider, ref tags, clear: true },
            } if provider == "demo" && tags.is_empty()
        ));

        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "provider-tags",
            "demo",
            "--tag",
            "cn",
            "--clear",
        ])
        .is_err());
    }

    #[test]
    fn parses_plugin_test_run_filters() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "test-runs",
            "--kind",
            "custom-channel",
            "--target",
            "axonhub",
            "--model",
            "gpt-5",
            "--failed",
            "--limit",
            "20",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::TestRuns {
                    kind,
                    target,
                    model,
                    failed,
                    limit,
                },
        } = parsed.command
        else {
            panic!("expected `plugin test-runs`");
        };
        assert_eq!(kind.as_deref(), Some("custom-channel"));
        assert_eq!(target.as_deref(), Some("axonhub"));
        assert_eq!(model.as_deref(), Some("gpt-5"));
        assert!(failed);
        assert_eq!(limit, 20);
    }

    #[test]
    fn parses_plugin_market_filters() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "market",
            "--market-id",
            "magpie-community",
            "--search",
            "newapi",
            "--kind",
            "extension",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Market {
                    market_id,
                    search,
                    kind,
                },
        } = parsed.command
        else {
            panic!("expected `plugin market`");
        };
        assert_eq!(market_id.as_deref(), Some("magpie-community"));
        assert_eq!(search.as_deref(), Some("newapi"));
        assert_eq!(kind.as_deref(), Some("extension"));

        let Command::Plugin {
            command:
                PluginCommand::Market {
                    market_id,
                    search,
                    kind,
                },
        } = Cli::try_parse_from(["aitoolbox", "plugin", "market"]).unwrap().command
        else {
            panic!("expected `plugin market`");
        };
        assert!(market_id.is_none());
        assert!(search.is_none());
        assert!(kind.is_none());
    }

    #[test]
    fn parses_plugin_runtime_commands() {
        for (argv, expected) in [
            (vec!["plugin", "bun-status"], "bun-status"),
            (vec!["plugin", "bun-ensure"], "bun-ensure"),
            (vec!["plugin", "host-status"], "host-status"),
            (vec!["plugin", "host-restart"], "host-restart"),
            (vec!["plugin", "pages"], "pages"),
            (vec!["plugin", "bun-probe", "/opt/bun"], "bun-probe"),
        ] {
            let parsed = Cli::try_parse_from(
                std::iter::once("aitoolbox").chain(argv.iter().copied()),
            )
            .unwrap();
            assert!(
                matches!(parsed.command, Command::Plugin { .. }),
                "{expected} must parse under `plugin`"
            );
        }
    }

    #[test]
    fn parses_plugin_tool_and_extension_diagnostics() {
        let tools = Cli::try_parse_from(["aitoolbox", "plugin", "tools"]).unwrap();
        assert!(matches!(
            tools.command,
            Command::Plugin {
                command: PluginCommand::Tools
            }
        ));

        let sync = Cli::try_parse_from(["aitoolbox", "plugin", "sync-tools-mcp"]).unwrap();
        assert!(matches!(
            sync.command,
            Command::Plugin {
                command: PluginCommand::SyncToolsMcp
            }
        ));

        let actions = Cli::try_parse_from(["aitoolbox", "plugin", "actions"]).unwrap();
        assert!(matches!(
            actions.command,
            Command::Plugin {
                command: PluginCommand::Actions
            }
        ));

        let panels = Cli::try_parse_from(["aitoolbox", "plugin", "panels"]).unwrap();
        assert!(matches!(
            panels.command,
            Command::Plugin {
                command: PluginCommand::Panels
            }
        ));

        let hooks = Cli::try_parse_from(["aitoolbox", "plugin", "hooks"]).unwrap();
        assert!(matches!(
            hooks.command,
            Command::Plugin {
                command: PluginCommand::Hooks
            }
        ));
    }

    #[test]
    fn api_key_sources_are_mutually_exclusive() {
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "provider",
            "create",
            "--cli",
            "codex",
            "--api-key-env",
            "KEY",
            "--api-key-stdin",
        ])
        .is_err());
    }

    #[test]
    fn parses_provider_model_discovery_flag() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "provider",
            "create",
            "--cli",
            "codex",
            "--name",
            "Demo",
            "--model-discovery",
            "true",
        ])
        .unwrap();
        let Command::Provider {
            command: ProviderCommand::Create { cli, fields },
        } = parsed.command
        else {
            panic!("expected `provider create`");
        };
        assert_eq!(cli, "codex");
        assert_eq!(fields.model_discovery, Some(true));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "provider",
            "update",
            "--cli",
            "codex",
            "--id",
            "p1",
            "--model-discovery",
            "false",
        ])
        .unwrap();
        let Command::Provider {
            command: ProviderCommand::Update { cli, id, fields },
        } = parsed.command
        else {
            panic!("expected `provider update`");
        };
        assert_eq!(cli, "codex");
        assert_eq!(id, "p1");
        assert_eq!(fields.model_discovery, Some(false));

        // The boolean value is required; a bare flag must not parse.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "provider",
            "update",
            "--cli",
            "codex",
            "--id",
            "p1",
            "--model-discovery",
        ])
        .is_err());
    }

    #[test]
    fn parses_route_commands() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "create",
            "--model-id",
            "smart-model",
            "--display-name",
            "Smart",
            "--developer",
            "Acme",
            "--model-type",
            "chat",
            "--remark",
            "note",
            "--strategy",
            "failover",
            "--sticky-mode",
            "disabled",
            "--enabled",
            "false",
        ])
        .unwrap();
        let Command::Route {
            command:
                RouteCommand::Create {
                    fields:
                        RouteFields {
                            model_id,
                            display_name,
                            developer,
                            model_type,
                            remark,
                            strategy,
                            sticky_mode,
                            enabled,
                            json_body,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `route create`");
        };
        assert_eq!(model_id.as_deref(), Some("smart-model"));
        assert_eq!(display_name.as_deref(), Some("Smart"));
        assert_eq!(developer.as_deref(), Some("Acme"));
        assert_eq!(model_type.as_deref(), Some("chat"));
        assert_eq!(remark.as_deref(), Some("note"));
        assert_eq!(strategy.as_deref(), Some("failover"));
        assert_eq!(sticky_mode.as_deref(), Some("disabled"));
        assert_eq!(enabled, Some(false));
        assert!(json_body.is_none());

        // `--enabled` requires an explicit value.
        assert!(Cli::try_parse_from(["aitoolbox", "route", "create", "--enabled"]).is_err());
    }

    #[test]
    fn parses_route_non_chat_model_types() {
        for model_type in ["systemone", "video", "audio", "decisions"] {
            let parsed = Cli::try_parse_from([
                "aitoolbox",
                "route",
                "create",
                "--model-id",
                "m",
                "--model-type",
                model_type,
            ])
            .unwrap();
            let Command::Route {
                command: RouteCommand::Create { fields },
            } = parsed.command
            else {
                panic!("expected `route create`");
            };
            assert_eq!(fields.model_type.as_deref(), Some(model_type));
        }
    }

    #[test]
    fn parses_route_set_when_flags_and_conflicts() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "set-when",
            "route-1",
            "--target",
            "target-a",
            "--logic",
            "or",
            "--enabled",
            "false",
            "--cond",
            "prompt_tokens:lt:4000",
            "--cond",
            "daily_time:within:22:00-06:00",
        ])
        .unwrap();
        let Command::Route {
            command:
                RouteCommand::SetWhen {
                    id,
                    target,
                    enabled,
                    logic,
                    conditions,
                    clear,
                    json_body,
                },
        } = parsed.command
        else {
            panic!("expected `route set-when`");
        };
        assert_eq!(id, "route-1");
        assert_eq!(target, "target-a");
        assert_eq!(enabled, Some(false));
        assert_eq!(logic.as_deref(), Some("or"));
        assert_eq!(
            conditions,
            vec![
                "prompt_tokens:lt:4000".to_string(),
                "daily_time:within:22:00-06:00".to_string()
            ]
        );
        assert!(!clear);
        assert!(json_body.is_none());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "set-when",
            "route-1",
            "--target",
            "target-a",
            "--clear",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Route {
                command: RouteCommand::SetWhen { clear: true, .. }
            }
        ));

        for argv in [
            vec![
                "aitoolbox",
                "route",
                "set-when",
                "r",
                "--target",
                "t",
                "--clear",
                "--cond",
                "stream:eq:true",
            ],
            vec![
                "aitoolbox",
                "route",
                "set-when",
                "r",
                "--target",
                "t",
                "--clear",
                "--json-body",
                "when.json",
            ],
            vec![
                "aitoolbox",
                "route",
                "set-when",
                "r",
                "--target",
                "t",
                "--cond",
                "stream:eq:true",
                "--json-body",
                "when.json",
            ],
            vec![
                "aitoolbox",
                "route",
                "set-when",
                "r",
                "--target",
                "t",
                "--json-body",
                "when.json",
                "--logic",
                "or",
            ],
            vec![
                "aitoolbox",
                "route",
                "set-when",
                "r",
                "--target",
                "t",
                "--clear",
                "--enabled",
                "true",
            ],
        ] {
            assert!(Cli::try_parse_from(argv).is_err());
        }
    }

    #[test]
    fn parses_route_import_and_settings() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "import",
            "--json-body",
            "-",
            "--merge-existing",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Route {
                command: RouteCommand::Import {
                    merge_existing: true,
                    ..
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "settings",
            "--strategy",
            "failover",
            "--sticky-mode",
            "disabled",
            "--sticky-ttl",
            "600",
        ])
        .unwrap();
        let Command::Route {
            command:
                RouteCommand::Settings {
                    strategy,
                    sticky_mode,
                    sticky_ttl,
                    json_body,
                },
        } = parsed.command
        else {
            panic!("expected `route settings`");
        };
        assert_eq!(strategy.as_deref(), Some("failover"));
        assert_eq!(sticky_mode.as_deref(), Some("disabled"));
        assert_eq!(sticky_ttl, Some(600));
        assert!(json_body.is_none());
    }

    #[test]
    fn parses_route_sticky_commands() {
        let parsed = Cli::try_parse_from(["aitoolbox", "route", "sticky-list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Route {
                command: RouteCommand::StickyList { model: None }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "sticky-list",
            "--model",
            "smart-model",
        ])
        .unwrap();
        let Command::Route {
            command: RouteCommand::StickyList { model },
        } = parsed.command
        else {
            panic!("expected `route sticky-list`");
        };
        assert_eq!(model.as_deref(), Some("smart-model"));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "sticky-rebind",
            "--session",
            "session-1",
            "--model",
            "smart-model",
            "--target",
            "target-a",
        ])
        .unwrap();
        let Command::Route {
            command:
                RouteCommand::StickyRebind {
                    session,
                    model,
                    target,
                },
        } = parsed.command
        else {
            panic!("expected `route sticky-rebind`");
        };
        assert_eq!(session, "session-1");
        assert_eq!(model, "smart-model");
        assert_eq!(target, "target-a");

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "sticky-delete",
            "--session",
            "session-1",
            "--model",
            "smart-model",
        ])
        .unwrap();
        let Command::Route {
            command: RouteCommand::StickyDelete { session, model },
        } = parsed.command
        else {
            panic!("expected `route sticky-delete`");
        };
        assert_eq!(session, "session-1");
        assert_eq!(model, "smart-model");

        let parsed = Cli::try_parse_from(["aitoolbox", "route", "sticky-clear"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Route {
                command: RouteCommand::StickyClear { model: None }
            }
        ));
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "route",
            "sticky-clear",
            "--model",
            "smart-model",
        ])
        .unwrap();
        let Command::Route {
            command: RouteCommand::StickyClear { model },
        } = parsed.command
        else {
            panic!("expected `route sticky-clear`");
        };
        assert_eq!(model.as_deref(), Some("smart-model"));

        // Required flags are enforced by clap.
        for argv in [
            vec!["aitoolbox", "route", "sticky-rebind", "--session", "s"],
            vec![
                "aitoolbox",
                "route",
                "sticky-rebind",
                "--session",
                "s",
                "--model",
                "m",
            ],
            vec!["aitoolbox", "route", "sticky-delete", "--session", "s"],
            vec!["aitoolbox", "route", "sticky-delete", "--model", "m"],
        ] {
            assert!(Cli::try_parse_from(argv).is_err());
        }
    }

    #[test]
    fn parses_channel_commands_and_key_sources() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "create",
            "--name",
            "Demo",
            "--protocol",
            "openai-chat",
            "--base-url",
            "https://api.example.com",
            "--key-strategy",
            "priority",
            "--remark",
            "note",
            "--enabled",
            "true",
            "--api-key-env",
            "DEMO_KEY",
            "--tag",
            "cn",
            "--tag",
            "gpt",
        ])
        .unwrap();
        let Command::Channel {
            command:
                ChannelCommand::Create {
                    fields:
                        ChannelFields {
                            name,
                            protocol,
                            base_url,
                            key_strategy,
                            remark,
                            enabled,
                            api_key_env,
                            api_key_stdin,
                            tags,
                            clear_tags,
                            endpoints,
                            clear_endpoints,
                            json_body,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `channel create`");
        };
        assert_eq!(name.as_deref(), Some("Demo"));
        assert_eq!(protocol.as_deref(), Some("openai-chat"));
        assert_eq!(base_url.as_deref(), Some("https://api.example.com"));
        assert_eq!(key_strategy.as_deref(), Some("priority"));
        assert_eq!(remark.as_deref(), Some("note"));
        assert_eq!(enabled, Some(true));
        assert_eq!(api_key_env.as_deref(), Some("DEMO_KEY"));
        assert!(!api_key_stdin);
        assert_eq!(tags, vec!["cn".to_string(), "gpt".to_string()]);
        assert!(!clear_tags);
        assert!(endpoints.is_empty());
        assert!(!clear_endpoints);
        assert!(json_body.is_none());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "update",
            "custom-1",
            "--clear-tags",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::Update {
                    ref id,
                    fields: ChannelFields { clear_tags: true, ref tags, .. },
                },
            } if id == "custom-1" && tags.is_empty()
        ));
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "update",
            "custom-1",
            "--tag",
            "cn",
            "--clear-tags",
        ])
        .is_err());

        assert!(Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "create",
            "--api-key-env",
            "KEY",
            "--api-key-stdin",
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "test",
            "custom-1",
            "--model",
            "model-a",
            "--api-id",
            "vendor-a",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::Test {
                    api_id: Some(ref api_id),
                    ..
                }
            } if api_id == "vendor-a"
        ));
        assert!(Cli::try_parse_from(["aitoolbox", "channel", "test", "custom-1"]).is_err());
    }

    #[test]
    fn parses_channel_endpoint_flags_and_conflicts() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "create",
            "--name",
            "SystemOne",
            "--protocol",
            "typesafe-systemone",
            "--base-url",
            "https://api.example.com",
            "--api-key-env",
            "DEMO_KEY",
            "--endpoint",
            "openai-embeddings",
            "--endpoint",
            "jina-rerank=/v2/rerank",
            "--endpoint",
            "seedance-video@https://ark.example.com/api/v3=/contents/generations/tasks",
        ])
        .unwrap();
        let Command::Channel {
            command: ChannelCommand::Create { fields },
        } = parsed.command
        else {
            panic!("expected `channel create`");
        };
        assert_eq!(fields.protocol.as_deref(), Some("typesafe-systemone"));
        assert_eq!(
            fields.endpoints,
            vec![
                "openai-embeddings".to_string(),
                "jina-rerank=/v2/rerank".to_string(),
                "seedance-video@https://ark.example.com/api/v3=/contents/generations/tasks"
                    .to_string(),
            ]
        );
        assert!(!fields.clear_endpoints);

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "update",
            "custom-1",
            "--clear-endpoints",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::Update {
                    id,
                    fields: ChannelFields {
                        clear_endpoints: true,
                        ref endpoints,
                        ..
                    },
                },
            } if id == "custom-1" && endpoints.is_empty()
        ));

        for argv in [
            vec![
                "aitoolbox",
                "channel",
                "create",
                "--endpoint",
                "openai-embeddings",
                "--clear-endpoints",
            ],
            vec![
                "aitoolbox",
                "channel",
                "update",
                "custom-1",
                "--endpoint",
                "openai-embeddings",
                "--clear-endpoints",
            ],
        ] {
            assert!(Cli::try_parse_from(argv).is_err());
        }
    }

    #[test]
    fn parses_channel_detect_endpoints() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "channel", "detect-endpoints", "custom-1"]).unwrap();
        let Command::Channel {
            command: ChannelCommand::DetectEndpoints { id, model },
        } = parsed.command
        else {
            panic!("expected `channel detect-endpoints`");
        };
        assert_eq!(id, "custom-1");
        assert!(model.is_none());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "detect-endpoints",
            "custom-1",
            "--model",
            "gpt-4o",
        ])
        .unwrap();
        let Command::Channel {
            command: ChannelCommand::DetectEndpoints { id, model },
        } = parsed.command
        else {
            panic!("expected `channel detect-endpoints`");
        };
        assert_eq!(id, "custom-1");
        assert_eq!(model.as_deref(), Some("gpt-4o"));

        // The channel id is a required positional argument.
        assert!(Cli::try_parse_from(["aitoolbox", "channel", "detect-endpoints"]).is_err());
    }

    #[test]
    fn parses_channel_usage_commands() {
        let parsed = Cli::try_parse_from(["aitoolbox", "channel", "usage-templates"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::UsageTemplates
            }
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "channel", "quotas"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::Quotas
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "usage-config",
            "custom-1",
            "--json-body",
            "config.json",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::UsageConfig {
                    ref id,
                    json_body: Some(ref body),
                    file: None,
                }
            } if id == "custom-1" && body == "config.json"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "usage-config",
            "custom-1",
            "--file",
            "-",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::UsageConfig {
                    ref id,
                    json_body: None,
                    file: Some(ref file),
                }
            } if id == "custom-1" && file == "-"
        ));

        assert!(Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "usage-config",
            "custom-1",
            "--json-body",
            "a.json",
            "--file",
            "b.json",
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "channel",
            "refresh-usage",
            "custom-1",
            "--key-ref",
            "0123456789abcdef",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::RefreshUsage {
                    ref id,
                    key_ref: Some(ref key_ref),
                }
            } if id == "custom-1" && key_ref == "0123456789abcdef"
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "channel", "refresh-usage", "custom-1"])
            .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::RefreshUsage {
                    ref id,
                    key_ref: None,
                }
            } if id == "custom-1"
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "channel", "detect-usage", "custom-1"])
            .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Channel {
                command: ChannelCommand::DetectUsage { ref id }
            } if id == "custom-1"
        ));

        assert!(Cli::try_parse_from(["aitoolbox", "channel", "usage-config"]).is_err());
        assert!(Cli::try_parse_from(["aitoolbox", "channel", "refresh-usage"]).is_err());
        assert!(Cli::try_parse_from(["aitoolbox", "channel", "detect-usage"]).is_err());
    }

    #[test]
    fn parses_persona_list_get_and_delete() {
        let parsed = Cli::try_parse_from(["aitoolbox", "persona", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Persona {
                command: PersonaCommand::List
            }
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "persona", "get", "reviewer"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Persona {
                command: PersonaCommand::Get { ref id }
            } if id == "reviewer"
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "persona", "delete", "reviewer"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Persona {
                command: PersonaCommand::Delete { ref id }
            } if id == "reviewer"
        ));
    }

    #[test]
    fn parses_persona_create_and_update() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "create",
            "--id",
            "reviewer",
            "--name",
            "Reviewer",
            "--description",
            "Reviews code",
            "--body",
            "Be strict",
        ])
        .unwrap();
        let Command::Persona {
            command:
                PersonaCommand::Create {
                    fields:
                        PersonaCreateFields {
                            id,
                            name,
                            description,
                            body,
                            file,
                            json_body,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `persona create`");
        };
        assert_eq!(id, "reviewer");
        assert_eq!(name, "Reviewer");
        assert_eq!(description.as_deref(), Some("Reviews code"));
        assert_eq!(body.as_deref(), Some("Be strict"));
        assert!(file.is_none());
        assert!(json_body.is_none());

        // `--body` and `--file` are alternative body sources.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "create",
            "--id",
            "x",
            "--name",
            "X",
            "--body",
            "text",
            "--file",
            "body.md",
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "update",
            "reviewer",
            "--name",
            "Renamed",
            "--json-body",
            "-",
        ])
        .unwrap();
        let Command::Persona {
            command:
                PersonaCommand::Update {
                    id,
                    fields:
                        PersonaUpdateFields {
                            name,
                            body,
                            json_body,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `persona update`");
        };
        assert_eq!(id, "reviewer");
        assert_eq!(name.as_deref(), Some("Renamed"));
        assert!(body.is_none());
        assert_eq!(json_body.as_deref(), Some("-"));
    }

    #[test]
    fn parses_persona_switch_and_settings() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "persona", "use", "terse", "--no-enable"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Persona {
                command: PersonaCommand::Use {
                    ref id,
                    no_enable: true,
                }
            } if id == "terse"
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "persona", "mode", "append"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Persona {
                command: PersonaCommand::Mode {
                    mode: PersonaMode::Append
                }
            }
        ));
        assert!(Cli::try_parse_from(["aitoolbox", "persona", "mode", "middle"]).is_err());

        for subcommand in ["enable", "disable"] {
            let parsed =
                Cli::try_parse_from(["aitoolbox", "persona", subcommand]).unwrap();
            assert!(matches!(
                parsed.command,
                Command::Persona {
                    command: PersonaCommand::Enable | PersonaCommand::Disable
                }
            ));
        }

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "settings",
            "--enabled",
            "true",
            "--active",
            "terse",
            "--apply-target",
            "gateway_and_prompts",
            "--sync-prompt-clis",
            "codex,kimi",
            "--mode",
            "strict",
            "--append-position",
            "append",
            "--scope-mode",
            "include",
            "--scope-targets",
            "codex, claude",
            "--skip-subagents",
            "true",
            "--show-in-tray",
            "false",
            "--github-mirror",
            "https://gh-proxy.com",
        ])
        .unwrap();
        let Command::Persona {
            command:
                PersonaCommand::Settings {
                    fields:
                        PersonaSettingsFields {
                            enabled,
                            active,
                            apply_target,
                            sync_prompt_clis,
                            mode,
                            append_position,
                            scope_mode,
                            scope_targets,
                            skip_subagents,
                            show_in_tray,
                            github_mirror,
                            json_body,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `persona settings`");
        };
        assert_eq!(enabled, Some(true));
        assert_eq!(active.as_deref(), Some("terse"));
        assert!(matches!(
            apply_target,
            Some(PersonaApplyTarget::GatewayAndPrompts)
        ));
        assert_eq!(sync_prompt_clis.as_deref(), Some("codex,kimi"));
        assert!(matches!(mode, Some(PersonaMode::Strict)));
        assert!(matches!(
            append_position,
            Some(PersonaAppendPosition::Append)
        ));
        assert!(matches!(scope_mode, Some(PersonaScopeMode::Include)));
        assert_eq!(scope_targets.as_deref(), Some("codex, claude"));
        assert_eq!(skip_subagents, Some(true));
        assert_eq!(show_in_tray, Some(false));
        assert_eq!(github_mirror.as_deref(), Some("https://gh-proxy.com"));
        assert!(json_body.is_none());

        // The clap value names are underscored, matching the API values.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "settings",
            "--apply-target",
            "gateway-and-prompts",
        ])
        .is_err());

        // A bare `persona settings` is the read form.
        let parsed = Cli::try_parse_from(["aitoolbox", "persona", "settings"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Persona {
                command: PersonaCommand::Settings { .. }
            }
        ));
    }

    #[test]
    fn parses_persona_import_push_and_targets() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "import",
            "--kind",
            "local_dir",
            "--dir",
            "./personas",
            "--overwrite",
            "false",
        ])
        .unwrap();
        let Command::Persona {
            command:
                PersonaCommand::Import {
                    fields:
                        PersonaImportFields {
                            kind,
                            dir,
                            overwrite,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `persona import`");
        };
        assert!(matches!(kind, PersonaImportKind::LocalDir));
        assert_eq!(dir.as_deref(), Some("./personas"));
        assert_eq!(overwrite, Some(false));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "push",
            "reviewer",
            "--cli",
            "codex",
            "--cli",
            "kimi",
        ])
        .unwrap();
        let Command::Persona {
            command: PersonaCommand::Push { id, cli_keys },
        } = parsed.command
        else {
            panic!("expected `persona push`");
        };
        assert_eq!(id, "reviewer");
        assert_eq!(cli_keys, vec!["codex".to_string(), "kimi".to_string()]);

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "push",
            "reviewer",
            "--cli",
            "codex,kimi",
        ])
        .unwrap();
        let Command::Persona {
            command: PersonaCommand::Push { cli_keys, .. },
        } = parsed.command
        else {
            panic!("expected `persona push`");
        };
        assert_eq!(cli_keys, vec!["codex".to_string(), "kimi".to_string()]);

        assert!(Cli::try_parse_from(["aitoolbox", "persona", "push", "reviewer"]).is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "persona",
            "targets",
            "--kind",
            "prompt",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Persona {
                command: PersonaCommand::Targets {
                    kind: PersonaTargetKind::Prompt
                }
            }
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "persona", "targets"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Persona {
                command: PersonaCommand::Targets {
                    kind: PersonaTargetKind::Gateway
                }
            }
        ));
    }

    #[test]
    fn parses_settings_privacy_and_gateway_settings_commands() {
        let parsed = Cli::try_parse_from(["aitoolbox", "settings"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Settings { json_body: None }
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "settings", "--json-body", "-"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Settings {
                json_body: Some(ref body)
            } if body == "-"
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "privacy", "settings"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Privacy {
                command: PrivacyCommand::Settings { json_body: None }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "privacy",
            "settings",
            "--json-body",
            "patch.json",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Privacy {
                command: PrivacyCommand::Settings {
                    json_body: Some(ref body)
                }
            } if body == "patch.json"
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "gateway", "settings", "--json-body", "-"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Gateway {
                command: GatewayCommand::Settings {
                    json_body: Some(ref body)
                }
            } if body == "-"
        ));
    }

    #[test]
    fn parses_pricing_list_resolve_and_delete() {
        let parsed = Cli::try_parse_from(["aitoolbox", "pricing", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Pricing {
                command: PricingCommand::List { query: None }
            }
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "pricing", "list", "--query", "gpt"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Pricing {
                command: PricingCommand::List { query: Some(ref query) }
            } if query == "gpt"
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "pricing", "resolve", "gpt-5"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Pricing {
                command: PricingCommand::Resolve { ref model_id }
            } if model_id == "gpt-5"
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "pricing", "delete", "gpt-5"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Pricing {
                command: PricingCommand::Delete { ref model_id }
            } if model_id == "gpt-5"
        ));
        assert!(Cli::try_parse_from(["aitoolbox", "pricing", "delete"]).is_err());
    }

    #[test]
    fn parses_skills_list_update_and_singular_alias() {
        let parsed = Cli::try_parse_from(["aitoolbox", "skills", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Skills {
                command: SkillsCommand::List
            }
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "skills", "update", "builtin:ai-toolbox"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Skills {
                command: SkillsCommand::Update { ref id }
            } if id == "builtin:ai-toolbox"
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "skill", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Skills {
                command: SkillsCommand::List
            }
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "skill", "update", "local:demo"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Skills {
                command: SkillsCommand::Update { ref id }
            } if id == "local:demo"
        ));

        assert!(Cli::try_parse_from(["aitoolbox", "skills"]).is_err());
        assert!(Cli::try_parse_from(["aitoolbox", "skills", "update"]).is_err());
    }

    #[test]
    fn parses_catalog_status_and_sync() {
        let parsed = Cli::try_parse_from(["aitoolbox", "catalog", "status"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Catalog {
                command: CatalogCommand::Status
            }
        ));

        let parsed = Cli::try_parse_from(["aitoolbox", "catalog", "sync"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Catalog {
                command: CatalogCommand::Sync
            }
        ));

        assert!(Cli::try_parse_from(["aitoolbox", "catalog"]).is_err());
    }

    #[test]
    fn parses_pricing_set_flags_and_sync() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "pricing",
            "set",
            "--model-id",
            "gpt-5",
            "--display-name",
            "GPT-5",
            "--input",
            "1.25",
            "--output",
            "10",
            "--cache-read",
            "0.125",
            "--cache-write",
            "1.5",
            "--json-body",
            "pricing.json",
        ])
        .unwrap();
        let Command::Pricing {
            command:
                PricingCommand::Set {
                    model_id,
                    display_name,
                    input,
                    output,
                    cache_read,
                    cache_write,
                    json_body,
                },
        } = parsed.command
        else {
            panic!("expected `pricing set`");
        };
        assert_eq!(model_id.as_deref(), Some("gpt-5"));
        assert_eq!(display_name.as_deref(), Some("GPT-5"));
        assert_eq!(input.as_deref(), Some("1.25"));
        assert_eq!(output.as_deref(), Some("10"));
        assert_eq!(cache_read.as_deref(), Some("0.125"));
        assert_eq!(cache_write.as_deref(), Some("1.5"));
        assert_eq!(json_body.as_deref(), Some("pricing.json"));

        let parsed = Cli::try_parse_from(["aitoolbox", "pricing", "sync"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Pricing {
                command: PricingCommand::Sync
            }
        ));
    }

    #[test]
    fn parses_plugin_api_key_commands() {
        let parsed = Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::List
                }
            }
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "get", "key-1"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Get { ref id }
                }
            } if id == "key-1"
        ));

        // The auth switch needs an explicit true/false value.
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "auth",
            "--enabled",
            "false",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Auth { enabled },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys auth`");
        };
        assert!(!enabled);
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "auth",
            "--enabled"
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "create",
            "--name",
            "Primary",
            "--remark",
            "note",
            "--channel",
            "channel-a",
            "--channel",
            "channel-b,channel-c",
            "--allow-ip",
            "192.168.31.0/24",
            "--allow-ip",
            "fd00::/8",
            "--disabled",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::Create {
                            name,
                            remark,
                            channels,
                            allow_ips,
                            disabled,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys create`");
        };
        assert_eq!(name, "Primary");
        assert_eq!(remark.as_deref(), Some("note"));
        assert_eq!(
            channels,
            vec![
                "channel-a".to_string(),
                "channel-b".to_string(),
                "channel-c".to_string()
            ]
        );
        assert_eq!(
            allow_ips,
            vec!["192.168.31.0/24".to_string(), "fd00::/8".to_string()]
        );
        assert!(disabled);

        // The network switch needs at least one explicit value at the CLI
        // layer; `--allow-remote` takes true|false.
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "network",
            "--allow-remote",
            "true",
            "--allow-ip",
            "192.168.31.0/24",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::Network {
                            allow_remote,
                            allow_ips,
                            clear_ips,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys network`");
        };
        assert_eq!(allow_remote, Some(true));
        assert_eq!(allow_ips, vec!["192.168.31.0/24".to_string()]);
        assert!(!clear_ips);

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "network",
            "--clear-ips",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Network {
                        allow_remote: None,
                        clear_ips: true,
                        ..
                    }
                }
            }
        ));

        // At least one network flag is required by clap, so the usage error
        // (exit code 2) never depends on the desktop app being reachable.
        assert!(
            Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "network"]).is_err()
        );
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "network",
            "--allow-remote"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "network",
            "--allow-ip",
            "10.0.0.0/8",
            "--clear-ips"
        ])
        .is_err());
        // `--allow-ip` and `--clear-ips` are also exclusive on update.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "update",
            "key-1",
            "--allow-ip",
            "10.0.0.0/8",
            "--clear-ips"
        ])
        .is_err());

        // `--channel` and `--clear-channels` are mutually exclusive.
        for argv in [
            vec!["update", "key-1", "--channel", "a", "--clear-channels"],
            vec!["update", "key-1", "--clear-channels", "--channel", "a"],
        ] {
            assert!(
                Cli::try_parse_from(
                    std::iter::once("aitoolbox")
                        .chain(["plugin", "api-keys"].iter().copied())
                        .chain(argv.iter().copied())
                )
                .is_err(),
                "{argv:?}"
            );
        }

        for (subcommand, expected) in [("enable", "enable"), ("disable", "disable")] {
            let parsed = Cli::try_parse_from([
                "aitoolbox",
                "plugin",
                "api-keys",
                subcommand,
                "key-1",
            ])
            .unwrap();
            match parsed.command {
                Command::Plugin {
                    command:
                        PluginCommand::ApiKeys {
                            command: PluginApiKeysCommand::Enable { id },
                        },
                }
                | Command::Plugin {
                    command:
                        PluginCommand::ApiKeys {
                            command: PluginApiKeysCommand::Disable { id },
                        },
                } => {
                    assert_eq!(id, "key-1");
                    assert_eq!(subcommand, expected);
                }
                other => panic!("expected `plugin api-keys {subcommand}`, got {other:?}"),
            }
        }

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "rotate", "key-1"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Rotate { ref id }
                }
            } if id == "key-1"
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "delete", "key-1"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Delete { ref id }
                }
            } if id == "key-1"
        ));

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "usage", "key-1"]).unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Usage { id, range },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys usage`");
        };
        assert_eq!(id, "key-1");
        assert_eq!(range, "all");

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "usage",
            "key-1",
            "--range",
            "last_7_days",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Usage { ref range, .. }
                }
            } if range == "last_7_days"
        ));
    }

    #[test]
    fn parses_plugin_api_key_scope_flags() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "create",
            "--name",
            "search-only",
            "--channel-scope",
            "none",
            "--tool",
            "web_search,web_fetch",
            "--tool-scope",
            "selected",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::Create {
                            channel_scope,
                            tools,
                            tool_scope,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys create`");
        };
        assert_eq!(channel_scope, Some(ApiKeyScope::None));
        assert_eq!(
            tools,
            vec!["web_search".to_string(), "web_fetch".to_string()]
        );
        assert_eq!(tool_scope, Some(ApiKeyScope::Selected));

        // `--tool` is repeatable and also accepts comma-separated values.
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "create",
            "--name",
            "scoped",
            "--channel",
            "ch-a,ch-b",
            "--channel-scope",
            "selected",
            "--tool",
            "web_search",
            "--tool",
            "web_fetch,web_reader",
            "--tool-scope",
            "all",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::Create {
                            channels,
                            channel_scope,
                            tools,
                            tool_scope,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys create`");
        };
        assert_eq!(channel_scope, Some(ApiKeyScope::Selected));
        assert_eq!(channels, vec!["ch-a".to_string(), "ch-b".to_string()]);
        assert_eq!(
            tools,
            vec![
                "web_search".to_string(),
                "web_fetch".to_string(),
                "web_reader".to_string()
            ]
        );
        assert_eq!(tool_scope, Some(ApiKeyScope::All));

        for (raw, expected) in [
            ("all", ApiKeyScope::All),
            ("selected", ApiKeyScope::Selected),
            ("none", ApiKeyScope::None),
        ] {
            let parsed = Cli::try_parse_from([
                "aitoolbox",
                "plugin",
                "api-keys",
                "update",
                "key-1",
                "--channel-scope",
                raw,
                "--tool-scope",
                raw,
            ])
            .unwrap();
            let Command::Plugin {
                command:
                    PluginCommand::ApiKeys {
                        command:
                            PluginApiKeysCommand::Update {
                                channel_scope,
                                tool_scope,
                                ..
                            },
                    },
            } = parsed.command
            else {
                panic!("expected `plugin api-keys update`");
            };
            assert_eq!(channel_scope, Some(expected), "{raw}");
            assert_eq!(tool_scope, Some(expected), "{raw}");
            assert_eq!(expected.as_api_str(), raw);
        }

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "update",
            "key-1",
            "--tool",
            "web_search,web_fetch",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Update { tools, .. },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys update`");
        };
        assert_eq!(
            tools,
            vec!["web_search".to_string(), "web_fetch".to_string()]
        );

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "update",
            "key-1",
            "--clear-tools",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::Update { clear_tools, .. },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys update`");
        };
        assert!(clear_tools);

        // Scope values are restricted to all / selected / none at parse time.
        for argv in [
            vec!["create", "--name", "x", "--channel-scope", "some"],
            vec!["create", "--name", "x", "--tool-scope", "every"],
            vec!["update", "key-1", "--channel-scope", "ALL"],
            vec!["update", "key-1", "--tool-scope", "none "],
        ] {
            assert!(
                Cli::try_parse_from(
                    std::iter::once("aitoolbox")
                        .chain(["plugin", "api-keys"].iter().copied())
                        .chain(argv.iter().copied())
                )
                .is_err(),
                "{argv:?}"
            );
        }
    }

    #[test]
    fn plugin_api_key_update_clear_flags_conflict_with_scope_flags() {
        for argv in [
            vec!["update", "key-1", "--channel-scope", "all", "--clear-channels"],
            vec!["update", "key-1", "--clear-channels", "--channel-scope", "none"],
            vec!["update", "key-1", "--tool", "web_search", "--clear-tools"],
            vec!["update", "key-1", "--clear-tools", "--tool", "web_search"],
            vec!["update", "key-1", "--tool-scope", "all", "--clear-tools"],
            vec!["update", "key-1", "--clear-tools", "--tool-scope", "selected"],
        ] {
            assert!(
                Cli::try_parse_from(
                    std::iter::once("aitoolbox")
                        .chain(["plugin", "api-keys"].iter().copied())
                        .chain(argv.iter().copied())
                )
                .is_err(),
                "{argv:?}"
            );
        }

        // Channel and tool edits are independent and can be combined.
        let combined = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "update",
            "key-1",
            "--channel-scope",
            "selected",
            "--channel",
            "ch-1",
            "--tool",
            "web_search",
        ]);
        assert!(combined.is_ok());
    }

    #[test]
    fn parses_plugin_api_key_limit_flags() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "create",
            "--name",
            "limited",
            "--max-total-cost-usd",
            "10.50",
            "--max-total-requests",
            "100",
            "--window-mode",
            "sliding",
            "--rpm",
            "60",
            "--rph",
            "1000",
            "--rpd",
            "10000",
            "--tpm",
            "200000",
            "--max-concurrent",
            "4",
            "--queue-size",
            "8",
            "--queue-timeout-ms",
            "30000",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::Create {
                            max_total_cost_usd,
                            max_total_requests,
                            window_mode,
                            rpm,
                            rph,
                            rpd,
                            tpm,
                            max_concurrent,
                            queue_size,
                            queue_timeout_ms,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys create`");
        };
        assert_eq!(max_total_cost_usd.as_deref(), Some("10.50"));
        assert_eq!(max_total_requests, Some(100));
        assert_eq!(window_mode.as_deref(), Some("sliding"));
        assert_eq!(rpm, Some(60));
        assert_eq!(rph, Some(1000));
        assert_eq!(rpd, Some(10000));
        assert_eq!(tpm, Some(200000));
        assert_eq!(max_concurrent, Some(4));
        assert_eq!(queue_size, Some(8));
        assert_eq!(queue_timeout_ms, Some(30000));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "update",
            "key-1",
            "--max-total-cost-usd",
            "2.5",
            "--max-total-requests",
            "10",
            "--window-mode",
            "fixed",
            "--rpm",
            "5",
            "--max-concurrent",
            "2",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::Update {
                            max_total_cost_usd,
                            max_total_requests,
                            window_mode,
                            rpm,
                            max_concurrent,
                            clear_max_total_cost_usd,
                            clear_max_total_requests,
                            clear_rate_limit,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys update`");
        };
        assert_eq!(max_total_cost_usd.as_deref(), Some("2.5"));
        assert_eq!(max_total_requests, Some(10));
        assert_eq!(window_mode.as_deref(), Some("fixed"));
        assert_eq!(rpm, Some(5));
        assert_eq!(max_concurrent, Some(2));
        assert!(!clear_max_total_cost_usd);
        assert!(!clear_max_total_requests);
        assert!(!clear_rate_limit);

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "update",
            "key-1",
            "--clear-max-total-cost-usd",
            "--clear-max-total-requests",
            "--clear-rate-limit",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::Update {
                            clear_max_total_cost_usd,
                            clear_max_total_requests,
                            clear_rate_limit,
                            ..
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys update`");
        };
        assert!(clear_max_total_cost_usd);
        assert!(clear_max_total_requests);
        assert!(clear_rate_limit);

        // Clear flags conflict with their matching setting flags (usage exit
        // code 2).
        for argv in [
            vec![
                "update",
                "key-1",
                "--max-total-cost-usd",
                "1",
                "--clear-max-total-cost-usd",
            ],
            vec![
                "update",
                "key-1",
                "--clear-max-total-cost-usd",
                "--max-total-cost-usd",
                "1",
            ],
            vec![
                "update",
                "key-1",
                "--max-total-requests",
                "1",
                "--clear-max-total-requests",
            ],
            vec![
                "update",
                "key-1",
                "--clear-max-total-requests",
                "--max-total-requests",
                "1",
            ],
            vec!["update", "key-1", "--clear-rate-limit", "--window-mode", "fixed"],
            vec!["update", "key-1", "--window-mode", "fixed", "--clear-rate-limit"],
            vec!["update", "key-1", "--clear-rate-limit", "--rpm", "5"],
            vec!["update", "key-1", "--clear-rate-limit", "--rph", "5"],
            vec!["update", "key-1", "--clear-rate-limit", "--rpd", "5"],
            vec!["update", "key-1", "--clear-rate-limit", "--tpm", "5"],
            vec!["update", "key-1", "--clear-rate-limit", "--max-concurrent", "2"],
            vec!["update", "key-1", "--clear-rate-limit", "--queue-size", "2"],
            vec![
                "update",
                "key-1",
                "--clear-rate-limit",
                "--queue-timeout-ms",
                "100",
            ],
        ] {
            let error = Cli::try_parse_from(
                std::iter::once("aitoolbox")
                    .chain(["plugin", "api-keys"].iter().copied())
                    .chain(argv.iter().copied()),
            )
            .expect_err("conflicting clear/setting flags must fail to parse");
            assert_eq!(error.exit_code(), 2, "{argv:?}");
        }

        // There is no `--rps` flag anywhere.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "update",
            "key-1",
            "--rps",
            "10",
        ])
        .is_err());
    }

    #[test]
    fn parses_plugin_api_key_limit_status_and_reset_rate_limit_commands() {
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "limit-status",
            "key-1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::LimitStatus { ref id }
                }
            } if id == "key-1"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "reset-rate-limit",
            "key-1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::ResetRateLimit { ref id }
                }
            } if id == "key-1"
        ));

        assert!(
            Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "limit-status"]).is_err()
        );
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "reset-rate-limit"
        ])
        .is_err());
    }

    #[test]
    fn parses_plugin_api_key_ip_ban_commands() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "ip-bans", "list"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::IpBans {
                        command: PluginApiKeyIpBansCommand::List
                    }
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "policy",
            "--enabled",
            "false",
            "--threshold",
            "5",
            "--window-secs",
            "120",
            "--ban-minutes",
            "30",
            "--exempt-loopback",
            "true",
            "--yes",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::IpBans {
                            command:
                                PluginApiKeyIpBansCommand::Policy {
                                    enabled,
                                    threshold,
                                    window_secs,
                                    ban_minutes,
                                    exempt_loopback,
                                    json_body,
                                    yes,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys ip-bans policy`");
        };
        assert_eq!(enabled, Some(false));
        assert_eq!(threshold, Some(5));
        assert_eq!(window_secs, Some(120));
        assert_eq!(ban_minutes, Some(30));
        assert_eq!(exempt_loopback, Some(true));
        assert!(json_body.is_none());
        assert!(yes);

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "policy",
            "--json-body",
            "policy.json",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::IpBans {
                        command: PluginApiKeyIpBansCommand::Policy {
                            ref json_body,
                            enabled: None,
                            ..
                        }
                    }
                }
            } if json_body.as_deref() == Some("policy.json")
        ));

        // Policy requires a change flag or --json-body, and the two are exclusive.
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "policy"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "policy",
            "--yes"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "policy",
            "--threshold",
            "5",
            "--json-body",
            "policy.json"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "policy",
            "--enabled",
            "maybe"
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "ban",
            "203.0.113.5",
            "--duration-minutes",
            "45",
            "--reason",
            "scanner",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::ApiKeys {
                    command:
                        PluginApiKeysCommand::IpBans {
                            command:
                                PluginApiKeyIpBansCommand::Ban {
                                    ref ip,
                                    duration_minutes,
                                    permanent,
                                    ref reason,
                                    yes,
                                },
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin api-keys ip-bans ban`");
        };
        assert_eq!(ip, "203.0.113.5");
        assert_eq!(duration_minutes, Some(45));
        assert!(!permanent);
        assert_eq!(reason.as_deref(), Some("scanner"));
        assert!(!yes);

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "ban",
            "203.0.113.5",
            "--permanent",
            "--yes",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::IpBans {
                        command: PluginApiKeyIpBansCommand::Ban {
                            permanent: true,
                            duration_minutes: None,
                            yes: true,
                            ..
                        }
                    }
                }
            }
        ));

        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "ban"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "ban",
            "203.0.113.5",
            "--permanent",
            "--duration-minutes",
            "30"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "ban",
            "203.0.113.5",
            "--duration-minutes",
            "-1"
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "unban",
            "2001:db8::1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::IpBans {
                        command: PluginApiKeyIpBansCommand::Unban { ref ip, yes: false }
                    }
                }
            } if ip == "2001:db8::1"
        ));
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "api-keys",
            "ip-bans",
            "unban"
        ])
        .is_err());

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "api-keys", "ip-bans", "clear", "--yes"])
                .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::ApiKeys {
                    command: PluginApiKeysCommand::IpBans {
                        command: PluginApiKeyIpBansCommand::Clear { yes: true }
                    }
                }
            }
        ));
    }

    #[test]
    fn parses_plugin_checkin_commands() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "checkin", "status"]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::Status
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "set-enabled",
            "--enabled",
            "false",
        ])
        .unwrap();
        let Command::Plugin {
            command: PluginCommand::Checkin {
                command: PluginCheckinCommand::SetEnabled { enabled },
            },
        } = parsed.command
        else {
            panic!("expected `plugin checkin set-enabled`");
        };
        assert!(!enabled);
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "set-enabled",
            "--enabled"
        ])
        .is_err());

        let parsed =
            Cli::try_parse_from(["aitoolbox", "plugin", "checkin", "plan-upsert"]).unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Checkin {
                    command:
                        PluginCheckinCommand::PlanUpsert {
                            id,
                            name,
                            start,
                            end,
                            providers,
                            enabled,
                            json_body,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin checkin plan-upsert`");
        };
        assert!(id.is_none());
        assert!(name.is_none());
        assert!(start.is_none());
        assert!(end.is_none());
        assert!(providers.is_empty());
        assert!(enabled.is_none());
        assert!(json_body.is_none());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "plan-upsert",
            "--id",
            "plan-1",
            "--name",
            "Morning",
            "--start",
            "07:10",
            "--end",
            "07:40",
            "--provider",
            "alpha=08:00",
            "--provider",
            "beta",
            "--enabled",
            "false",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Checkin {
                    command:
                        PluginCheckinCommand::PlanUpsert {
                            id,
                            name,
                            start,
                            end,
                            providers,
                            enabled,
                            json_body,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin checkin plan-upsert`");
        };
        assert_eq!(id.as_deref(), Some("plan-1"));
        assert_eq!(name.as_deref(), Some("Morning"));
        assert_eq!(start.as_deref(), Some("07:10"));
        assert_eq!(end.as_deref(), Some("07:40"));
        assert_eq!(providers, vec!["alpha=08:00", "beta"]);
        assert_eq!(enabled, Some(false));
        assert!(json_body.is_none());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "plan-upsert",
            "--json-body",
            "plan.json",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::PlanUpsert { ref json_body, .. }
                }
            } if json_body.as_deref() == Some("plan.json")
        ));
        for conflicting in [
            vec!["--json-body", "plan.json", "--name", "Morning"],
            vec!["--json-body", "plan.json", "--start", "07:00"],
            vec!["--json-body", "plan.json", "--end", "07:30"],
            vec!["--json-body", "plan.json", "--provider", "alpha"],
            vec!["--json-body", "plan.json", "--enabled", "true"],
        ] {
            assert!(
                Cli::try_parse_from(
                    std::iter::once("aitoolbox")
                        .chain(["plugin", "checkin", "plan-upsert"].iter().copied())
                        .chain(conflicting.iter().copied())
                )
                .is_err(),
                "{conflicting:?}"
            );
        }

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "plan-enable",
            "plan-1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::PlanEnable { ref id }
                }
            } if id == "plan-1"
        ));
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "plan-disable",
            "plan-1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::PlanDisable { ref id }
                }
            } if id == "plan-1"
        ));
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "plan-delete",
            "plan-1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::PlanDelete { ref id }
                }
            } if id == "plan-1"
        ));
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "plan-run",
            "plan-1",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::PlanRun { ref id }
                }
            } if id == "plan-1"
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "retry",
            "--auto-retry",
            "false",
            "--delay-minutes",
            "45",
            "--max-retries",
            "5",
            "--fixed-retry",
            "true",
            "--fixed-time",
            "12:00",
            "--fixed-time",
            "20:00",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Checkin {
                    command:
                        PluginCheckinCommand::Retry {
                            auto_retry,
                            delay_minutes,
                            max_retries,
                            fixed_retry,
                            fixed_times,
                            clear_fixed_times,
                            json_body,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin checkin retry`");
        };
        assert_eq!(auto_retry, Some(false));
        assert_eq!(delay_minutes, Some(45));
        assert_eq!(max_retries, Some(5));
        assert_eq!(fixed_retry, Some(true));
        assert_eq!(fixed_times, vec!["12:00", "20:00"]);
        assert!(!clear_fixed_times);
        assert!(json_body.is_none());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "retry",
            "--clear-fixed-times",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::Retry {
                        clear_fixed_times: true,
                        ..
                    }
                }
            }
        ));

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "retry",
            "--json-body",
            "-",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::Retry { ref json_body, .. }
                }
            } if json_body.as_deref() == Some("-")
        ));

        // Retry needs at least one change flag; conflicting combinations fail.
        assert!(Cli::try_parse_from(["aitoolbox", "plugin", "checkin", "retry"]).is_err());
        for conflicting in [
            vec!["--fixed-time", "12:00", "--clear-fixed-times"],
            vec!["--json-body", "retry.json", "--delay-minutes", "30"],
            vec!["--json-body", "retry.json", "--auto-retry", "true"],
            vec!["--json-body", "retry.json", "--clear-fixed-times"],
        ] {
            assert!(
                Cli::try_parse_from(
                    std::iter::once("aitoolbox")
                        .chain(["plugin", "checkin", "retry"].iter().copied())
                        .chain(conflicting.iter().copied())
                )
                .is_err(),
                "{conflicting:?}"
            );
        }
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "retry",
            "--auto-retry"
        ])
        .is_err());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "runs",
            "--range",
            "7d",
            "--provider",
            "demo",
            "--source",
            "retry",
            "--outcome",
            "action_required",
            "--search",
            "primary",
            "--limit",
            "50",
        ])
        .unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Checkin {
                    command:
                        PluginCheckinCommand::Runs {
                            range,
                            provider,
                            source,
                            outcome,
                            search,
                            limit,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin checkin runs`");
        };
        assert_eq!(range.as_deref(), Some("7d"));
        assert_eq!(provider.as_deref(), Some("demo"));
        assert_eq!(source.as_deref(), Some("retry"));
        assert_eq!(outcome.as_deref(), Some("action_required"));
        assert_eq!(search.as_deref(), Some("primary"));
        assert_eq!(limit, Some(50));

        let parsed = Cli::try_parse_from(["aitoolbox", "plugin", "checkin", "runs"]).unwrap();
        let Command::Plugin {
            command:
                PluginCommand::Checkin {
                    command:
                        PluginCheckinCommand::Runs {
                            range,
                            provider,
                            source,
                            outcome,
                            search,
                            limit,
                        },
                },
        } = parsed.command
        else {
            panic!("expected `plugin checkin runs`");
        };
        assert!(range.is_none());
        assert!(provider.is_none());
        assert!(source.is_none());
        assert!(outcome.is_none());
        assert!(search.is_none());
        assert!(limit.is_none());

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "plugin",
            "checkin",
            "runs-clear",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Command::Plugin {
                command: PluginCommand::Checkin {
                    command: PluginCheckinCommand::RunsClear
                }
            }
        ));
    }

    #[test]
    fn mcp_timeout_flag_is_the_server_timeout_not_the_request_timeout() {
        let parsed =
            Cli::try_parse_from(["aitoolbox", "mcp", "create", "--timeout", "30"]).unwrap();
        assert_eq!(parsed.timeout, 120);
        match parsed.command {
            Command::Mcp {
                command: McpCommand::Create { fields },
                ..
            } => assert_eq!(fields.timeout, Some(30)),
            other => panic!("expected mcp create, got {other:?}"),
        }

        let parsed =
            Cli::try_parse_from(["aitoolbox", "--timeout", "10", "mcp", "create"]).unwrap();
        assert_eq!(parsed.timeout, 10);
        match parsed.command {
            Command::Mcp {
                command: McpCommand::Create { fields },
                ..
            } => assert!(fields.timeout.is_none()),
            other => panic!("expected mcp create, got {other:?}"),
        }

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "mcp",
            "update",
            "srv-1",
            "--timeout",
            "45",
        ])
        .unwrap();
        assert_eq!(parsed.timeout, 120);
        match parsed.command {
            Command::Mcp {
                command: McpCommand::Update { fields, .. },
                ..
            } => assert_eq!(fields.timeout, Some(45)),
            other => panic!("expected mcp update, got {other:?}"),
        }

        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "--timeout",
            "300",
            "mcp",
            "create",
            "--timeout",
            "60",
        ])
        .unwrap();
        assert_eq!(parsed.timeout, 300);
        match parsed.command {
            Command::Mcp {
                command: McpCommand::Create { fields },
                ..
            } => assert_eq!(fields.timeout, Some(60)),
            other => panic!("expected mcp create, got {other:?}"),
        }

        // Other commands keep the global request timeout after the subcommand.
        let parsed = Cli::try_parse_from([
            "aitoolbox",
            "provider",
            "list",
            "--cli",
            "claude",
            "--timeout",
            "10",
        ])
        .unwrap();
        assert_eq!(parsed.timeout, 10);
        let parsed =
            Cli::try_parse_from(["aitoolbox", "mcp", "scan", "--timeout", "10"]).unwrap();
        assert_eq!(parsed.timeout, 10);
        let parsed =
            Cli::try_parse_from(["aitoolbox", "mcp", "list", "--timeout", "10"]).unwrap();
        assert_eq!(parsed.timeout, 10);
    }

    fn parse_mcp(args: &[&str]) -> McpCommand {
        let parsed = Cli::try_parse_from(
            std::iter::once("aitoolbox")
                .chain(["mcp"].iter().copied())
                .chain(args.iter().copied()),
        )
        .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
        match parsed.command {
            Command::Mcp { command, .. } => command,
            other => panic!("expected `mcp`, got {other:?}"),
        }
    }

    #[test]
    fn parses_all_mcp_subcommands() {
        assert!(matches!(parse_mcp(&["list"]), McpCommand::List));
        match parse_mcp(&["get", "srv-1"]) {
            McpCommand::Get { id } => assert_eq!(id, "srv-1"),
            other => panic!("expected mcp get, got {other:?}"),
        }
        assert!(matches!(parse_mcp(&["tools"]), McpCommand::Tools));
        assert!(matches!(parse_mcp(&["scan"]), McpCommand::Scan));
        match parse_mcp(&["delete", "srv-1"]) {
            McpCommand::Delete { id } => assert_eq!(id, "srv-1"),
            other => panic!("expected mcp delete, got {other:?}"),
        }
        match parse_mcp(&["disable", "srv-1"]) {
            McpCommand::Disable { id } => assert_eq!(id, "srv-1"),
            other => panic!("expected mcp disable, got {other:?}"),
        }
        match parse_mcp(&["enable-tool", "srv-1", "--tool", "codex"]) {
            McpCommand::EnableTool { id, tool } => {
                assert_eq!(id, "srv-1");
                assert_eq!(tool, "codex");
            }
            other => panic!("expected mcp enable-tool, got {other:?}"),
        }
        match parse_mcp(&["disable-tool", "srv-1", "--tool", "codex"]) {
            McpCommand::DisableTool { id, tool } => {
                assert_eq!(id, "srv-1");
                assert_eq!(tool, "codex");
            }
            other => panic!("expected mcp disable-tool, got {other:?}"),
        }
        match parse_mcp(&["sync"]) {
            McpCommand::Sync { tool } => assert!(tool.is_none()),
            other => panic!("expected mcp sync, got {other:?}"),
        }
        match parse_mcp(&["sync", "--tool", "codex"]) {
            McpCommand::Sync { tool } => assert_eq!(tool.as_deref(), Some("codex")),
            other => panic!("expected mcp sync, got {other:?}"),
        }
        match parse_mcp(&["enable", "srv-1", "--restore-previous"]) {
            McpCommand::Enable {
                id,
                restore_previous,
                tool,
            } => {
                assert_eq!(id, "srv-1");
                assert!(restore_previous);
                assert!(tool.is_empty());
            }
            other => panic!("expected mcp enable, got {other:?}"),
        }
        match parse_mcp(&["enable", "srv-1", "--tool", "codex", "--tool", "claude_code"]) {
            McpCommand::Enable {
                id,
                restore_previous,
                tool,
            } => {
                assert_eq!(id, "srv-1");
                assert!(!restore_previous);
                assert_eq!(tool, vec!["codex", "claude_code"]);
            }
            other => panic!("expected mcp enable, got {other:?}"),
        }
        assert!(Cli::try_parse_from([
            "aitoolbox",
            "mcp",
            "enable",
            "srv-1",
            "--restore-previous",
            "--tool",
            "codex"
        ])
        .is_err());
    }

    #[test]
    fn parses_mcp_create_flags_and_json_body() {
        let command = parse_mcp(&[
            "create",
            "--name",
            "Demo",
            "--type",
            "stdio",
            "--command",
            "npx",
            "--arg",
            "-y",
            "--arg",
            "demo-server",
            "--url",
            "https://example.test/mcp",
            "--tool",
            "codex",
            "--tool",
            "claude_code",
            "--description",
            "hello",
            "--tag",
            "a",
            "--tag",
            "b",
            "--timeout",
            "30",
            "--json-body",
            "body.json",
        ]);
        let McpCommand::Create { fields } = command else {
            panic!("expected mcp create");
        };
        assert_eq!(fields.name.as_deref(), Some("Demo"));
        assert_eq!(fields.server_type.as_deref(), Some("stdio"));
        assert_eq!(fields.command.as_deref(), Some("npx"));
        assert_eq!(fields.args, vec!["-y", "demo-server"]);
        assert_eq!(fields.url.as_deref(), Some("https://example.test/mcp"));
        assert_eq!(fields.tools, vec!["codex", "claude_code"]);
        assert_eq!(fields.description.as_deref(), Some("hello"));
        assert_eq!(fields.tags, vec!["a", "b"]);
        assert_eq!(fields.timeout, Some(30));
        assert_eq!(fields.json_body.as_deref(), Some("body.json"));
    }

    #[test]
    fn parses_mcp_update_flags_and_clear_conflicts() {
        let command = parse_mcp(&[
            "update",
            "srv-1",
            "--name",
            "Renamed",
            "--url",
            "https://example.test/mcp",
            "--clear-tools",
            "--clear-tags",
            "--clear-timeout",
        ]);
        let McpCommand::Update { id, fields } = command else {
            panic!("expected mcp update");
        };
        assert_eq!(id, "srv-1");
        assert_eq!(fields.name.as_deref(), Some("Renamed"));
        assert_eq!(fields.url.as_deref(), Some("https://example.test/mcp"));
        assert!(fields.clear_tools);
        assert!(fields.clear_tags);
        assert!(fields.clear_timeout);
        assert!(fields.tools.is_empty());
        assert!(fields.tags.is_empty());
        assert!(fields.timeout.is_none());

        for conflicting in [
            vec!["update", "srv-1", "--tool", "codex", "--clear-tools"],
            vec!["update", "srv-1", "--tag", "a", "--clear-tags"],
            vec!["update", "srv-1", "--timeout", "10", "--clear-timeout"],
        ] {
            assert!(
                Cli::try_parse_from(
                    std::iter::once("aitoolbox")
                        .chain(["mcp"].iter().copied())
                        .chain(conflicting.iter().copied())
                )
                .is_err(),
                "{conflicting:?}"
            );
        }

        assert!(
            Cli::try_parse_from(["aitoolbox", "mcp", "update", "srv-1", "--timeout", "abc"])
                .is_err()
        );
    }

    #[test]
    fn parses_mcp_import_flags() {
        let command = parse_mcp(&[
            "import",
            "--tool",
            "codex",
            "--target-tool",
            "claude_code",
            "--target-tool",
            "codex",
            "--no-follow-cc-switch-marks",
        ]);
        let McpCommand::Import {
            tool,
            target_tool,
            no_follow_cc_switch_marks,
        } = command
        else {
            panic!("expected mcp import");
        };
        assert_eq!(tool, "codex");
        assert_eq!(target_tool, vec!["claude_code", "codex"]);
        assert!(no_follow_cc_switch_marks);
    }

    fn parse_plugin(args: &[&str]) -> PluginCommand {
        let parsed = Cli::try_parse_from(
            std::iter::once("aitoolbox")
                .chain(["plugin"].iter().copied())
                .chain(args.iter().copied()),
        )
        .unwrap_or_else(|error| panic!("failed to parse {args:?}: {error}"));
        match parsed.command {
            Command::Plugin { command } => command,
            other => panic!("expected `plugin`, got {other:?}"),
        }
    }

    fn try_parse_plugin(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(
            std::iter::once("aitoolbox")
                .chain(["plugin"].iter().copied())
                .chain(args.iter().copied()),
        )
    }

    #[test]
    fn parses_plugin_search_list_and_clear_cache() {
        assert!(matches!(
            parse_plugin(&["search", "list"]),
            PluginCommand::Search {
                command: PluginSearchCommand::List
            }
        ));
        assert!(matches!(
            parse_plugin(&["search", "clear-cache"]),
            PluginCommand::Search {
                command: PluginSearchCommand::ClearCache
            }
        ));
    }

    #[test]
    fn parses_plugin_search_config_flags_and_conflicts() {
        let PluginCommand::Search {
            command: PluginSearchCommand::Config { fields },
        } = parse_plugin(&["search", "config"])
        else {
            panic!("expected `plugin search config`");
        };
        assert!(fields.default_mode.is_none());
        assert!(fields.default_limit.is_none());
        assert!(fields.fast_limit.is_none());
        assert!(fields.fast_timeout_secs.is_none());
        assert!(fields.cache_enabled.is_none());
        assert!(fields.cache_ttl_secs.is_none());
        assert!(fields.cache_max_entries.is_none());
        assert!(fields.mcp_max_response_chars.is_none());
        assert!(fields.mcp_max_content_chars.is_none());
        assert!(fields.mcp_max_fetch_content_chars.is_none());
        assert!(fields.mcp_max_queries.is_none());
        assert!(fields.mcp_default_limit.is_none());
        assert!(fields.fetch_order.is_empty());
        assert!(!fields.clear_fetch_order);
        assert!(fields.json_body.is_none());

        let PluginCommand::Search {
            command: PluginSearchCommand::Config { fields },
        } = parse_plugin(&[
            "search",
            "config",
            "--default-mode",
            "full",
            "--default-limit",
            "15",
            "--fast-limit",
            "5",
            "--fast-timeout-secs",
            "8",
            "--cache-enabled",
            "false",
            "--cache-ttl-secs",
            "120",
            "--cache-max-entries",
            "250",
            "--mcp-max-response-chars",
            "40000",
            "--mcp-max-content-chars",
            "1200",
            "--mcp-max-fetch-content-chars",
            "8000",
            "--mcp-max-queries",
            "4",
            "--mcp-default-limit",
            "6",
            "--fetch-order",
            "a:one",
            "--fetch-order",
            "b:two",
        ])
        else {
            panic!("expected `plugin search config`");
        };
        assert_eq!(fields.default_mode.as_deref(), Some("full"));
        assert_eq!(fields.default_limit, Some(15));
        assert_eq!(fields.fast_limit, Some(5));
        assert_eq!(fields.fast_timeout_secs, Some(8));
        assert_eq!(fields.cache_enabled, Some(false));
        assert_eq!(fields.cache_ttl_secs, Some(120));
        assert_eq!(fields.cache_max_entries, Some(250));
        assert_eq!(fields.mcp_max_response_chars, Some(40_000));
        assert_eq!(fields.mcp_max_content_chars, Some(1200));
        assert_eq!(fields.mcp_max_fetch_content_chars, Some(8000));
        assert_eq!(fields.mcp_max_queries, Some(4));
        assert_eq!(fields.mcp_default_limit, Some(6));
        assert_eq!(fields.fetch_order, vec!["a:one", "b:two"]);
        assert!(!fields.clear_fetch_order);
        assert!(fields.json_body.is_none());

        let PluginCommand::Search {
            command: PluginSearchCommand::Config { fields },
        } = parse_plugin(&["search", "config", "--clear-fetch-order"])
        else {
            panic!("expected `plugin search config`");
        };
        assert!(fields.clear_fetch_order);
        assert!(fields.fetch_order.is_empty());

        let PluginCommand::Search {
            command: PluginSearchCommand::Config { fields },
        } = parse_plugin(&["search", "config", "--json-body", "-"])
        else {
            panic!("expected `plugin search config`");
        };
        assert_eq!(fields.json_body.as_deref(), Some("-"));

        // --cache-enabled takes an explicit boolean value.
        assert!(try_parse_plugin(&["search", "config", "--cache-enabled"]).is_err());
        for conflicting in [
            vec!["search", "config", "--fetch-order", "a:one", "--clear-fetch-order"],
            vec!["search", "config", "--json-body", "cfg.json", "--default-mode", "fast"],
            vec!["search", "config", "--json-body", "cfg.json", "--default-limit", "5"],
            vec!["search", "config", "--json-body", "cfg.json", "--cache-enabled", "true"],
            vec!["search", "config", "--json-body", "cfg.json", "--fetch-order", "a:one"],
            vec!["search", "config", "--json-body", "cfg.json", "--clear-fetch-order"],
        ] {
            assert!(try_parse_plugin(&conflicting).is_err(), "{conflicting:?}");
        }
    }

    #[test]
    fn parses_plugin_search_source_flags_and_conflicts() {
        let PluginCommand::Search {
            command:
                PluginSearchCommand::Source {
                    source_key,
                    enabled,
                    fallback_only,
                    order,
                    timeout_secs,
                    modes,
                    clear_modes,
                    json_body,
                },
        } = parse_plugin(&[
            "search",
            "source",
            "builtin:search-x:firecrawl",
            "--enabled",
            "false",
            "--fallback-only",
            "true",
            "--order",
            "2",
            "--timeout-secs",
            "30",
            "--mode",
            "fast",
            "--mode",
            "balanced",
        ])
        else {
            panic!("expected `plugin search source`");
        };
        assert_eq!(source_key, "builtin:search-x:firecrawl");
        assert_eq!(enabled, Some(false));
        assert_eq!(fallback_only, Some(true));
        assert_eq!(order, Some(2));
        assert_eq!(timeout_secs, Some(30));
        assert_eq!(modes, vec!["fast", "balanced"]);
        assert!(!clear_modes);
        assert!(json_body.is_none());

        let PluginCommand::Search {
            command: PluginSearchCommand::Source { clear_modes, .. },
        } = parse_plugin(&["search", "source", "demo:search", "--clear-modes"])
        else {
            panic!("expected `plugin search source`");
        };
        assert!(clear_modes);

        let PluginCommand::Search {
            command: PluginSearchCommand::Source { json_body, .. },
        } = parse_plugin(&["search", "source", "demo:search", "--json-body", "source.json"])
        else {
            panic!("expected `plugin search source`");
        };
        assert_eq!(json_body.as_deref(), Some("source.json"));

        // At least one change flag or --json-body is required.
        assert!(try_parse_plugin(&["search", "source", "demo:search"]).is_err());
        assert!(try_parse_plugin(&["search", "source", "--enabled", "true"]).is_err());
        assert!(try_parse_plugin(&["search", "source", "demo:search", "--enabled", "true"]).is_ok());
        assert!(try_parse_plugin(&["search", "source", "demo:search", "--enabled"]).is_err());
        for conflicting in [
            vec!["search", "source", "demo:search", "--mode", "fast", "--clear-modes"],
            vec!["search", "source", "demo:search", "--json-body", "s.json", "--enabled", "true"],
            vec!["search", "source", "demo:search", "--json-body", "s.json", "--order", "1"],
            vec!["search", "source", "demo:search", "--json-body", "s.json", "--mode", "fast"],
            vec!["search", "source", "demo:search", "--json-body", "s.json", "--clear-modes"],
        ] {
            assert!(try_parse_plugin(&conflicting).is_err(), "{conflicting:?}");
        }
    }

    #[test]
    fn parses_plugin_search_query_and_fetch() {
        let PluginCommand::Search {
            command:
                PluginSearchCommand::Query {
                    queries,
                    mode,
                    channels,
                    limit,
                    no_cache,
                },
        } = parse_plugin(&[
            "search",
            "query",
            "rust",
            "tauri",
            "--mode",
            "fast",
            "--channel",
            "firecrawl",
            "--channel",
            "tavily",
            "--limit",
            "5",
            "--no-cache",
        ])
        else {
            panic!("expected `plugin search query`");
        };
        assert_eq!(queries, vec!["rust", "tauri"]);
        assert_eq!(mode.as_deref(), Some("fast"));
        assert_eq!(channels, vec!["firecrawl", "tavily"]);
        assert_eq!(limit, Some(5));
        assert!(no_cache);
        assert!(try_parse_plugin(&["search", "query"]).is_err());

        let PluginCommand::Search {
            command: PluginSearchCommand::Fetch { urls, channels },
        } = parse_plugin(&[
            "search",
            "fetch",
            "https://a.test",
            "https://b.test",
            "--channel",
            "firecrawl",
        ])
        else {
            panic!("expected `plugin search fetch`");
        };
        assert_eq!(urls, vec!["https://a.test", "https://b.test"]);
        assert_eq!(channels, vec!["firecrawl"]);
        assert!(try_parse_plugin(&["search", "fetch"]).is_err());
        assert!(try_parse_plugin(&["search", "fetch", "https://a.test", "--channel"]).is_err());
    }

    #[test]
    fn parses_plugin_provider_account_and_sort_commands() {
        let PluginCommand::ProviderAccountStrategy { provider, strategy } =
            parse_plugin(&["provider-account-strategy", "demo", "--strategy", "sticky"])
        else {
            panic!("expected `plugin provider-account-strategy`");
        };
        assert_eq!(provider, "demo");
        assert_eq!(strategy, "sticky");
        assert!(try_parse_plugin(&["provider-account-strategy", "demo"]).is_err());

        let PluginCommand::ProviderProxy {
            provider,
            mode,
            proxy_id,
        } = parse_plugin(&["provider-proxy", "demo", "--mode", "profile", "--proxy-id", "corp"])
        else {
            panic!("expected `plugin provider-proxy`");
        };
        assert_eq!(provider, "demo");
        assert_eq!(mode, "profile");
        assert_eq!(proxy_id.as_deref(), Some("corp"));
        assert!(try_parse_plugin(&["provider-proxy", "demo"]).is_err());

        let PluginCommand::ProviderOverrides {
            provider,
            json_body,
            clear,
        } = parse_plugin(&["provider-overrides", "demo", "--json-body", "overrides.json"])
        else {
            panic!("expected `plugin provider-overrides`");
        };
        assert_eq!(provider, "demo");
        assert_eq!(json_body.as_deref(), Some("overrides.json"));
        assert!(!clear);
        let PluginCommand::ProviderOverrides {
            provider,
            json_body,
            clear,
        } = parse_plugin(&["provider-overrides", "demo", "--clear"])
        else {
            panic!("expected `plugin provider-overrides --clear`");
        };
        assert_eq!(provider, "demo");
        assert!(json_body.is_none());
        assert!(clear);
        assert!(try_parse_plugin(&["provider-overrides", "demo"]).is_err());
        assert!(try_parse_plugin(&[
            "provider-overrides",
            "demo",
            "--clear",
            "--json-body",
            "overrides.json"
        ])
        .is_err());

        let PluginCommand::ProviderTransformOptions {
            provider,
            json_body,
            clear,
        } = parse_plugin(&[
            "provider-transform-options",
            "demo",
            "--json-body",
            "transform.json",
        ])
        else {
            panic!("expected `plugin provider-transform-options`");
        };
        assert_eq!(provider, "demo");
        assert_eq!(json_body.as_deref(), Some("transform.json"));
        assert!(!clear);
        let PluginCommand::ProviderTransformOptions {
            provider,
            json_body,
            clear,
        } = parse_plugin(&["provider-transform-options", "demo", "--clear"])
        else {
            panic!("expected `plugin provider-transform-options --clear`");
        };
        assert_eq!(provider, "demo");
        assert!(json_body.is_none());
        assert!(clear);
        assert!(try_parse_plugin(&["provider-transform-options", "demo"]).is_err());
        assert!(try_parse_plugin(&[
            "provider-transform-options",
            "demo",
            "--clear",
            "--json-body",
            "transform.json"
        ])
        .is_err());

        let PluginCommand::AccountProxy {
            provider,
            account,
            mode,
            proxy_id,
        } = parse_plugin(&[
            "account-proxy",
            "demo",
            "--account",
            "alice",
            "--mode",
            "direct",
        ])
        else {
            panic!("expected `plugin account-proxy`");
        };
        assert_eq!(provider, "demo");
        assert_eq!(account, "alice");
        assert_eq!(mode, "direct");
        assert!(proxy_id.is_none());
        assert!(try_parse_plugin(&["account-proxy", "demo", "--mode", "direct"]).is_err());

        let PluginCommand::AccountEnable {
            account,
            plugin_id,
            provider,
            display_name,
        } = parse_plugin(&[
            "account-enable",
            "acct-1",
            "--plugin-id",
            "demo",
            "--provider",
            "demo-provider",
            "--display-name",
            "Alice",
        ])
        else {
            panic!("expected `plugin account-enable`");
        };
        assert_eq!(account, "acct-1");
        assert_eq!(plugin_id, "demo");
        assert_eq!(provider.as_deref(), Some("demo-provider"));
        assert_eq!(display_name.as_deref(), Some("Alice"));

        let PluginCommand::AccountDisable {
            account,
            plugin_id,
            provider,
            display_name,
        } = parse_plugin(&["account-disable", "acct-1", "--plugin-id", "demo"])
        else {
            panic!("expected `plugin account-disable`");
        };
        assert_eq!(account, "acct-1");
        assert_eq!(plugin_id, "demo");
        assert!(provider.is_none());
        assert!(display_name.is_none());
        assert!(try_parse_plugin(&["account-enable", "acct-1"]).is_err());

        let PluginCommand::AccountReorder {
            provider,
            plugin_id,
            account_keys,
        } = parse_plugin(&[
            "account-reorder",
            "demo",
            "--plugin-id",
            "demo",
            "alice",
            "bob",
        ])
        else {
            panic!("expected `plugin account-reorder`");
        };
        assert_eq!(provider, "demo");
        assert_eq!(plugin_id, "demo");
        assert_eq!(account_keys, vec!["alice", "bob"]);
        assert!(try_parse_plugin(&["account-reorder", "demo", "--plugin-id", "demo"]).is_err());

        let PluginCommand::ChannelSort {
            mode,
            order,
            clear_order,
        } = parse_plugin(&["channel-sort", "--mode", "custom", "--order", "b", "--order", "a"])
        else {
            panic!("expected `plugin channel-sort`");
        };
        assert_eq!(mode.as_deref(), Some("custom"));
        assert_eq!(order, vec!["b", "a"]);
        assert!(!clear_order);

        let PluginCommand::PageSort {
            mode,
            order,
            clear_order,
        } = parse_plugin(&["page-sort", "--clear-order"])
        else {
            panic!("expected `plugin page-sort`");
        };
        assert!(mode.is_none());
        assert!(order.is_empty());
        assert!(clear_order);

        assert!(try_parse_plugin(&["channel-sort"]).is_err());
        assert!(try_parse_plugin(&["page-sort"]).is_err());
        assert!(try_parse_plugin(&["channel-sort", "--order", "a", "--clear-order"]).is_err());
        assert!(try_parse_plugin(&["page-sort", "--order", "a", "--clear-order"]).is_err());
    }

    #[test]
    fn parses_plugin_rate_limit_subcommands_and_flags() {
        assert!(matches!(
            parse_plugin(&["rate-limit", "list"]),
            PluginCommand::RateLimit {
                command: PluginRateLimitCommand::List
            }
        ));
        assert!(matches!(
            parse_plugin(&["rate-limit", "get", "custom-1"]),
            PluginCommand::RateLimit {
                command: PluginRateLimitCommand::Get { channel_id }
            } if channel_id == "custom-1"
        ));
        let PluginCommand::RateLimit {
            command:
                PluginRateLimitCommand::Set {
                    channel_id,
                    scope,
                    window_mode,
                    rpm,
                    rph,
                    rpd,
                    tpm,
                    max_concurrent,
                    queue_size,
                    queue_timeout_ms,
                    model_rules_json,
                    clear,
                },
        } = parse_plugin(&[
            "rate-limit",
            "set",
            "custom-1",
            "--scope",
            "per_credential",
            "--window-mode",
            "sliding",
            "--rpm",
            "60",
            "--rph",
            "1000",
            "--rpd",
            "10000",
            "--tpm",
            "200000",
            "--max-concurrent",
            "4",
            "--queue-size",
            "8",
            "--queue-timeout-ms",
            "30000",
            "--model-rules-json",
            r#"[{"modelIds":["gpt-4","claude"],"rpm":5}]"#,
        ])
        else {
            panic!("expected `plugin rate-limit set`");
        };
        assert_eq!(channel_id, "custom-1");
        assert_eq!(scope.as_deref(), Some("per_credential"));
        assert_eq!(window_mode.as_deref(), Some("sliding"));
        assert_eq!(rpm, Some(60));
        assert_eq!(rph, Some(1000));
        assert_eq!(rpd, Some(10000));
        assert_eq!(tpm, Some(200000));
        assert_eq!(max_concurrent, Some(4));
        assert_eq!(queue_size, Some(8));
        assert_eq!(queue_timeout_ms, Some(30000));
        assert_eq!(
            model_rules_json.as_deref(),
            Some(r#"[{"modelIds":["gpt-4","claude"],"rpm":5}]"#)
        );
        assert!(!clear);

        assert!(matches!(
            parse_plugin(&["rate-limit", "set", "custom-1", "--clear"]),
            PluginCommand::RateLimit {
                command: PluginRateLimitCommand::Set { clear: true, .. }
            }
        ));
        let PluginCommand::RateLimit {
            command: PluginRateLimitCommand::Reset { channel_id, subject },
        } = parse_plugin(&["rate-limit", "reset", "custom-1", "--subject", "acct:demo"])
        else {
            panic!("expected `plugin rate-limit reset`");
        };
        assert_eq!(channel_id, "custom-1");
        assert_eq!(subject.as_deref(), Some("acct:demo"));
        assert!(matches!(
            parse_plugin(&["rate-limit", "reset", "custom-1"]),
            PluginCommand::RateLimit {
                command: PluginRateLimitCommand::Reset { subject: None, .. }
            }
        ));

        for args in [
            vec!["rate-limit"],
            vec!["rate-limit", "get"],
            vec!["rate-limit", "set"],
            vec!["rate-limit", "set", "custom-1", "--clear", "--rpm", "10"],
            vec![
                "rate-limit",
                "set",
                "custom-1",
                "--clear",
                "--model-rules-json",
                "[]",
            ],
            vec!["rate-limit", "set", "custom-1", "--rpm", "-1"],
            vec!["rate-limit", "set", "custom-1", "--max-concurrent", "-1"],
            vec!["rate-limit", "set", "custom-1", "--max-concurrent", "4294967296"],
            vec!["rate-limit", "reset"],
        ] {
            assert!(try_parse_plugin(&args).is_err(), "{args:?}");
        }
    }
}
